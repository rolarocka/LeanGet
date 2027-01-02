//! Multi-segment ranged transfers, single-stream fallback and segment work-stealing.

use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_RANGE, COOKIE, ETAG, IF_RANGE,
    LAST_MODIFIED, RANGE, REFERER, USER_AGENT,
};
use reqwest::{Response, StatusCode};
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::core::engine::*;
use crate::core::http::*;
use crate::core::model::{DownloadItem, PartMeta, SegmentState};
use crate::core::part_file::*;

pub(in crate::core) const WRITE_BUF_BYTES: usize = 512 * 1024; // 512 KiB write coalescing buffer

/// LG-004: without a strong validator (ETag / Last-Modified) no ranged
/// response can prove the representation stayed the same, so ranged bytes
/// could splice a changed same-size file. That holds for a single segment
/// too: its retry after a mid-transfer drop would splice the new
/// representation onto the bytes already committed, with no `If-Range`
/// ever sent. Every fresh validatorless download therefore falls back to
/// a single stream restarting at byte 0, whatever the segment count. A
/// resumed download keeps the ranged path (resumed bytes were already
/// accepted under the strict total/validator checks, and a total
/// mismatch there must keep failing instead of restarting).
fn validatorless_fresh_fallback(validator: Option<&str>, had_progress: bool) -> bool {
    !had_progress && validator.is_none_or(|v| v.trim().is_empty())
}

/// True when any segment in the work table has committed bytes to the
/// `.part`, including a sibling of the segment whose 206 is being checked
/// and segments created by work-stealing. Once bytes are on disk, a 206
/// that omits the `If-Range` validator must not splice into them, even
/// when the requesting segment itself has downloaded nothing yet.
fn any_segment_committed(segments: &[Arc<ActiveSegment>]) -> bool {
    segments
        .iter()
        .any(|segment| segment.downloaded.load(Ordering::Relaxed) > 0)
}

/// True when `chunk_len` more body bytes would run past the length the
/// 206 declared in its `Content-Range` (`end - start + 1`). Bytes beyond
/// the declared end are not part of the announced range; accepting them
/// would splice undeclared bytes into the `.part` at the range offset.
fn body_exceeds_declared_range(
    bytes_this_attempt: u64,
    chunk_len: usize,
    declared_range_len: u64,
) -> bool {
    bytes_this_attempt
        .checked_add(chunk_len as u64)
        .is_none_or(|received| received > declared_range_len)
}

/// True when a single-stream chunk would push the received byte count
/// (committed offset + in-flight write + buffered bytes + this chunk)
/// past the known total. The transfer aborts on that chunk instead of
/// writing an unbounded overlong body to disk and only failing the
/// length check at EOF. An unknown total never triggers this.
fn single_stream_exceeds_total(
    known_total: Option<u64>,
    committed_offset: u64,
    pending_bytes: usize,
    buffered_bytes: usize,
    chunk_len: usize,
) -> bool {
    let Some(total) = known_total else {
        return false;
    };
    committed_offset
        .checked_add(pending_bytes as u64)
        .and_then(|received| received.checked_add(buffered_bytes as u64))
        .and_then(|received| received.checked_add(chunk_len as u64))
        .is_none_or(|received| received > total)
}

/// Minimum size of the stolen half when rebalancing an unfinished segment to an idle worker.
pub(in crate::core) const MIN_SPLIT_HALF_BYTES: u64 = 512 * 1024;

pub(in crate::core) const MAX_DYNAMIC_SEGMENTS: usize = 64;

pub(in crate::core) const MAX_SEGMENT_RETRIES: u32 = 5;

pub(in crate::core) const MAX_COOPERATIVE_RETRIES: u32 = 12;

pub(in crate::core) const MIN_EOF_RETRY_BYTES: u64 = 64 * 1024;

pub(in crate::core) enum TaskAbort {
    Paused,
    Removed,
    Failed(String),
}

pub(in crate::core) enum RangedOutcome {
    ServerRestarted(Box<Response>),
    /// RB-20 / RB-24 / LG-R12-001: the ranged path cannot be trusted (fresh-start 206 total
    /// disagreed with the probe, or a 206 omitted/changed the If-Range validator); the caller
    /// discards the segment layout and retry once as a rangeless GET.
    RestartSingleStream {
        /// LG-R12-004: the latest redirect target observed by the segment workers (or the
        /// coordinator's re-probe), carried so the caller's rangeless retry GETs the fresh
        /// target instead of the stale `probe.final_url`.
        final_url: Option<Arc<str>>,
        /// True when resumable progress existed at session start. The
        /// caller must then keep .part/.meta and fail loudly instead of
        /// discarding the partial data for a rangeless retry that may
        /// itself fail (403/expired link) and leave nothing.
        had_progress: bool,
    },
    Abort {
        abort: TaskAbort,
        part_synced: bool,
    },
}

/// Execution state for one ranged download. Grouped to keep the worker signature readable and
/// avoid passing the file/cancel/total bundle individually.
pub(in crate::core) struct RangedContext {
    pub(in crate::core) max_segments: u8,
    pub(in crate::core) shared_file: Arc<File>,
    pub(in crate::core) cancel_rx: watch::Receiver<StopReason>,
    pub(in crate::core) live_bytes: Arc<AtomicU64>,
    /// Target-directory identity captured at transfer start; periodic
    /// meta saves refuse to recreate a renamed/deleted/swapped folder.
    pub(in crate::core) expected_dir: crate::io::win32_file::DirIdentity,
}

/// LG-R12-004: shared redirect-target cell for one ranged session. Workers observe the final
/// URL of every response they receive and read the current target at each attempt start, so a
/// target refreshed mid-download (observed redirect or coordinator re-probe) is picked up by
/// the next attempt instead of staying pinned to the probe's per-worker clone. The re-probe
/// claim is one-shot and never reset: at most one re-probe of the original URL per session.
/// LG-R14-P3: the target carries a generation. A worker tags its observe with the generation
/// read at attempt start, so an in-flight stale response cannot overwrite the coordinator's
/// fresh re-probe target (which bumps the generation via `observe_fresh`).
pub(in crate::core) struct RedirectTargetCell {
    // LG-R19 rider: the target URL is stored as `Arc<str>` so `current*`
    // readers clone a refcount instead of allocating a fresh `String` per
    // attempt / outcome read.
    target: Mutex<Option<(u64, Arc<str>)>>,
    reprobe_claimed: AtomicBool,
}

impl RedirectTargetCell {
    fn new(initial: impl Into<Arc<str>>) -> Self {
        Self {
            target: Mutex::new(Some((0, initial.into()))),
            reprobe_claimed: AtomicBool::new(false),
        }
    }

    fn current_with_generation(&self) -> Option<(u64, Arc<str>)> {
        match self.target.lock() {
            Ok(guard) => guard.clone(),
            Err(poisoned) => poisoned.into_inner().clone(),
        }
    }

    fn current(&self) -> Option<Arc<str>> {
        self.current_with_generation().map(|(_, url)| url)
    }

    /// Worker observe: ignored when the attempt started before the cell's current
    /// generation (a coordinator re-probe has since refreshed the target).
    fn observe(&self, url: impl Into<Arc<str>>, attempt_generation: u64) {
        let url = url.into();
        let mut guard = match self.target.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        match guard.as_mut() {
            Some((generation, slot)) => {
                if attempt_generation >= *generation {
                    *slot = url;
                }
            }
            None => *guard = Some((attempt_generation, url)),
        }
    }

    /// Coordinator re-probe observe: always applies and bumps the generation, invalidating
    /// any worker attempt that started against the previous target. Returns the new
    /// generation so the coordinator can pin its fresh target for the outcome fill.
    fn observe_fresh(&self, url: impl Into<Arc<str>>) -> u64 {
        let mut guard = match self.target.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        let generation = guard
            .as_ref()
            .map_or(0, |(generation, _)| generation.saturating_add(1));
        *guard = Some((generation, url.into()));
        generation
    }

    /// LG-R17-002: outcome fill for `RestartSingleStream`. When the coordinator's re-probe
    /// took the differ branch it stores its fresh target with the generation its
    /// `observe_fresh` produced (`coordinator_fresh`); a worker observe at that same
    /// generation may since have overwritten the slot without bumping the generation, so
    /// the stored fresh target wins unless the cell has moved past it (a newer
    /// `observe_fresh`). Without a stored fresh target (no claim consumed, or the probe
    /// matched) the cell's current target is used unchanged.
    fn outcome_final_url(&self, coordinator_fresh: Option<(u64, Arc<str>)>) -> Option<Arc<str>> {
        match coordinator_fresh {
            Some((generation, url)) => match self.current_with_generation() {
                Some((current_generation, current)) if current_generation > generation => {
                    Some(current)
                }
                _ => Some(url),
            },
            None => self.current(),
        }
    }

    /// True only for the first caller; every later caller gets false.
    fn try_claim_reprobe(&self) -> bool {
        !self.reprobe_claimed.swap(true, Ordering::AcqRel)
    }
}

/// LG-R19 rider (LOW-7): per-attempt header setup that depends only on the
/// active URL plus the spawn-fixed item/validator values. Purely derived by
/// [`attempt_header_setup`] at cache-fill time so the per-attempt path (cache
/// hit) performs no URL parsing, referer reduction, or header validation.
struct AttemptHeaderSetup {
    send_referer: Option<String>,
    referer_valid: bool,
    same_origin_original_active: bool,
    user_agent_valid: bool,
    cookie_valid: bool,
    auth_valid: bool,
    validator_valid: bool,
}

/// Single-entry worker cache for [`AttemptHeaderSetup`], keyed by the FULL
/// active URL string. Generation alone would be an incorrect key: a sibling
/// worker observe at the same generation overwrites the redirect cell slot
/// without bumping the generation, so two attempts sharing a generation can
/// still target different URLs (and need different referer/same-origin
/// results). Full string equality makes a hit sound in exactly that case.
struct AttemptHeaderCache {
    active_url: String,
    setup: AttemptHeaderSetup,
}

/// Computes the header setup for one active URL from scratch: the referer via
/// the existing `referer_for_request`, the same-origin gate via the existing
/// `same_origin` helper, and the referer's header validity at fill time. The
/// remaining validity bools are passed in precomputed once per worker spawn
/// from the item/validator fields (they do not depend on the active URL).
fn attempt_header_setup(
    original_url: &str,
    active_url: &str,
    referrer: Option<&str>,
    user_agent_valid: bool,
    cookie_valid: bool,
    auth_valid: bool,
    validator_valid: bool,
) -> AttemptHeaderSetup {
    let send_referer = referrer.and_then(|value| referer_for_request(value, active_url));
    let referer_valid = send_referer.as_deref().is_some_and(header_value_is_valid);
    AttemptHeaderSetup {
        send_referer,
        referer_valid,
        same_origin_original_active: same_origin(original_url, active_url),
        user_agent_valid,
        cookie_valid,
        auth_valid,
        validator_valid,
    }
}

/// Returns the cached setup when the full active URL string matches the cache
/// key unchanged; otherwise recomputes via [`attempt_header_setup`] and
/// replaces the single entry. Pure decision (no IO), so the micro-harness in
/// `ranged::tests` can time it against the legacy inline sequence.
#[allow(clippy::too_many_arguments)]
fn cached_attempt_header_setup<'a>(
    cache: &'a mut Option<AttemptHeaderCache>,
    original_url: &str,
    active_url: &str,
    referrer: Option<&str>,
    user_agent_valid: bool,
    cookie_valid: bool,
    auth_valid: bool,
    validator_valid: bool,
) -> &'a AttemptHeaderSetup {
    if !matches!(cache, Some(entry) if entry.active_url == active_url) {
        *cache = Some(AttemptHeaderCache {
            active_url: active_url.to_string(),
            setup: attempt_header_setup(
                original_url,
                active_url,
                referrer,
                user_agent_valid,
                cookie_valid,
                auth_valid,
                validator_valid,
            ),
        });
    }
    &cache
        .as_ref()
        .unwrap_or_else(|| panic!("cache filled above"))
        .setup
}

pub(in crate::core) enum SegmentErr {
    Paused,
    Removed,
    SiblingRestarted,
    RestartWithResponse(Box<Response>),
    RestartSingleStream,
    Failed(String),
}

/// Resolves once a pause or removal has been requested (never if the sender is gone).
pub(in crate::core) async fn stop_requested(rx: &mut watch::Receiver<StopReason>) {
    let res = rx.wait_for(|r| *r != StopReason::Running).await.map(|_| ());
    if res.is_err() {
        std::future::pending::<()>().await;
    }
}

/// Resolves once a user stop is requested or a sibling signalled a server restart. Used while a
/// worker waits on the global throttle: without it, a failing session keeps a rate-limited peer
/// asleep for the whole throttle wait before the download can report the failure.
pub(in crate::core) async fn stop_or_sibling_restart(
    stop: &mut watch::Receiver<StopReason>,
    restart: &mut watch::Receiver<bool>,
) {
    if *restart.borrow() {
        return;
    }
    tokio::select! {
        _ = stop.wait_for(|r| *r != StopReason::Running) => {}
        _ = restart.changed() => {}
    }
}

pub(in crate::core) fn map_segment_err(err: SegmentErr, stop: StopReason) -> TaskAbort {
    match err {
        SegmentErr::Paused => TaskAbort::Paused,
        SegmentErr::Removed => TaskAbort::Removed,
        // A user stop that raced the error wins: the meta is resumable either way. A sibling
        // restart is only ever raised because another segment failed, so a concurrent pause or
        // removal must not turn the download into a hard failure.
        SegmentErr::Failed(_) if stop == StopReason::Pause => TaskAbort::Paused,
        SegmentErr::Failed(_) if stop == StopReason::CancelRemove => TaskAbort::Removed,
        SegmentErr::Failed(msg) => TaskAbort::Failed(msg),
        SegmentErr::RestartSingleStream => {
            TaskAbort::Failed("server total changed during a fresh download".to_string())
        }
        SegmentErr::SiblingRestarted | SegmentErr::RestartWithResponse(_) => match stop {
            StopReason::Pause => TaskAbort::Paused,
            StopReason::CancelRemove => TaskAbort::Removed,
            StopReason::Running | StopReason::CancelPostProcessing => {
                TaskAbort::Failed("unexpected segment restart".to_string())
            }
        },
    }
}

pub(in crate::core) fn build_segments(
    total_bytes: Option<u64>,
    supports_ranges: bool,
    max_segments: u8,
) -> Vec<SegmentState> {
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

pub(in crate::core) struct SegmentBounds {
    pub(in crate::core) start: u64,
    pub(in crate::core) pos: u64,
    /// Inclusive end byte offset.
    pub(in crate::core) end: u64,
}

pub(in crate::core) struct ActiveSegment {
    pub(in crate::core) bounds: Mutex<SegmentBounds>,
    pub(in crate::core) downloaded: Arc<AtomicU64>,
    pub(in crate::core) len: Arc<AtomicU64>,
}

pub(in crate::core) struct HealthyGuard(Arc<AtomicUsize>);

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

impl ActiveSegment {
    /// LG-034: a poisoned bounds lock is a hard segment failure, never a
    /// silently skipped segment (which could publish a file with a hole).
    fn current_range(&self) -> Result<Option<(u64, u64)>, SegmentErr> {
        let b = self
            .bounds
            .lock()
            .map_err(|_| SegmentErr::Failed("segment lock poisoned".to_string()))?;
        Ok((b.pos <= b.end).then_some((b.pos, b.end)))
    }
}

fn poisoned_bounds_err<E>(_: E) -> SegmentErr {
    SegmentErr::Failed("segment lock poisoned".to_string())
}

pub(in crate::core) struct WorkTable {
    pub(in crate::core) segments: Vec<Arc<ActiveSegment>>,
    pub(in crate::core) next_unclaimed: usize,
}

pub(in crate::core) fn claim_or_steal_segment(
    table: &Mutex<WorkTable>,
    counters: Option<&SegmentCounterList>,
) -> Result<Option<(Arc<ActiveSegment>, u64, u64)>, SegmentErr> {
    let mut wt = table
        .lock()
        .map_err(|_| SegmentErr::Failed("work table lock poisoned".to_string()))?;
    while wt.next_unclaimed < wt.segments.len() {
        let idx = wt.next_unclaimed;
        wt.next_unclaimed += 1;
        // Borrow the table entry and clone only the Arc handed to the caller:
        // one refcount bump per claim instead of a throwaway local clone.
        let seg = &wt.segments[idx];
        let b = seg.bounds.lock().map_err(poisoned_bounds_err)?;
        if b.pos <= b.end {
            return Ok(Some((Arc::clone(seg), b.pos, b.end)));
        }
    }

    if wt.segments.len() >= MAX_DYNAMIC_SEGMENTS {
        return Ok(None);
    }

    // Rebalance by splitting the back half of whichever active segment has the most bytes left.
    let mut best_victim: Option<(usize, u64)> = None;
    for (idx, seg) in wt.segments.iter().enumerate() {
        // Lock-free victim scan: reading the bounds mutex here would wait on an in-flight
        // blocking write. The actual split check below re-reads the bounds under the lock.
        let rem = seg
            .len
            .load(Ordering::Acquire)
            .saturating_sub(seg.downloaded.load(Ordering::Relaxed));
        if rem >= MIN_SPLIT_HALF_BYTES * 2 && best_victim.is_none_or(|(_, r)| rem > r) {
            best_victim = Some((idx, rem));
        }
    }
    let Some((victim_idx, _)) = best_victim else {
        return Ok(None);
    };
    let stolen = {
        let victim = &wt.segments[victim_idx];
        let mut vb = victim.bounds.lock().map_err(poisoned_bounds_err)?;
        let rem = (vb.end.saturating_add(1)).saturating_sub(vb.pos);
        if rem < MIN_SPLIT_HALF_BYTES * 2 {
            return Ok(None);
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
            len: Arc::new(AtomicU64::new(
                old_end.saturating_sub(mid).saturating_add(1),
            )),
        })
    };

    // Move (not clone) the new segment into the table and clone once for the
    // caller via the table's last entry: one segment-Arc clone per steal
    // instead of two (push clone + return clone). The counters entry still
    // clones only the two atomic Arcs, read back from the table entry.
    wt.segments.push(stolen);
    wt.next_unclaimed = wt.segments.len();
    if let Some(seg_list_arc) = counters
        && let Ok(mut seg_list) = seg_list_arc.lock()
        && let Some(seg) = wt.segments.last()
    {
        seg_list.push((Arc::clone(&seg.downloaded), Arc::clone(&seg.len)));
    }
    let Some(seg) = wt.segments.last() else {
        return Ok(None);
    };
    let b = seg.bounds.lock().map_err(poisoned_bounds_err)?;
    Ok(Some((Arc::clone(seg), b.pos, b.end)))
}

/// A segment write running on the blocking pool (P-01). Its bytes were taken out of the
/// front buffer; the blocking closure returns the cleared allocation so the worker reuses it.
struct PendingSegmentWrite {
    handle: tokio::task::JoinHandle<(Result<bool, SegmentErr>, Vec<u8>)>,
    // The bytes handed to this write are already counted in the attempt's
    // `bytes_this_attempt`; the chunk loop caps new chunks with the lock-free atomics
    // (`seg.len - downloaded_before - bytes_this_attempt`) instead of reading the bounds lock
    // that this in-flight write may hold.
}

/// Starts one segment flush on the blocking pool without awaiting it. The segment bounds lock is
/// taken *inside* the blocking closure, so work-stealing keeps the exact same ordering guarantee
/// as the old synchronous write while the async worker keeps reading the socket (P-01).
fn spawn_flush_segment_buf(
    file: &Arc<File>,
    seg: &Arc<ActiveSegment>,
    buf: &mut Vec<u8>,
    total_live: &Arc<AtomicU64>,
) -> tokio::task::JoinHandle<(Result<bool, SegmentErr>, Vec<u8>)> {
    let file = Arc::clone(file);
    let seg = Arc::clone(seg);
    let total_live = Arc::clone(total_live);
    let bytes = std::mem::take(buf);
    tokio::task::spawn_blocking(move || {
        let mut b = match seg.bounds.lock() {
            Ok(b) => b,
            Err(_) => {
                return (
                    Err(SegmentErr::Failed("segment lock poisoned".to_string())),
                    bytes,
                );
            }
        };
        if !bytes.is_empty() {
            let avail = (b.end.saturating_add(1)).saturating_sub(b.pos);
            let n = bytes.len().min(avail as usize);
            if n > 0 {
                if let Err(err) = write_all_at(&file, &bytes[..n], b.pos) {
                    return (Err(SegmentErr::Failed(err.to_string())), bytes);
                }
                b.pos = b.pos.saturating_add(n as u64);
                seg.downloaded
                    .store(b.pos.saturating_sub(b.start), Ordering::Relaxed);
                total_live.fetch_add(n as u64, Ordering::Relaxed);
            }
        }
        (Ok(b.pos > b.end), bytes)
    })
}

/// Awaits an in-flight segment write (P-01) and parks its cleared allocation in `spare_buf` for
/// the next hand-off. Returns whether the write completed the segment.
async fn drain_pending_write(
    pending: &mut Option<PendingSegmentWrite>,
    spare_buf: &mut Vec<u8>,
) -> Result<bool, SegmentErr> {
    let Some(pending) = pending.take() else {
        return Ok(false);
    };
    match pending.handle.await {
        Ok((result, mut returned)) => {
            returned.clear();
            if returned.capacity() >= spare_buf.capacity() {
                *spare_buf = returned;
            }
            result
        }
        Err(join_err) => Err(SegmentErr::Failed(join_err.to_string())),
    }
}

/// Flushes one segment's coalescing buffer through the blocking pool and waits for it. Used for
/// partial/final flushes on pause, timeout and attempt end; the hot path uses
/// [`spawn_flush_segment_buf`] directly for double-buffering (P-01).
pub(in crate::core) async fn flush_segment_buf(
    file: &Arc<File>,
    seg: &Arc<ActiveSegment>,
    buf: &mut Vec<u8>,
    total_live: &Arc<AtomicU64>,
) -> Result<bool, SegmentErr> {
    let handle = spawn_flush_segment_buf(file, seg, buf, total_live);
    match handle.await {
        Ok((result, mut returned)) => {
            returned.clear();
            *buf = returned;
            result
        }
        Err(join_err) => Err(SegmentErr::Failed(join_err.to_string())),
    }
}

/// A single-stream write running on the blocking pool (P-14). Its bytes were taken out of the
/// front buffer; the blocking closure returns the cleared allocation so the reader reuses it.
struct PendingSingleStreamWrite {
    handle: tokio::task::JoinHandle<(std::io::Result<()>, Vec<u8>)>,
    /// Bytes handed to the blocking write. They count toward `offset`/`live_bytes` only once
    /// the write commits by draining it.
    bytes: usize,
}

/// Starts one single-stream flush on the blocking pool without awaiting it. The buffer is taken
/// out of the caller and returned cleared by the closure; the reader keeps reading into the
/// spare buffer while the disk write runs (P-14).
fn spawn_flush_single_stream_buf(
    file: &Arc<File>,
    buf: &mut Vec<u8>,
    offset: u64,
) -> tokio::task::JoinHandle<(std::io::Result<()>, Vec<u8>)> {
    let file = Arc::clone(file);
    let bytes = std::mem::take(buf);
    tokio::task::spawn_blocking(move || {
        let result = write_all_at(&file, &bytes, offset);
        (result, bytes)
    })
}

/// Awaits an in-flight single-stream write (P-14), advances the committed offset only when the
/// write succeeded, and parks its cleared allocation in `spare_buf` for the next hand-off.
async fn drain_pending_single_stream(
    pending: &mut Option<PendingSingleStreamWrite>,
    spare_buf: &mut Vec<u8>,
    offset: &mut u64,
    live_bytes: &Arc<AtomicU64>,
) -> Result<(), TaskAbort> {
    let Some(pending) = pending.take() else {
        return Ok(());
    };
    match pending.handle.await {
        Ok((result, mut returned)) => {
            returned.clear();
            if returned.capacity() >= spare_buf.capacity() {
                *spare_buf = returned;
            }
            result.map_err(|err| TaskAbort::Failed(err.to_string()))?;
            *offset = offset.saturating_add(pending.bytes as u64);
            live_bytes.store(*offset, Ordering::Relaxed);
            Ok(())
        }
        Err(join_err) => Err(TaskAbort::Failed(join_err.to_string())),
    }
}

/// Drains the in-flight single-stream write; on error truncates `.part` back to the
/// committed offset (P3-1, see [`truncate_part_to_committed_offset`]) and returns the
/// error. The front buffer is not flushed on that path (partial-write gap risk).
async fn drain_pending_single_stream_or_truncate(
    file: &Arc<File>,
    pending: &mut Option<PendingSingleStreamWrite>,
    spare_buf: &mut Vec<u8>,
    offset: &mut u64,
    live_bytes: &Arc<AtomicU64>,
) -> Result<(), TaskAbort> {
    match drain_pending_single_stream(pending, spare_buf, offset, live_bytes).await {
        Ok(()) => Ok(()),
        Err(err) => {
            truncate_part_to_committed_offset(file, *offset).await;
            Err(err)
        }
    }
}

/// Flushes the single-stream write buffer through the blocking pool and advances the offset.
async fn flush_single_stream(
    file: &Arc<File>,
    buf: &mut Vec<u8>,
    offset: &mut u64,
    live_bytes: &Arc<AtomicU64>,
) -> Result<(), TaskAbort> {
    if buf.is_empty() {
        return Ok(());
    }
    let written = buf.len() as u64;
    write_buf_at_async(file, buf, *offset)
        .await
        .map_err(|err| TaskAbort::Failed(err.to_string()))?;
    *offset = offset.saturating_add(written);
    live_bytes.store(*offset, Ordering::Relaxed);
    Ok(())
}

/// Best-effort truncate of `.part` to the committed offset after a failed single-stream
/// drain/flush (P3-1). A failed pending write may have landed partial bytes beyond the
/// committed `offset` while the front buffer is dropped unflushed, so without this the
/// file stays longer than the offset the row reports. The front buffer is deliberately
/// not flushed on that path: the partial pending write makes the bytes after it
/// unaligned (flushing would risk a gap/hole), and a retry truncates anyway.
async fn truncate_part_to_committed_offset(file: &Arc<File>, committed_offset: u64) {
    let file = Arc::clone(file);
    let result = tokio::task::spawn_blocking(move || -> std::io::Result<()> {
        // Only shrink: `set_len` to a larger size would zero-extend past valid data.
        if file.metadata()?.len() > committed_offset {
            file.set_len(committed_offset)
        } else {
            Ok(())
        }
    })
    .await;
    match result {
        Ok(Ok(())) => {}
        Ok(Err(err)) => crate::io::diag::note(&format!(
            "failed to truncate .part to committed offset {committed_offset} after a \
             single-stream write error: {err}"
        )),
        Err(join_err) => crate::io::diag::note(&format!(
            "truncate task for .part at committed offset {committed_offset} failed: {join_err}"
        )),
    }
}

/// Drains the in-flight write (truncating `.part` to the committed offset on error,
/// P3-1), then flushes the front buffer so single-stream writes stay strictly ordered
/// and every byte received before an exit lands before `offset` is published (P-14).
/// Used on pause, cancel/remove, timeout, stream error and EOF/completion; the
/// pause/cancel-remove exits only follow a successful drain+flush here.
async fn drain_and_flush_single_stream(
    file: &Arc<File>,
    pending: &mut Option<PendingSingleStreamWrite>,
    write_buf: &mut Vec<u8>,
    spare_buf: &mut Vec<u8>,
    offset: &mut u64,
    live_bytes: &Arc<AtomicU64>,
) -> Result<(), TaskAbort> {
    drain_pending_single_stream_or_truncate(file, pending, spare_buf, offset, live_bytes).await?;
    if let Err(err) = flush_single_stream(file, write_buf, offset, live_bytes).await {
        truncate_part_to_committed_offset(file, *offset).await;
        return Err(err);
    }
    Ok(())
}

/// How often running segments force their bytes and resume metadata to disk. Each round flushes
/// the disk cache once per download; pause, abort and completion flush on their own, so this only
/// bounds what a crash or power loss has to fetch again.
const META_FLUSH_INTERVAL: Duration = Duration::from_secs(10);

impl DownloadEngine {
    pub(in crate::core) async fn run_ranged_segments(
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
            expected_dir,
        } = context;
        // P-02: seal the meta URL once for the whole session; periodic saves reuse the
        // ciphertext instead of one DPAPI/LSASS RPC per tick. A failed seal degrades to the
        // ordinary per-save sealing path (with its refusal and throttled-note semantics).
        // LG-030: sealing runs a synchronous DPAPI RPC; keep it off the
        // Tokio workers on the blocking pool.
        let presealed_url = {
            let meta_url = meta.url.clone();
            tokio::task::spawn_blocking(move || preseal_meta_url(&meta_url))
                .await
                .ok()
                .flatten()
        };
        // Bytes already made durable before this session started (task.rs saves the fresh
        // meta right before starting the workers).
        let mut last_flushed_bytes: u64 = meta.segments.iter().map(|s| s.downloaded).sum();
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

        let ctrl_counters = self.state.lock().ok().and_then(|g| {
            g.active
                .get(&item.id)
                .map(|c| Arc::clone(&c.segment_counters))
        });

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
        let (reprobe_tx, mut reprobe_rx) = watch::channel(false);
        // Set by the coordinator once the one-shot re-probe has finished
        // (successfully or not). Workers that saw a rejection on the stale
        // target wait for this instead of retrying after a fixed delay:
        // a retry that beats the re-probe still hits the stale target, and
        // its rejection was fatal because the original-URL fallback was
        // already latched.
        let (reprobe_done_tx, reprobe_done_rx) = watch::channel(false);
        let redirect_cell = Arc::new(RedirectTargetCell::new(Arc::from(probe.final_url.as_str())));
        let validator = if_range_validator(meta, probe.date.as_deref());
        // Bytes already made durable before this session started (task.rs saves the fresh
        // meta right before starting the workers).
        let had_progress = meta.segments.iter().any(|segment| segment.downloaded > 0);
        // LG-004: no strong validator means a changed same-size file cannot
        // be detected between ranged responses; restart as a single stream
        // from byte 0 instead of splicing unverifiable bytes into the
        // .part. This includes a fresh single segment, whose retry would
        // splice just the same. Fresh starts only: a resumed download with
        // progress must keep failing on a total mismatch (RB-20) instead
        // of discarding the partial data through this fallback.
        if validatorless_fresh_fallback(validator.as_deref(), had_progress) {
            return Err(RangedOutcome::RestartSingleStream {
                final_url: None,
                had_progress: false,
            });
        }
        let expected_total = meta.total_bytes;
        // RB-20: only a fresh start (no saved progress) may adopt a differing 206 total by
        // falling back to a rangeless GET; resumed partial data must keep failing on a mismatch.
        let allow_total_conflict_fallback = !had_progress;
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
            let transfer_client = Arc::clone(&self.transfer_client);
            let redirect_cell = Arc::clone(&redirect_cell);
            let original_url = item.url.clone();
            let user_agent = item.user_agent.clone();
            let referrer = item.referrer.clone();
            let cookies = item.cookies.clone();
            let url_auth_header = item.url_auth_header.clone();
            let validator = validator.clone();
            let file = Arc::clone(&shared_file);
            let throttle = Arc::clone(&self.throttle);
            let host_caps_ref = Arc::clone(&self.host_caps);
            let read_idle_timeout = self.read_idle_timeout;
            let header_timeout = self.header_timeout;
            let connection_time_budget = self.connection_time_budget();
            let total_live = Arc::clone(&live_bytes);
            let table = Arc::clone(&work_table);
            let counters = ctrl_counters.clone();
            let healthy = Arc::clone(&healthy_workers);
            let mut seg_cancel = cancel_rx.clone();
            let mut seg_restart = restart_rx.clone();
            let restart_signal = restart_tx.clone();
            let reprobe_signal = reprobe_tx.clone();
            let mut seg_reprobe_done = reprobe_done_rx.clone();
            let mut use_original_url = false;

            join_set.spawn(async move {
                // P-01: the worker keeps both write buffers for its whole lifetime; they are
                // reused across flushes and retry attempts instead of one allocation per attempt.
                let mut write_buf = Vec::with_capacity(WRITE_BUF_BYTES);
                let mut spare_buf = Vec::with_capacity(WRITE_BUF_BYTES);
                // LG-R19 rider (LOW-7): header-value validity depends only on the
                // spawn-fixed item/validator values, so it is computed once per
                // worker spawn; the URL-dependent setup (referer reduction and
                // same-origin) is cached below keyed by the full active URL.
                let user_agent_valid =
                    user_agent.as_deref().is_some_and(header_value_is_valid);
                let cookie_valid = cookies.as_deref().is_some_and(header_value_is_valid);
                let auth_valid =
                    url_auth_header.as_deref().is_some_and(header_value_is_valid);
                let validator_valid =
                    validator.as_deref().is_some_and(header_value_is_valid);
                let mut header_cache: Option<AttemptHeaderCache> = None;
                loop {
                    let Some((seg, _, _)) = claim_or_steal_segment(&table, counters.as_ref())?
                    else {
                        return Ok(());
                    };

                    let mut own_retries = 0u32;
                    let mut coop_retries = 0u32;
                    let mut consecutive_failures = 0u32;

                    while let Some((request_offset, end_offset)) = seg.current_range()? {
                        // WHY: A sibling that failed fatally or saw `200 OK` already signalled a
                        // restart. Do not open another request (or wait on its headers) first.
                        if *seg_restart.borrow() {
                            return Err(SegmentErr::SiblingRestarted);
                        }
                        // LG-R12-004: read the shared target at attempt start (a sibling's
                        // observed redirect or the coordinator's re-probe may have refreshed
                        // it); the per-worker original-URL fallback still wins when set.
                        let cell_url;
                        // LG-R14-P3: tag this attempt with the cell generation read now; a
                        // coordinator re-probe landing while the request is in flight bumps
                        // the generation, and this attempt's observe is then stale/ignored.
                        let (attempt_generation, cell_target) =
                            match redirect_cell.current_with_generation() {
                                Some((generation, url)) => (generation, Some(url)),
                                None => (0, None),
                            };
                        let active_url: &str = if use_original_url {
                            &original_url
                        } else if let Some(current) = cell_target {
                            cell_url = current;
                            &cell_url
                        } else {
                            &original_url
                        };

                        let stop_reason = *seg_cancel.borrow();
                        match stop_reason {
                            StopReason::Pause => {
                                return Err(SegmentErr::Paused);
                            }
                            StopReason::CancelRemove => {
                                return Err(SegmentErr::Removed);
                            }
                            StopReason::Running | StopReason::CancelPostProcessing => {}
                        }

                        // Fetch per attempt, not per worker: a proxy switch mid-download must
                        // govern the segments that have not started yet.
                        let client = transfer_client
                            .read()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        let mut req = client.get(active_url);
                        // LG-R19 rider (LOW-7): URL-dependent header setup (referer
                        // reduction, same-origin gating) is cached per worker keyed by
                        // the FULL active URL string - not the cell generation, because
                        // a sibling observe at the same generation can overwrite the
                        // cell slot with a different URL. `transfer_client` above is
                        // still read per attempt (proxy switches) and the Range header
                        // below is still formatted per attempt. Cookies belong to the
                        // original download URL; referrers are reduced to their origin
                        // when the redirect target differs, so page tokens do not
                        // follow the request to another host (unchanged semantics,
                        // computed by `attempt_header_setup` at cache-fill time).
                        let header_setup = cached_attempt_header_setup(
                            &mut header_cache,
                            &original_url,
                            active_url,
                            referrer.as_deref(),
                            user_agent_valid,
                            cookie_valid,
                            auth_valid,
                            validator_valid,
                        );
                        if let Some(ref ua) = user_agent && header_setup.user_agent_valid {
                            req = req.header(USER_AGENT, ua);
                        }
                        if let Some(ref referer) = header_setup.send_referer
                            && header_setup.referer_valid
                        {
                            req = req.header(REFERER, referer);
                        }
                        if header_setup.same_origin_original_active
                            && let Some(ref c) = cookies
                            && header_setup.cookie_valid
                        {
                            req = req.header(COOKIE, c);
                        }
                        if header_setup.same_origin_original_active
                            && let Some(ref auth) = url_auth_header
                            && header_setup.auth_valid
                        {
                            req = req.header(AUTHORIZATION, auth);
                        }
                        req = req
                            .header(RANGE, format!("bytes={request_offset}-{end_offset}"))
                            .header(ACCEPT_ENCODING, "identity");
                        // Validator may come from on-disk meta: gate it like the
                        // other headers instead of forwarding unchecked values.
                        if let Some(ref val) = validator && header_setup.validator_valid {
                            req = req.header(IF_RANGE, val);
                        }

                        enum AttemptFailure {
                            Fatal(SegmentErr),
                            Retry {
                                msg: String,
                                delay: Option<Duration>,
                            },
                        }

                        // RB-21: retries are budgeted by *consecutive* failures. Bytes that
                        // arrived during this attempt reset both budgets; progress is bounded
                        // by the segment length, so this cannot loop forever.
                        let downloaded_before = seg.downloaded.load(Ordering::Relaxed);
                        // Total bytes this attempt may accept for the requested range. Combined
                        // with `seg.len` (which a work-steal can shrink) and the declared
                        // Content-Range length it caps every chunk.
                        let segment_len = end_offset
                            .saturating_sub(request_offset)
                            .saturating_add(1);

                        let attempt_outcome: Result<(), AttemptFailure> = async {
                            enum HeaderOutcome {
                                Stopped(Option<StopReason>),
                                SiblingRestarted,
                                TimedOut,
                                Response(Result<Response, RedirectError>),
                            }

                            // A restart may already be signalled before the select starts; in that
                            // case `changed()` would never fire, so check it explicitly.
                            if *seg_restart.borrow() {
                                return Err(AttemptFailure::Fatal(SegmentErr::SiblingRestarted));
                            }
                            // Only Pause/CancelRemove stop the attempt: a
                            // transition to Running/CancelPostProcessing (or a
                            // dropped cancel sender) re-enters the select. The
                            // request future and its deadline live outside the
                            // loop, so re-entering neither restarts the request
                            // nor extends the header timeout.
                            let request = send_with_origin_guarded_redirects(&client, req);
                            tokio::pin!(request);
                            let deadline = tokio::time::Instant::now() + header_timeout;
                            let mut cancel_alive = true;
                            let resp = loop {
                                let header_outcome = tokio::select! {
                                    biased;
                                    changed = seg_cancel.changed(), if cancel_alive => {
                                        HeaderOutcome::Stopped(
                                            changed.ok().map(|()| *seg_cancel.borrow()),
                                        )
                                    }
                                    _ = seg_restart.changed() => {
                                        HeaderOutcome::SiblingRestarted
                                    }
                                    result = tokio::time::timeout_at(deadline, &mut request) => {
                                        match result {
                                            Ok(response) => HeaderOutcome::Response(response),
                                            Err(_) => HeaderOutcome::TimedOut,
                                        }
                                    }
                                };
                                match header_outcome {
                                    HeaderOutcome::Stopped(Some(StopReason::Pause)) => {
                                        return Err(AttemptFailure::Fatal(SegmentErr::Paused));
                                    }
                                    HeaderOutcome::Stopped(Some(StopReason::CancelRemove)) => {
                                        return Err(AttemptFailure::Fatal(SegmentErr::Removed));
                                    }
                                    HeaderOutcome::Stopped(None) => {
                                        cancel_alive = false;
                                    }
                                    HeaderOutcome::Stopped(Some(
                                        StopReason::Running | StopReason::CancelPostProcessing,
                                    )) => {}
                                    HeaderOutcome::SiblingRestarted => {
                                        return Err(AttemptFailure::Fatal(
                                            SegmentErr::SiblingRestarted,
                                        ));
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
                                    HeaderOutcome::Response(Ok(response)) => {
                                        // LG-R12-004: publish the final URL of every response
                                        // before any status branch acts on it. LG-R14-P3: tagged
                                        // with this attempt's generation; ignored if a coordinator
                                        // re-probe refreshed the target in the meantime.
                                        redirect_cell.observe(
                                            Arc::from(response.url().as_str()),
                                            attempt_generation,
                                        );
                                        break response;
                                    }
                                    HeaderOutcome::Response(Err(err)) => {
                                        return Err(AttemptFailure::Retry {
                                            msg: err.to_string(),
                                            delay: None,
                                        });
                                    }
                                }
                            };

                            let status = resp.status();
                            if status == StatusCode::OK {
                                // Server ignored Range or If-Range failed: restart cleanly from byte 0.
                                let _ = restart_signal.send_replace(true);
                                return Err(AttemptFailure::Fatal(
                                    SegmentErr::RestartWithResponse(Box::new(resp)),
                                ));
                            }
                            // LG-R12-004: a rejection on a non-original target may mean the
                            // redirect target expired. The first worker to see it claims the
                            // one-shot re-probe (the coordinator re-probes the original URL
                            // and observes the fresh target into the cell). Wait for that
                            // re-probe to finish before retrying: retrying after a fixed
                            // delay races it, and a retry that still lands on the stale
                            // target (directly, or via the original URL redirecting there)
                            // was fatal once the original-URL fallback had latched.
                            if !use_original_url
                                && active_url != original_url.as_str()
                                && matches!(
                                    status,
                                    StatusCode::UNAUTHORIZED
                                        | StatusCode::FORBIDDEN
                                        | StatusCode::NOT_FOUND
                                        | StatusCode::GONE
                                )
                            {
                                if redirect_cell.try_claim_reprobe() {
                                    let _ = reprobe_signal.send_replace(true);
                                }
                                if !*seg_reprobe_done.borrow() {
                                    let mut cancel_alive = true;
                                    loop {
                                        tokio::select! {
                                            biased;
                                            changed = seg_cancel.changed(), if cancel_alive => {
                                                match changed {
                                                    Err(_) => cancel_alive = false,
                                                    Ok(()) => match *seg_cancel.borrow() {
                                                        StopReason::Pause => {
                                                            return Err(AttemptFailure::Fatal(
                                                                SegmentErr::Paused,
                                                            ));
                                                        }
                                                        StopReason::CancelRemove => {
                                                            return Err(AttemptFailure::Fatal(
                                                                SegmentErr::Removed,
                                                            ));
                                                        }
                                                        StopReason::Running
                                                        | StopReason::CancelPostProcessing => {}
                                                    },
                                                }
                                            }
                                            _ = seg_restart.changed() => {
                                                if *seg_restart.borrow() {
                                                    return Err(AttemptFailure::Fatal(
                                                        SegmentErr::SiblingRestarted,
                                                    ));
                                                }
                                            }
                                            _ = seg_reprobe_done.wait_for(|done| *done) => {
                                                break;
                                            }
                                        }
                                    }
                                }
                                // A fresh target observed by the re-probe (the cell
                                // generation advanced past this attempt) is retried
                                // directly; only when the re-probe produced no new
                                // target does the original-URL fallback latch.
                                if redirect_cell
                                    .current_with_generation()
                                    .is_none_or(|(generation, _)| {
                                        generation == attempt_generation
                                    })
                                {
                                    use_original_url = true;
                                }
                                return Err(AttemptFailure::Retry {
                                    msg: format!(
                                        "{} on redirect target",
                                        describe_status(status, resp.headers())
                                    ),
                                    delay: Some(Duration::from_millis(100)),
                                });
                            }
                            if status == StatusCode::RANGE_NOT_SATISFIABLE
                                && allow_total_conflict_fallback
                            {
                                // RB-20: an overstated HEAD total builds segments past the real
                                // body; fall back to a rangeless GET instead of failing forever.
                                let _ = restart_signal.send_replace(true);
                                return Err(AttemptFailure::Fatal(SegmentErr::RestartSingleStream));
                            }
                            if status != StatusCode::PARTIAL_CONTENT {
                                if is_retryable_status(status) {
                                    if matches!(
                                        status,
                                        StatusCode::TOO_MANY_REQUESTS
                                            | StatusCode::SERVICE_UNAVAILABLE
                                    ) {
                                        record_host_cap(&host_caps_ref, active_url, 1);
                                    }
                                    let retry_after = parse_retry_after(resp.headers());
                                    let delay = if matches!(
                                        status,
                                        StatusCode::TOO_MANY_REQUESTS
                                            | StatusCode::SERVICE_UNAVAILABLE
                                    ) {
                                        Some(rate_limit_delay(retry_after, consecutive_failures))
                                    } else {
                                        retry_after
                                    };
                                    return Err(AttemptFailure::Retry {
                                        msg: format!("HTTP {status}"),
                                        delay,
                                    });
                                }
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                    describe_status(status, resp.headers()),
                                )));
                            }
                            // A 206 is only meaningful with a matching Content-Range. A server that
                            // omits it (or sends the whole file) would otherwise be written at
                            // `request_offset` and silently splice the wrong bytes into the file.
                            if let Some(encoding) = resp
                                .headers()
                                .get(CONTENT_ENCODING)
                                .and_then(|value| value.to_str().ok())
                                && !encoding.trim().eq_ignore_ascii_case("identity")
                            {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                    "server sent Content-Encoding '{encoding}' on a byte range; refusing to splice encoded bytes"
                                ))));
                            }
                            let Some(content_range) = resp
                                .headers()
                                .get(CONTENT_RANGE)
                                .and_then(|v| v.to_str().ok())
                            else {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                    "server returned 206 without a Content-Range header"
                                        .to_string(),
                                )));
                            };
                            let Some(start) = parse_content_range_start(content_range) else {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                    "server returned 206 with a malformed Content-Range header"
                                        .to_string(),
                                )));
                            };
                            // The segment path requires the strict parse: a
                            // lax start with a malformed end must not pass.
                            if crate::core::http::parse_content_range(content_range).is_none() {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                    "server returned 206 with a malformed Content-Range end/total"
                                        .to_string(),
                                )));
                            }
                            if start != request_offset {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                    "server returned bytes starting at {start}, expected {request_offset}"
                                ))));
                            }
                            let actual_total = match content_range
                                .rsplit_once('/')
                                .map(|(_, total)| total.trim())
                            {
                                Some("*") => None,
                                Some(total) => match total.parse::<u64>() {
                                    Ok(value) => Some(value),
                                    Err(_) => {
                                        return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                            "server returned 206 with a malformed Content-Range total"
                                                .to_string(),
                                        )));
                                    }
                                },
                                None => {
                                    return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                        "server returned 206 with a malformed Content-Range total"
                                            .to_string(),
                                    )));
                                }
                            };
                            if allow_total_conflict_fallback
                                && let (Some(expected), Some(actual)) = (expected_total, actual_total)
                                && actual != expected
                            {
                                // RB-20: the probe total is stale on a fresh start with no
                                // progress; stop the segment workers and retry as a single stream.
                                let _ = restart_signal.send_replace(true);
                                return Err(AttemptFailure::Fatal(SegmentErr::RestartSingleStream));
                            }
                            // End sanity: must not precede the start, and must
                            // stay inside the announced total. (An end short of
                            // the requested segment end is a normal short read.)
                            let range_end = content_range
                                .split_once('/')
                                .and_then(|(range, _)| range.rsplit_once('-'))
                                .and_then(|(_, end)| end.trim().parse::<u64>().ok());
                            match range_end {
                                Some(end) if end < start => {
                                    return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                        "server returned a Content-Range ending at {end} before its start {start}"
                                    ))));
                                }
                                Some(end) if actual_total.is_some_and(|total| end >= total) => {
                                    return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                        "server returned a Content-Range ending at {end} outside the total {actual_total:?}"
                                    ))));
                                }
                                _ => {}
                            }
                            // An end past the requested segment end is tolerated (AR-012,
                            // pinned by tests): the write loop caps every chunk at the
                            // segment remaining, so surplus bytes are sliced off instead
                            // of splicing into neighbouring segments. The body itself
                            // must still stay inside the declared range, though: a
                            // Content-Length or chunked body longer than
                            // `end - start + 1` is a protocol error, never spliced.
                            // The strict parse above guarantees `range_end` is present;
                            // the fallback keeps the old segment cap if that changes.
                            let declared_range_len = range_end.map_or(segment_len, |end| {
                                end.saturating_sub(start).saturating_add(1)
                            });
                            if resp
                                .content_length()
                                .is_some_and(|len| len > declared_range_len)
                            {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                    "server sent a body longer than its declared Content-Range"
                                        .to_string(),
                                )));
                            }
                            // If-Range was sent, but a non-conforming server
                            // can still answer 206 for a changed file of the
                            // same size: compare its validator with ours.
                            let response_etag =
                                resp.headers().get(ETAG).and_then(|v| v.to_str().ok());
                            let response_lm = resp
                                .headers()
                                .get(LAST_MODIFIED)
                                .and_then(|v| v.to_str().ok());
                            if response_validator_mismatch(
                                validator.as_deref(),
                                response_etag,
                                response_lm,
                            ) {
                                // LG-R12-001: a changed validator on a 206 proves the file
                                // changed under us just like a missing one (RB-24 below);
                                // discard the segment layout and restart as a single
                                // stream instead of failing the download outright.
                                let _ = restart_signal.send_replace(true);
                                return Err(AttemptFailure::Fatal(
                                    SegmentErr::RestartSingleStream,
                                ));
                            }
                            // RB-24: once any segment has committed bytes to the .part, a
                            // 206 must repeat the strong validator sent in If-Range;
                            // otherwise the server may have ignored If-Range and spliced
                            // a changed file. The check covers siblings too: this
                            // segment may still be at zero while another segment's
                            // committed bytes are already on disk. A poisoned table
                            // lock fails closed (validator required).
                            let any_committed = match table.lock() {
                                Ok(work) => any_segment_committed(&work.segments),
                                Err(poisoned) => {
                                    any_segment_committed(&poisoned.into_inner().segments)
                                }
                            };
                            if (had_progress || any_committed)
                                && response_validator_missing(
                                    validator.as_deref(),
                                    response_etag,
                                    response_lm,
                                )
                            {
                                let _ = restart_signal.send_replace(true);
                                return Err(AttemptFailure::Fatal(
                                    SegmentErr::RestartSingleStream,
                                ));
                            }
                            if let (Some(expected), Some(actual)) = (expected_total, actual_total)
                                && actual != expected
                            {
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(format!(
                                    "server total changed while resuming: expected {expected}, got {actual}"
                                ))));
                            }

                            let mut stream = resp.bytes_stream();
                            write_buf.clear();
                            spare_buf.clear();
                            let mut seg_done = false;
                            let mut bytes_this_attempt = 0u64;
                            let mut healthy_guard: Option<HealthyGuard> = None;
                            let mut pending: Option<PendingSegmentWrite> = None;
                            // One pinned idle timer for the whole transfer, re-armed at
                            // every select entry like the old per-iteration timeout, so
                            // chunk processing between iterations (throttle, hand-off
                            // drains) never trips the idle bound. Semantics unchanged.
                            let mut idle_sleep =
                                Box::pin(tokio::time::sleep(read_idle_timeout));
                            // Optional per-connection slow-drip budget (D-01): armed once
                            // when the response stream starts and never reset on chunks.
                            let mut budget_sleep = connection_time_budget
                                .map(|limit| Box::pin(tokio::time::sleep(limit)));
                            // Only real progress re-arms the idle bound: a
                            // server dripping empty chunks forever must
                            // still trip the read-idle timeout.
                            let mut progress_since_idle_arm = true;

                            loop {
                                if progress_since_idle_arm {
                                    idle_sleep.as_mut().reset(
                                        tokio::time::Instant::now() + read_idle_timeout,
                                    );
                                    progress_since_idle_arm = false;
                                }
                                tokio::select! {
                                    biased;
                                    _ = seg_cancel.changed() => {
                                        let stop_reason = *seg_cancel.borrow();
                                        match stop_reason {
                                            StopReason::Pause => {
                                                // P-01: drain the in-flight write first so the
                                                // remaining bytes land strictly after it.
                                                drain_pending_write(&mut pending, &mut spare_buf)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                                flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                                return Err(AttemptFailure::Fatal(SegmentErr::Paused));
                                            }
                                            StopReason::CancelRemove => {
                                                // Await the in-flight write before exiting so no
                                                // write outlives the worker or races .part removal.
                                                drain_pending_write(&mut pending, &mut spare_buf)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                                return Err(AttemptFailure::Fatal(SegmentErr::Removed));
                                            }
                                            StopReason::Running | StopReason::CancelPostProcessing => {}
                                        }
                                    }
                                    _ = seg_restart.changed() => {
                                        if *seg_restart.borrow() {
                                            drain_pending_write(&mut pending, &mut spare_buf)
                                                .await
                                                .map_err(AttemptFailure::Fatal)?;
                                            return Err(AttemptFailure::Fatal(
                                                SegmentErr::SiblingRestarted,
                                            ));
                                        }
                                    }
                                    chunk_res = stream.next() => {
                                        let Some(chunk_res) = chunk_res else {
                                            break;
                                        };
                                        let chunk = match chunk_res {
                                            Ok(c) => c,
                                            Err(e) => {
                                                drain_pending_write(&mut pending, &mut spare_buf)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                                flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                                    .await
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
                                        progress_since_idle_arm = true;
                                        if healthy_guard.is_none() {
                                            healthy_guard = Some(HealthyGuard::enter(&healthy));
                                        }
                                        consecutive_failures = 0;

                                        let _ = throttle
                                            .acquire_unless(
                                                chunk.len(),
                                                stop_or_sibling_restart(
                                                    &mut seg_cancel,
                                                    &mut seg_restart,
                                                ),
                                            )
                                            .await;
                                        // A user stop always wins over a sibling restart: flush the
                                        // buffered bytes so a pause keeps every received byte.
                                        let stop_reason = *seg_cancel.borrow();
                                        match stop_reason {
                                            StopReason::Pause => {
                                                drain_pending_write(&mut pending, &mut spare_buf)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                                flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                                return Err(AttemptFailure::Fatal(SegmentErr::Paused));
                                            }
                                            StopReason::CancelRemove => {
                                                drain_pending_write(&mut pending, &mut spare_buf)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                                return Err(AttemptFailure::Fatal(SegmentErr::Removed));
                                            }
                                            StopReason::Running | StopReason::CancelPostProcessing => {}
                                        }
                                        if *seg_restart.borrow() {
                                            drain_pending_write(&mut pending, &mut spare_buf)
                                                .await
                                                .map_err(AttemptFailure::Fatal)?;
                                            return Err(AttemptFailure::Fatal(
                                                SegmentErr::SiblingRestarted,
                                            ));
                                        }

                                        // A chunk that runs past the declared Content-Range
                                        // end is a protocol error: commit the declared
                                        // bytes received so far, then fail instead of
                                        // splicing the undeclared surplus into the .part.
                                        // (A declared Content-Length over the range length
                                        // was already rejected at the headers; this covers
                                        // chunked or otherwise undeclared bodies.)
                                        if body_exceeds_declared_range(
                                            bytes_this_attempt,
                                            chunk.len(),
                                            declared_range_len,
                                        ) {
                                            drain_pending_write(&mut pending, &mut spare_buf)
                                                .await
                                                .map_err(AttemptFailure::Fatal)?;
                                            flush_segment_buf(
                                                &file,
                                                &seg,
                                                &mut write_buf,
                                                &total_live,
                                            )
                                            .await
                                            .map_err(AttemptFailure::Fatal)?;
                                            return Err(AttemptFailure::Fatal(
                                                SegmentErr::Failed(
                                                    "server sent a body longer than its declared Content-Range"
                                                        .to_string(),
                                                ),
                                            ));
                                        }

                                        // Slice the transport chunk into the bounded write
                                        // buffer: a huge chunk must not grow it past
                                        // WRITE_BUF_BYTES. The per-attempt cap is computed
                                        // lock-free from the segment atomics and
                                        // `bytes_this_attempt` (which includes buffered and
                                        // in-flight bytes), so an in-flight blocking write
                                        // never blocks the async read loop on the bounds lock.
                                        let mut accepted_limit = seg
                                            .len
                                            .load(Ordering::Acquire)
                                            .saturating_sub(downloaded_before)
                                            .min(segment_len)
                                            .min(declared_range_len);
                                        let remaining_in_seg =
                                            accepted_limit.saturating_sub(bytes_this_attempt);
                                        let to_copy = chunk.len().min(remaining_in_seg as usize);
                                        let mut copied = 0usize;
                                        while copied < to_copy {
                                            let room = WRITE_BUF_BYTES
                                                .saturating_sub(write_buf.len())
                                                .max(1);
                                            let take = room.min(to_copy - copied);
                                            write_buf
                                                .extend_from_slice(&chunk[copied..copied + take]);
                                            copied += take;
                                            bytes_this_attempt =
                                                bytes_this_attempt.saturating_add(take as u64);
                                            if write_buf.len() >= WRITE_BUF_BYTES {
                                                // Hand the full front buffer to the blocking
                                                // pool, then swap to the spare buffer so the
                                                // next socket read overlaps the disk write. The
                                                // previous in-flight write is drained first to
                                                // keep per-segment writes strictly ordered.
                                                let prev_done =
                                                    drain_pending_write(&mut pending, &mut spare_buf)
                                                        .await
                                                        .map_err(AttemptFailure::Fatal)?;
                                                // P3-2: the drain await can interleave with
                                                // `claim_or_steal_segment` shrinking this
                                                // segment (`seg.len`/bounds end), leaving the
                                                // cap computed for this chunk stale; recompute
                                                // it (same formula) before copying more bytes.
                                                accepted_limit = seg
                                                    .len
                                                    .load(Ordering::Acquire)
                                                    .saturating_sub(downloaded_before)
                                                    .min(segment_len)
                                                    .min(declared_range_len);
                                                if prev_done {
                                                    // The previous write reached the segment
                                                    // end; the bytes buffered now lie beyond it.
                                                    write_buf.clear();
                                                    seg_done = true;
                                                    break;
                                                }
                                                let handle = spawn_flush_segment_buf(
                                                    &file,
                                                    &seg,
                                                    &mut write_buf,
                                                    &total_live,
                                                );
                                                pending = Some(PendingSegmentWrite { handle });
                                                std::mem::swap(&mut write_buf, &mut spare_buf);
                                            }
                                        }
                                        // Near-end check without the bounds lock: `accepted_limit`
                                        // is the total this attempt may accept (from the atomic
                                        // segment length at attempt start) and `bytes_this_attempt`
                                        // already includes buffered + in-flight bytes, so nothing
                                        // is double-counted. Draining the pending write before the
                                        // tail flush keeps per-segment writes strictly ordered and
                                        // propagates a failed write.
                                        if !seg_done
                                            && !write_buf.is_empty()
                                            && bytes_this_attempt >= accepted_limit
                                        {
                                            let prev_done =
                                                drain_pending_write(&mut pending, &mut spare_buf)
                                                    .await
                                                    .map_err(AttemptFailure::Fatal)?;
                                            if prev_done {
                                                seg_done = true;
                                                write_buf.clear();
                                            } else {
                                                seg_done = flush_segment_buf(
                                                    &file,
                                                    &seg,
                                                    &mut write_buf,
                                                    &total_live,
                                                )
                                                .await
                                                .map_err(AttemptFailure::Fatal)?;
                                            }
                                        }
                                        if seg_done {
                                            break;
                                        }
                                    }
                                    _ = &mut idle_sleep => {
                                        // Commit the bytes received so far before retrying;
                                        // otherwise a trickling server makes no progress and
                                        // the same bytes are downloaded forever.
                                        drain_pending_write(&mut pending, &mut spare_buf)
                                            .await
                                            .map_err(AttemptFailure::Fatal)?;
                                        flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                            .await
                                            .map_err(AttemptFailure::Fatal)?;
                                        return Err(AttemptFailure::Retry {
                                            msg: "read idle timeout".to_string(),
                                            delay: None,
                                        });
                                    }
                                    _ = async {
                                        match budget_sleep.as_mut() {
                                            Some(sleep) => sleep.await,
                                            None => std::future::pending::<()>().await,
                                        }
                                    } => {
                                        // Commit received bytes cleanly, then fail without
                                        // retrying the same slow-drip connection in a loop.
                                        drain_pending_write(&mut pending, &mut spare_buf)
                                            .await
                                            .map_err(AttemptFailure::Fatal)?;
                                        flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                            .await
                                            .map_err(AttemptFailure::Fatal)?;
                                        return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                            "connection time budget exceeded".to_string(),
                                        )));
                                    }
                                }
                            }

                            // P-01: drain the in-flight write first, then flush the
                            // remaining front buffer so per-segment writes stay ordered and
                            // every byte received before EOF/error lands.
                            let prev_done = drain_pending_write(&mut pending, &mut spare_buf)
                                .await
                                .map_err(AttemptFailure::Fatal)?;
                            if prev_done {
                                seg_done = true;
                                write_buf.clear();
                            }
                            if !seg_done {
                                seg_done =
                                    flush_segment_buf(&file, &seg, &mut write_buf, &total_live)
                                        .await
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
                                if seg.downloaded.load(Ordering::Relaxed)
                                    .saturating_sub(downloaded_before)
                                    >= MIN_EOF_RETRY_BYTES
                                {
                                    own_retries = 0;
                                    coop_retries = 0;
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
                                        let stop_reason = *seg_cancel.borrow();
                                        match stop_reason {
                                            StopReason::Pause => return Err(SegmentErr::Paused),
                                            StopReason::CancelRemove => return Err(SegmentErr::Removed),
                                            StopReason::Running | StopReason::CancelPostProcessing => {}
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
        let mut meta_interval = tokio::time::interval(META_FLUSH_INTERVAL);
        meta_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        meta_interval.tick().await;
        let mut first_error: Option<SegmentErr> = None;
        let mut restart_resp: Option<Response> = None;
        let mut total_conflict = false;
        // LG-R17-002: the coordinator re-probe's fresh target + generation, set only on the
        // differ branch; the outcome fill prefers it over a same-generation worker observe
        // that landed in the cell after the coordinator's `observe_fresh`.
        let mut coordinator_fresh: Option<(u64, Arc<str>)> = None;

        // WHY: `JoinSet::join_next()` is cancel-safe across `select!` branches (unlike `Vec::remove(0)`).
        loop {
            tokio::select! {
                _ = meta_interval.tick() => {
                    // WHY: snapshot the counters first, then make those bytes durable, and only
                    // then persist the meta: it must never claim bytes the disk may not hold.
                    // WHY (AIO P2-1): the snapshot waits on segment locks that a slow positional
                    // write can hold for seconds; it runs on the blocking pool so the Tokio
                    // workers keep servicing body reads.
                    let synced_meta =
                        sync_meta_from_work_async(Arc::clone(&work_table), meta).await;
                    *meta = synced_meta;
                    // P-02: a tick with no new bytes would only pay a whole-file
                    // FlushFileBuffers plus a meta rewrite, so skip it entirely.
                    // The same holds once every byte is committed: the final
                    // sync after the join loop makes the data durable and
                    // finalize removes the meta, so a periodic flush here
                    // would only delay observing the finished workers (this
                    // branch awaits the flush before `join_next` runs again).
                    let synced_bytes: u64 = meta.segments.iter().map(|s| s.downloaded).sum();
                    if synced_bytes == last_flushed_bytes
                        || meta
                            .total_bytes
                            .is_some_and(|total| synced_bytes >= total)
                    {
                        continue;
                    }
                    // LG-003: never persist a snapshot that does not tile the
                    // file (a work-steal mid-snapshot can produce one); the
                    // previous valid meta stays on disk for the next tick.
                    if !meta.segments_form_partition() {
                        continue;
                    }
                    // Target folder renamed/deleted/junction-swapped
                    // mid-transfer: writing meta by path would recreate
                    // the old folder and split it from the .part (which
                    // lives in the renamed folder via its open handle).
                    // Skip the save; finalize detects the identity change
                    // and fails loudly with the partial data kept.
                    let dir_unchanged = {
                        let parent = item
                            .target_path
                            .parent()
                            .filter(|parent| !parent.as_os_str().is_empty())
                            .map(std::path::Path::to_path_buf)
                            .unwrap_or_else(|| std::path::PathBuf::from("."));
                        tokio::task::spawn_blocking(move || {
                            crate::io::win32_file::dir_identity(&parent) == Some(expected_dir)
                        })
                        .await
                        .unwrap_or(false)
                    };
                    if !dir_unchanged {
                        crate::io::diag::note(&format!(
                            "target folder for download {:?} changed during the transfer; skipping resume-metadata save instead of recreating it",
                            item.id
                        ));
                        continue;
                    }
                    if sync_part_file(&shared_file).await
                        && save_part_meta_presealed_async(
                            item.meta_path.clone(),
                            meta,
                            presealed_url.as_ref(),
                        )
                        .await
                    {
                        last_flushed_bytes = synced_bytes;
                    }
                }
                _ = restart_rx.changed() => {}
                _ = reprobe_rx.changed() => {
                    // LG-R12-004: a worker claimed the one-shot re-probe after a rejection on
                    // a non-original target. Re-probe the original URL here, where the shared
                    // item/engine state is available; the claim is never reset, so a failed
                    // probe only leaves a diagnostic note and the workers keep their
                    // original-URL fallback / current cell target.
                    if *reprobe_rx.borrow() {
                        match self.probe_url(item, &cancel_rx).await {
                            Ok(fresh) => {
                                let unchanged = fresh.total_bytes == probe.total_bytes
                                    && fresh.etag == probe.etag
                                    && fresh.last_modified == probe.last_modified;
                                if unchanged {
                                    redirect_cell
                                        .observe_fresh(Arc::from(fresh.final_url.as_str()));
                                } else {
                                    // The representation changed under us: discard the
                                    // segment layout like LG-R12-001, but carry the fresh
                                    // target through the outcome so the caller's rangeless
                                    // retry does not GET the stale probe target.
                                    let _ = restart_tx.send_replace(true);
                                    total_conflict = true;
                                    let fresh_url: Arc<str> =
                                        Arc::from(fresh.final_url.as_str());
                                    let generation =
                                        redirect_cell.observe_fresh(Arc::clone(&fresh_url));
                                    coordinator_fresh = Some((generation, fresh_url));
                                }
                            }
                            Err(abort) => {
                                let reason = match &abort {
                                    TaskAbort::Failed(msg) => msg.clone(),
                                    TaskAbort::Paused => "paused".to_string(),
                                    TaskAbort::Removed => "removed".to_string(),
                                };
                                crate::io::diag::note(&format!(
                                    "redirect re-probe failed; keeping current target: {reason}"
                                ));
                            }
                        }
                        // Release workers waiting on the re-probe outcome,
                        // whatever it was; they re-read the cell generation
                        // to decide between the fresh target and the
                        // original-URL fallback.
                        let _ = reprobe_done_tx.send_replace(true);
                    }
                }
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
                        Ok(Err(SegmentErr::RestartSingleStream)) => {
                            total_conflict = true;
                            let _ = restart_tx.send_replace(true);
                        }
                        Ok(Err(err)) => {
                            if first_error.is_none() {
                                if matches!(err, SegmentErr::Failed(_)) {
                                    // WHY: do not wait on stalled siblings once the download failed.
                                    let _ = restart_tx.send_replace(true);
                                }
                                first_error = Some(err);
                            }
                        }
                        Err(join_err) => {
                            if first_error.is_none() {
                                let _ = restart_tx.send_replace(true);
                                first_error = Some(SegmentErr::Failed(join_err.to_string()));
                            }
                        }
                    }
                }
            }
        }

        let synced_meta = sync_meta_from_work_async(Arc::clone(&work_table), meta).await;
        *meta = synced_meta;
        let part_synced = sync_part_file(&shared_file).await;

        // LG-001: a user stop recorded by any worker (or still pending on
        // the stop watch) wins over a 200 OK restart / total conflict: the
        // caller must keep the resumable part/meta instead of wiping them
        // and downloading the whole file against the stop signal.
        let user_stop_abort = match *cancel_rx.borrow() {
            StopReason::Pause => Some(TaskAbort::Paused),
            StopReason::CancelRemove => Some(TaskAbort::Removed),
            StopReason::Running | StopReason::CancelPostProcessing => None,
        };
        // Peek instead of take(): a non-stop error (e.g. a total conflict on
        // resume) must stay in `first_error` for the failure return below,
        // not be silently swallowed into an Ok.
        match first_error {
            Some(err @ (SegmentErr::Paused | SegmentErr::Removed)) => {
                return Err(RangedOutcome::Abort {
                    abort: map_segment_err(err, *cancel_rx.borrow()),
                    part_synced,
                });
            }
            other => {
                first_error = other;
            }
        }
        if (restart_resp.is_some() || total_conflict)
            && let Some(abort) = user_stop_abort
        {
            return Err(RangedOutcome::Abort { abort, part_synced });
        }
        if let Some(resp) = restart_resp {
            return Err(RangedOutcome::ServerRestarted(Box::new(resp)));
        }
        if total_conflict {
            return Err(RangedOutcome::RestartSingleStream {
                final_url: redirect_cell.outcome_final_url(coordinator_fresh),
                had_progress,
            });
        }

        if let Some(err) = first_error {
            return Err(RangedOutcome::Abort {
                abort: map_segment_err(err, *cancel_rx.borrow()),
                part_synced,
            });
        }

        if !part_synced {
            return Err(RangedOutcome::Abort {
                abort: TaskAbort::Failed("failed to flush the downloaded data to disk".to_string()),
                part_synced: false,
            });
        }

        Ok(())
    }

    pub(in crate::core) async fn run_single_stream_from_response(
        &self,
        item: &mut DownloadItem,
        resp: Response,
        cancel_rx: &watch::Receiver<StopReason>,
        live_bytes: &Arc<AtomicU64>,
    ) -> Result<(), TaskAbort> {
        // LG-001: a stop requested while the ranged workers were winding
        // down (e.g. Pause racing a 200 OK) is honored before the part
        // file is truncated below, so the caller keeps part/meta then.
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running | StopReason::CancelPostProcessing => {}
        }
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return Err(TaskAbort::Paused);
        }
        // LeanGet requests identity bytes and disables automatic decompression so resumed
        // offsets stay valid. A non-conforming server that encodes anyway must not have its
        // encoded payload published under the requested filename.
        if let Some(encoding) = resp
            .headers()
            .get(CONTENT_ENCODING)
            .and_then(|value| value.to_str().ok())
            && !encoding.trim().eq_ignore_ascii_case("identity")
        {
            return Err(TaskAbort::Failed(format!(
                "server sent Content-Encoding '{encoding}' for an identity request; refusing to save encoded bytes"
            )));
        }
        // A 206 here means the server ignored our rangeless request and
        // sent a partial body: the Content-Length is then the *partial*
        // length, and trusting it as the total would publish a truncated
        // file as complete. Only a well-formed range starting at 0 and
        // covering the whole representation is acceptable.
        if resp.status() == StatusCode::PARTIAL_CONTENT {
            let declared = resp.content_length();
            let range_ok = resp
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(crate::core::http::parse_content_range)
                .is_some_and(|(start, end, total)| {
                    // checked: a hostile end=u64::MAX must not wrap to 0.
                    start == 0
                        && end.checked_add(1).is_some_and(|past_end| {
                            declared.is_some_and(|len| past_end == len)
                                // RB-19: an unknown total (`*`) does not prove this range
                                // covers the whole representation; require a numeric total.
                                && total == Some(past_end)
                        })
                });
            if !range_ok {
                return Err(TaskAbort::Failed(
                    "server returned a partial response to a non-ranged request; refusing to trust its length"
                        .to_string(),
                ));
            }
        }
        if let Some(len) = resp.content_length() {
            item.total_bytes = Some(len);
            item.supports_ranges = false;
            self.sync_item_metadata(item);
        }
        // The total this stream may not exceed: the response Content-Length
        // when present, otherwise the probed total already on the item (a
        // chunked body longer than that must abort mid-stream instead of
        // filling the disk until EOF). `None` means no bound is known.
        let known_total = item.total_bytes;

        // The response passed its checks and is about to replace the
        // .part: only now may the resume meta go (a 403/failed restart
        // before this point kept .part/.meta intact).
        remove_file_async(item.meta_path.clone()).await;
        // Opening/truncating the part file is blocking disk I/O: keep it off the runtime just like
        // the ranged path, which reserves files through `spawn_blocking`.
        let part_path = item.part_path.clone();
        let file = Arc::new(
            tokio::task::spawn_blocking(move || {
                if crate::core::archive::is_reparse_or_symlink(&part_path) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "part path is a symbolic link; refusing to follow it",
                    ));
                }
                crate::io::atomic_fs::open_no_reparse(&part_path, false, true)
            })
            .await
            .map_err(|e| TaskAbort::Failed(e.to_string()))?
            .map_err(|e| TaskAbort::Failed(e.to_string()))?,
        );

        let mut offset = 0u64;
        let mut stream = resp.bytes_stream();
        let mut cancel_watch = cancel_rx.clone();
        // P-14: the two reusable 512 KiB buffers mirror the ranged workers: a full front buffer
        // is handed to the blocking pool while the socket read continues into the spare buffer.
        let mut write_buf = Vec::with_capacity(WRITE_BUF_BYTES);
        let mut spare_buf = Vec::with_capacity(WRITE_BUF_BYTES);
        let mut pending: Option<PendingSingleStreamWrite> = None;
        // One pinned idle timer for the whole transfer, re-armed at every
        // select entry like the old per-iteration timeout, so chunk
        // processing between iterations never trips the idle bound.
        let mut idle_sleep = Box::pin(tokio::time::sleep(self.read_idle_timeout));
        // Optional per-connection slow-drip budget (D-01): armed once
        // before the loop and never reset on incoming chunks.
        let mut budget_sleep = self
            .connection_time_budget()
            .map(|limit| Box::pin(tokio::time::sleep(limit)));
        // Only real progress re-arms the idle bound (empty-chunk drip).
        let mut progress_since_idle_arm = true;

        loop {
            // P-14: commit a finished in-flight write as soon as it lands instead of waiting for
            // the next 512 KiB hand-off. Otherwise `live_bytes` (progress, speed sampling and the
            // pause/abort paths) lags a whole buffer, and a small single-stream download would
            // publish its first progress only at EOF. `is_finished` keeps this a cheap poll: a
            // still-running write is left alone and drained by the next hand-off or exit.
            if pending.as_ref().is_some_and(|p| p.handle.is_finished()) {
                drain_pending_single_stream_or_truncate(
                    &file,
                    &mut pending,
                    &mut spare_buf,
                    &mut offset,
                    live_bytes,
                )
                .await?;
            }
            if progress_since_idle_arm {
                idle_sleep
                    .as_mut()
                    .reset(tokio::time::Instant::now() + self.read_idle_timeout);
                progress_since_idle_arm = false;
            }
            tokio::select! {
                biased;
                _ = cancel_watch.changed() => {
                    let stop_reason = *cancel_watch.borrow();
                    match stop_reason {
                        StopReason::Pause => {
                            drain_and_flush_single_stream(
                                &file,
                                &mut pending,
                                &mut write_buf,
                                &mut spare_buf,
                                &mut offset,
                                live_bytes,
                            )
                            .await?;
                            item.downloaded_bytes = offset;
                            return Err(TaskAbort::Paused);
                        }
                        StopReason::CancelRemove => {
                            drain_and_flush_single_stream(
                                &file,
                                &mut pending,
                                &mut write_buf,
                                &mut spare_buf,
                                &mut offset,
                                live_bytes,
                            )
                            .await?;
                            drop(file);
                            remove_file_async(item.part_path.clone()).await;
                            return Err(TaskAbort::Removed);
                        }
                        StopReason::Running | StopReason::CancelPostProcessing => {}
                    }
                }
                chunk_res = stream.next() => {
                    let Some(chunk_res) = chunk_res else {
                        break;
                    };
                    let chunk = match chunk_res {
                        Ok(chunk) => chunk,
                        Err(e) => {
                            drain_and_flush_single_stream(
                                &file,
                                &mut pending,
                                &mut write_buf,
                                &mut spare_buf,
                                &mut offset,
                                live_bytes,
                            )
                            .await?;
                            item.downloaded_bytes = offset;
                            return Err(TaskAbort::Failed(e.to_string()));
                        }
                    };
                    if chunk.is_empty() {
                        continue;
                    }
                    progress_since_idle_arm = true;
                    let _ = self
                        .throttle
                        .acquire_unless(chunk.len(), stop_requested(&mut cancel_watch))
                        .await;
                    let stop_reason = *cancel_watch.borrow();
                    match stop_reason {
                        StopReason::Pause => {
                            drain_and_flush_single_stream(
                                &file,
                                &mut pending,
                                &mut write_buf,
                                &mut spare_buf,
                                &mut offset,
                                live_bytes,
                            )
                            .await?;
                            item.downloaded_bytes = offset;
                            return Err(TaskAbort::Paused);
                        }
                        StopReason::CancelRemove => {
                            drain_and_flush_single_stream(
                                &file,
                                &mut pending,
                                &mut write_buf,
                                &mut spare_buf,
                                &mut offset,
                                live_bytes,
                            )
                            .await?;
                            drop(file);
                            remove_file_async(item.part_path.clone()).await;
                            return Err(TaskAbort::Removed);
                        }
                        StopReason::Running | StopReason::CancelPostProcessing => {}
                    }
                    // Abort as soon as the body runs past the known total:
                    // writing it all out and failing the EOF length check
                    // would let a lying or endless chunked body fill the
                    // disk. The bytes up to the total stay committed, the
                    // overlong chunk is never written.
                    if single_stream_exceeds_total(
                        known_total,
                        offset,
                        pending.as_ref().map_or(0, |write| write.bytes),
                        write_buf.len(),
                        chunk.len(),
                    ) {
                        drain_and_flush_single_stream(
                            &file,
                            &mut pending,
                            &mut write_buf,
                            &mut spare_buf,
                            &mut offset,
                            live_bytes,
                        )
                        .await?;
                        item.downloaded_bytes = offset;
                        return Err(TaskAbort::Failed(format!(
                            "server sent more bytes than the announced total of {} bytes",
                            known_total.unwrap_or_default()
                        )));
                    }
                    // Same bounded slicing as the ranged path.
                    let mut copied = 0usize;
                    while copied < chunk.len() {
                        let room = WRITE_BUF_BYTES.saturating_sub(write_buf.len()).max(1);
                        let take = room.min(chunk.len() - copied);
                        write_buf.extend_from_slice(&chunk[copied..copied + take]);
                        copied += take;
                        if write_buf.len() >= WRITE_BUF_BYTES {
                            // Drain the previous in-flight write first: writes stay strictly
                            // ordered and the hand-off uses the committed offset. Then swap to
                            // the spare buffer so the next read overlaps this disk write.
                            drain_pending_single_stream_or_truncate(
                                &file,
                                &mut pending,
                                &mut spare_buf,
                                &mut offset,
                                live_bytes,
                            )
                            .await?;
                            let bytes = write_buf.len();
                            let handle = spawn_flush_single_stream_buf(&file, &mut write_buf, offset);
                            pending = Some(PendingSingleStreamWrite { handle, bytes });
                            std::mem::swap(&mut write_buf, &mut spare_buf);
                        }
                    }
                }
                _ = &mut idle_sleep => {
                    drain_and_flush_single_stream(
                        &file,
                        &mut pending,
                        &mut write_buf,
                        &mut spare_buf,
                        &mut offset,
                        live_bytes,
                    )
                    .await?;
                    item.downloaded_bytes = offset;
                    return Err(TaskAbort::Failed("read idle timeout".to_string()));
                }
                _ = async {
                    match budget_sleep.as_mut() {
                        Some(sleep) => sleep.await,
                        None => std::future::pending::<()>().await,
                    }
                } => {
                    drain_and_flush_single_stream(
                        &file,
                        &mut pending,
                        &mut write_buf,
                        &mut spare_buf,
                        &mut offset,
                        live_bytes,
                    )
                    .await?;
                    item.downloaded_bytes = offset;
                    return Err(TaskAbort::Failed(
                        "connection time budget exceeded".to_string(),
                    ));
                }
            }
        }

        // P-14: drain the in-flight write first, then flush the remaining front buffer so
        // per-stream writes stay ordered and every received byte lands before the length check
        // and the final `sync_data`.
        drain_and_flush_single_stream(
            &file,
            &mut pending,
            &mut write_buf,
            &mut spare_buf,
            &mut offset,
            live_bytes,
        )
        .await?;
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
        match tokio::task::spawn_blocking(move || sync_file_data(&file)).await {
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
}

#[cfg(test)]
mod tests;

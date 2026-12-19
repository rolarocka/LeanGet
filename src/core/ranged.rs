//! Multi-segment ranged transfers, single-stream fallback and segment work-stealing.

use std::fs::File;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use reqwest::header::{
    ACCEPT_ENCODING, AUTHORIZATION, CONTENT_ENCODING, CONTENT_RANGE, COOKIE, ETAG, IF_RANGE,
    LAST_MODIFIED, RANGE, REFERER, USER_AGENT,
};
use reqwest::{Response, StatusCode};
use tokio::sync::watch;
use tokio::task::JoinSet;
use url::Url;

use crate::core::engine::*;
use crate::core::http::*;
use crate::core::model::{DownloadItem, PartMeta, SegmentState};
use crate::core::part_file::*;

pub(in crate::core) const WRITE_BUF_BYTES: usize = 512 * 1024; // 512 KiB write coalescing buffer

/// True when a 206 response carries a validator of the same kind as the
/// `If-Range` validator we sent, but with a different value: the file
/// changed under us and splicing its bytes into the old `.part` would
/// corrupt it. A missing response validator cannot be checked and passes
/// (the probe/`If-Range` exchange already ran); an ETag validator is only
/// compared against `ETag`, a date validator only against `Last-Modified`.
fn response_validator_mismatch(
    sent_validator: Option<&str>,
    response_etag: Option<&str>,
    response_last_modified: Option<&str>,
) -> bool {
    let Some(sent) = sent_validator.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    let is_etag = sent.starts_with('"') || sent.starts_with("W/\"");
    let response = if is_etag {
        response_etag
    } else {
        response_last_modified
    };
    response
        .map(str::trim)
        .is_some_and(|value| !value.is_empty() && value != sent)
}

/// RB-24: true when a 206 does not repeat the same-kind validator we sent in `If-Range`.
/// Once any bytes are already on disk, a missing response validator cannot prove the server
/// kept the representation, so the range must not be spliced into the existing `.part`.
fn response_validator_missing(
    sent_validator: Option<&str>,
    response_etag: Option<&str>,
    response_last_modified: Option<&str>,
) -> bool {
    let Some(sent) = sent_validator.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    let is_etag = sent.starts_with('"') || sent.starts_with("W/\"");
    let response = if is_etag {
        response_etag
    } else {
        response_last_modified
    };
    response.is_none_or(|value| value.trim().is_empty())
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
    /// RB-20 / RB-24: the ranged path cannot be trusted (fresh-start 206 total disagreed with
    /// the probe, or a resumed 206 omitted the If-Range validator); the caller discards the
    /// segment layout and retry once as a rangeless GET.
    RestartSingleStream,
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
    fn current_range(&self) -> Option<(u64, u64)> {
        let b = self.bounds.lock().ok()?;
        (b.pos <= b.end).then_some((b.pos, b.end))
    }
}

pub(in crate::core) struct WorkTable {
    pub(in crate::core) segments: Vec<Arc<ActiveSegment>>,
    pub(in crate::core) next_unclaimed: usize,
}

pub(in crate::core) fn claim_or_steal_segment(
    table: &Mutex<WorkTable>,
    counters: Option<&SegmentCounterList>,
) -> Option<(Arc<ActiveSegment>, u64, u64)> {
    let mut wt = table.lock().ok()?;
    while wt.next_unclaimed < wt.segments.len() {
        let idx = wt.next_unclaimed;
        wt.next_unclaimed += 1;
        // Borrow the table entry and clone only the Arc handed to the caller:
        // one refcount bump per claim instead of a throwaway local clone.
        let seg = &wt.segments[idx];
        if let Ok(b) = seg.bounds.lock()
            && b.pos <= b.end
        {
            return Some((Arc::clone(seg), b.pos, b.end));
        }
    }

    if wt.segments.len() >= MAX_DYNAMIC_SEGMENTS {
        return None;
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
    let seg = wt.segments.last()?;
    let b = seg.bounds.lock().ok()?;
    Some((Arc::clone(seg), b.pos, b.end))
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

/// Drains the in-flight write first, then flushes the front buffer so single-stream writes stay
/// strictly ordered and every byte received before an exit lands before `offset` is published
/// (P-14). Used on pause, cancel/remove, timeout, stream error and EOF/completion.
async fn drain_and_flush_single_stream(
    file: &Arc<File>,
    pending: &mut Option<PendingSingleStreamWrite>,
    write_buf: &mut Vec<u8>,
    spare_buf: &mut Vec<u8>,
    offset: &mut u64,
    live_bytes: &Arc<AtomicU64>,
) -> Result<(), TaskAbort> {
    drain_pending_single_stream(pending, spare_buf, offset, live_bytes).await?;
    flush_single_stream(file, write_buf, offset, live_bytes).await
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
        } = context;
        // P-02: seal the meta URL once for the whole session; periodic saves reuse the
        // ciphertext instead of one DPAPI/LSASS RPC per tick. A failed seal degrades to the
        // ordinary per-save sealing path (with its refusal and throttled-note semantics).
        let presealed_url = preseal_meta_url(&meta.url);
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
        let validator = if_range_validator(meta, probe.date.as_deref());
        let expected_total = meta.total_bytes;
        // RB-20: only a fresh start (no saved progress) may adopt a differing 206 total by
        // falling back to a rangeless GET; resumed partial data must keep failing on a mismatch.
        let had_progress = meta.segments.iter().any(|segment| segment.downloaded > 0);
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
            let redirect_url = probe.final_url.clone();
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
            let total_live = Arc::clone(&live_bytes);
            let table = Arc::clone(&work_table);
            let counters = ctrl_counters.clone();
            let healthy = Arc::clone(&healthy_workers);
            let mut seg_cancel = cancel_rx.clone();
            let mut seg_restart = restart_rx.clone();
            let restart_signal = restart_tx.clone();

            join_set.spawn(async move {
                let mut use_original_url = false;
                // P-01: the worker keeps both write buffers for its whole lifetime; they are
                // reused across flushes and retry attempts instead of one allocation per attempt.
                let mut write_buf = Vec::with_capacity(WRITE_BUF_BYTES);
                let mut spare_buf = Vec::with_capacity(WRITE_BUF_BYTES);
                loop {
                    let Some((seg, _, _)) = claim_or_steal_segment(&table, counters.as_ref())
                    else {
                        return Ok(());
                    };

                    let mut own_retries = 0u32;
                    let mut coop_retries = 0u32;
                    let mut consecutive_failures = 0u32;

                    while let Some((request_offset, end_offset)) = seg.current_range() {
                        // WHY: A sibling that failed fatally or saw `200 OK` already signalled a
                        // restart. Do not open another request (or wait on its headers) first.
                        if *seg_restart.borrow() {
                            return Err(SegmentErr::SiblingRestarted);
                        }
                        let active_url = if use_original_url {
                            &original_url
                        } else {
                            &redirect_url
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
                        if let Some(ref ua) = user_agent && header_value_is_valid(ua) {
                            req = req.header(USER_AGENT, ua);
                        }
                        // Cookies belong to the original download URL. Referrers are reduced to
                        // their origin when the redirect target differs, so page tokens do not
                        // follow the request to another host.
                        let send_referer = referrer
                            .as_deref()
                            .and_then(|value| referer_for_request(value, active_url));
                        if let Some(ref referer) = send_referer && header_value_is_valid(referer) {
                            req = req.header(REFERER, referer);
                        }
                        if same_origin(&original_url, active_url)
                            && let Some(ref c) = cookies
                            && header_value_is_valid(c)
                        {
                            req = req.header(COOKIE, c);
                        }
                        if same_origin(&original_url, active_url)
                            && let Some(ref auth) = url_auth_header
                            && header_value_is_valid(auth)
                        {
                            req = req.header(AUTHORIZATION, auth);
                        }
                        req = req
                            .header(RANGE, format!("bytes={request_offset}-{end_offset}"))
                            .header(ACCEPT_ENCODING, "identity");
                        // Validator may come from on-disk meta: gate it like the
                        // other headers instead of forwarding unchecked values.
                        if let Some(ref val) = validator
                            && header_value_is_valid(val)
                        {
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
                        // with `seg.len` (which a work-steal can shrink) it caps every chunk.
                        let segment_len = end_offset
                            .saturating_sub(request_offset)
                            .saturating_add(1);

                        let attempt_outcome: Result<(), AttemptFailure> = async {
                            enum HeaderOutcome {
                                Stopped(StopReason),
                                SiblingRestarted,
                                TimedOut,
                                Response(Result<Response, RedirectError>),
                            }

                            // A restart may already be signalled before the select starts; in that
                            // case `changed()` would never fire, so check it explicitly.
                            if *seg_restart.borrow() {
                                return Err(AttemptFailure::Fatal(SegmentErr::SiblingRestarted));
                            }
                            let header_outcome = tokio::select! {
                                biased;
                                _ = seg_cancel.changed() => {
                                    HeaderOutcome::Stopped(*seg_cancel.borrow())
                                }
                                _ = seg_restart.changed() => {
                                    HeaderOutcome::SiblingRestarted
                                }
                                result = tokio::time::timeout(
                                    header_timeout,
                                    send_with_origin_guarded_redirects(&client, req),
                                ) => {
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
                                HeaderOutcome::Stopped(
                                    StopReason::Running | StopReason::CancelPostProcessing,
                                ) => {
                                    return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                        "download stop state changed unexpectedly".to_string(),
                                    )));
                                }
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
                                let _ = restart_signal.send_replace(true);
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
                            // of splicing into neighbouring segments.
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
                                return Err(AttemptFailure::Fatal(SegmentErr::Failed(
                                    "server file changed during download (validator mismatch on a ranged response)"
                                        .to_string(),
                                )));
                            }
                            // RB-24: a resume/retry with bytes already on disk requires the 206
                            // to repeat the strong validator sent in If-Range; otherwise the
                            // server may have ignored If-Range and spliced a changed file.
                            if (had_progress || seg.downloaded.load(Ordering::Relaxed) > 0)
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

                            loop {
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
                                    chunk_res = tokio::time::timeout(read_idle_timeout, stream.next()) => {
                                        let chunk_res = match chunk_res {
                                            Ok(value) => value,
                                            Err(_) => {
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
                                        };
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

                                        // Slice the transport chunk into the bounded write
                                        // buffer: a huge chunk must not grow it past
                                        // WRITE_BUF_BYTES. The per-attempt cap is computed
                                        // lock-free from the segment atomics and
                                        // `bytes_this_attempt` (which includes buffered and
                                        // in-flight bytes), so an in-flight blocking write
                                        // never blocks the async read loop on the bounds lock.
                                        let accepted_limit = seg
                                            .len
                                            .load(Ordering::Acquire)
                                            .saturating_sub(downloaded_before)
                                            .min(segment_len);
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
                    let synced_bytes: u64 = meta.segments.iter().map(|s| s.downloaded).sum();
                    if synced_bytes == last_flushed_bytes {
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

        if let Some(resp) = restart_resp {
            return Err(RangedOutcome::ServerRestarted(Box::new(resp)));
        }
        if total_conflict {
            return Err(RangedOutcome::RestartSingleStream);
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

        // Opening/truncating the part file is blocking disk I/O: keep it off the runtime just like
        // the ranged path, which reserves files through `spawn_blocking`.
        let part_path = item.part_path.clone();
        let file = Arc::new(
            tokio::task::spawn_blocking(move || {
                if part_path
                    .symlink_metadata()
                    .map(|m| m.file_type().is_symlink())
                    .unwrap_or(false)
                {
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

        loop {
            // P-14: commit a finished in-flight write as soon as it lands instead of waiting for
            // the next 512 KiB hand-off. Otherwise `live_bytes` (progress, speed sampling and the
            // pause/abort paths) lags a whole buffer, and a small single-stream download would
            // publish its first progress only at EOF. `is_finished` keeps this a cheap poll: a
            // still-running write is left alone and drained by the next hand-off or exit.
            if pending.as_ref().is_some_and(|p| p.handle.is_finished()) {
                drain_pending_single_stream(&mut pending, &mut spare_buf, &mut offset, live_bytes)
                    .await?;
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
                chunk_res = tokio::time::timeout(self.read_idle_timeout, stream.next()) => {
                    let chunk_res = match chunk_res {
                        Ok(value) => value,
                        Err(_) => {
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
                    };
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
                            drain_pending_single_stream(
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::*;
    use crate::core::model::*;
    use crate::core::test_support::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    #[test]
    fn response_validator_mismatch_compares_the_same_kind() {
        // ETag validator vs changed ETag: mismatch. Same value: ok.
        assert!(response_validator_mismatch(
            Some("\"abc\""),
            Some("\"def\""),
            None
        ));
        assert!(!response_validator_mismatch(
            Some("\"abc\""),
            Some("\"abc\""),
            Some("Wed, 21 Oct 2015 07:28:00 GMT")
        ));
        // Date validator vs changed Last-Modified: mismatch; an ETag on the
        // response alone cannot be compared against a date.
        assert!(response_validator_mismatch(
            Some("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some("\"abc\""),
            Some("Thu, 22 Oct 2015 07:28:00 GMT")
        ));
        assert!(!response_validator_mismatch(
            Some("Wed, 21 Oct 2015 07:28:00 GMT"),
            Some("\"abc\""),
            None
        ));
        // Nothing sent / nothing returned: no check possible.
        assert!(!response_validator_mismatch(None, Some("\"abc\""), None));
        assert!(!response_validator_mismatch(Some("\"abc\""), None, None));
    }

    #[test]
    fn response_validator_missing_requires_the_same_kind_we_sent() {
        let lm = "Wed, 21 Oct 2015 07:28:00 GMT";
        assert!(response_validator_missing(Some("\"abc\""), None, Some(lm)));
        assert!(!response_validator_missing(
            Some("\"abc\""),
            Some("\"abc\""),
            None
        ));
        assert!(response_validator_missing(Some(lm), Some("\"abc\""), None));
        assert!(!response_validator_missing(Some(lm), None, Some(lm)));
        assert!(!response_validator_missing(None, None, None));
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

    // P-01: double-buffered segment workers hand off full 512 KiB buffers to the blocking
    // pool while reading the next bytes. A payload larger than one buffer per segment must
    // come out byte-identical across all segments.
    #[tokio::test]
    async fn double_buffered_multi_segment_download_is_byte_identical() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_dblbuf_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        // 4 segments, > 512 KiB each: every worker hands off at least one full buffer and
        // flushes the remainder at EOF.
        let total = 3 * 1024 * 1024 + 7_777;
        let payload: Vec<u8> = (0..total).map(|i| ((i * 17 + 3) % 251) as u8).collect();
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload.clone())),
            etag: Arc::new(Mutex::new("\"dbl1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(1),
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
        assert!(!done.part_path.exists());
        assert!(!done.meta_path.exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // P-18: the chunk cap must not read the segment bounds mutex that an in-flight 512 KiB
    // blocking write holds, and must not subtract the pending write twice. With the old
    // `remaining() - write_buf - pending` cap, a pending write that committed before the lock
    // was read was subtracted twice; near segment end this could drop the sub-buffer tail, hit
    // unexpected EOF and retry with an extra Range request after a 1 s backoff.
    #[tokio::test]
    async fn double_buffered_multi_segment_download_does_not_retry_the_sub_buffer_tail() {
        let dir = fresh_dir("dblbuf_tail");
        let total = 3 * 1024 * 1024 + 7_777;
        let payload: Vec<u8> = (0..total).map(|i| ((i * 29 + 5) % 251) as u8).collect();
        let range_requests = Arc::new(AtomicUsize::new(0));
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload.clone())),
            etag: Arc::new(Mutex::new("\"dbl-tail\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::ZERO,
            range_requests: Arc::clone(&range_requests),
        })
        .await;

        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), payload);
        assert!(!done.part_path.exists());
        assert!(!done.meta_path.exists());
        // 4 segments of ~788 KiB each: above the 512 KiB write buffer (so each worker hands
        // off a full buffer and has a tail) and below the work-steal split threshold (so
        // exactly one Range request per segment when no tail retry happens).
        assert_eq!(range_requests.load(Ordering::Relaxed), 4);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // P-01: pausing mid-transfer with double-buffered writes keeps every committed byte and a
    // resumed download finishes byte-identical; cancel_remove mid-transfer leaves no .part/.meta
    // behind and no blocking write outlives its worker to race the removal.
    #[tokio::test]
    async fn double_buffered_download_pause_resume_and_cancel_leave_clean_state() {
        let dir =
            std::env::temp_dir().join(format!("leanget_eng_dblbuf_pr_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let total = 4 * 1024 * 1024 + 12_345;
        let payload: Vec<u8> = (0..total).map(|i| ((i * 31 + 7) % 251) as u8).collect();
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(payload.clone())),
            etag: Arc::new(Mutex::new("\"dbl2\"".to_string())),
            accept_ranges: true,
            // 8 KiB per 4 ms per segment (~2 MB/s per segment, 4 segments): long enough to
            // pause after the first hand-offs while the rest is still streaming.
            chunk_delay: Duration::from_millis(4),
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
                url: url.clone(),
                ..Default::default()
            })
            .expect("add");
        wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
        // Wait until at least one 512 KiB hand-off committed, then pause while the remaining
        // chunks are still arriving.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let downloaded = rx
                .borrow()
                .items
                .iter()
                .find(|i| i.id == id)
                .map_or(0, |i| i.downloaded_bytes);
            if downloaded >= 1024 * 1024 || Instant::now() >= deadline {
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
        }
        engine.pause(id);
        let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
        assert!(
            paused.part_path.exists(),
            "paused partial must stay on disk"
        );
        assert!(paused.meta_path.exists(), "paused meta must stay on disk");

        engine.resume(id);
        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), payload);

        // A second download cancelled mid-transfer must leave no .part or .meta behind, and no
        // blocking write may recreate the .part after removal.
        let id2 = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add second");
        wait_for_status(&mut rx, id2, |s| matches!(s, DownloadStatus::Downloading)).await;
        tokio::time::sleep(Duration::from_millis(80)).await;
        let paths2 = {
            let snap = engine.snapshot();
            snap.items
                .iter()
                .find(|i| i.id == id2)
                .map(|i| (i.part_path.clone(), i.meta_path.clone()))
        };
        let Some((part_path2, meta_path2)) = paths2 else {
            panic!("second row vanished before cancel");
        };
        engine.cancel_remove(id2, false);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = engine.snapshot();
            let row_gone = !snap.items.iter().any(|i| i.id == id2);
            let tasks_done = snap.running_tasks == 0;
            let deletes_done = engine.deletion_jobs_in_flight.load(Ordering::SeqCst) == 0;
            if row_gone && tasks_done && deletes_done {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "cancelled row or its cleanup did not finish in time (row_gone={row_gone}, tasks_done={tasks_done}, deletes_done={deletes_done})"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !part_path2.exists(),
            "no .part may remain after cancel_remove (no orphaned write)"
        );
        assert!(
            !meta_path2.exists(),
            "no .meta may remain after cancel_remove"
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // P-14: a single-stream download larger than one 512 KiB buffer hands full buffers to the
    // blocking pool while reading the next bytes; the non-multiple tail and every earlier
    // hand-off must come out byte-identical.
    #[tokio::test]
    async fn double_buffered_single_stream_download_is_byte_identical() {
        let dir = fresh_dir("dblbuf_single");
        let total = 2 * 1024 * 1024 + 7_777;
        let body: Vec<u8> = (0..total).map(|i| ((i * 19 + 5) % 251) as u8).collect();
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"dbl-s1\"".to_string())),
            accept_ranges: false,
            chunk_delay: Duration::ZERO,
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert!(!done.supports_ranges);
        assert_eq!(done.downloaded_bytes, total as u64);
        assert_eq!(fs::read(&done.target_path).expect("read target"), body);
        assert!(!done.part_path.exists());
        assert!(!done.meta_path.exists());
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // P-14: pausing mid-transfer drains the in-flight write and flushes the front buffer, keeps
    // every committed byte visible and on disk, and resuming finishes byte-identical with no
    // .part/.meta left; cancel_remove drains before deleting so no blocking write outlives the
    // worker and no .part/.meta is recreated.
    #[tokio::test]
    async fn double_buffered_single_stream_pause_resume_and_cancel_leave_clean_state() {
        let dir = fresh_dir("dblbuf_single_pr");
        let total = 4 * 1024 * 1024 + 12_345;
        let body: Vec<u8> = (0..total).map(|i| ((i * 29 + 11) % 251) as u8).collect();
        let handler_body = body.clone();
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(handler_body.len(), ""))];
            }
            if req.range().is_some() {
                // RB-22 confirmation probe: a 200 without Accept-Ranges keeps single-stream.
                return vec![Step::Write(head_ok(handler_body.len(), ""))];
            }
            let mut steps = vec![Step::Write(head_ok(handler_body.len(), ""))];
            // 16 KiB per 5 ms: long enough to pause/cancel after the first 512 KiB hand-offs.
            for chunk in handler_body.chunks(16 * 1024) {
                steps.push(Step::Write(chunk.to_vec()));
                steps.push(Step::Sleep(Duration::from_millis(5)));
            }
            steps
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
        // Wait until at least one 512 KiB hand-off committed, then pause while the rest is
        // still streaming.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let downloaded = rx
                .borrow()
                .items
                .iter()
                .find(|i| i.id == id)
                .map_or(0, |i| i.downloaded_bytes);
            if downloaded >= 512 * 1024 || Instant::now() >= deadline {
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
        }
        engine.pause(id);
        let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
        assert!(
            paused.downloaded_bytes > 0,
            "paused single-stream must keep its committed bytes"
        );
        assert_eq!(
            paused.downloaded_bytes,
            fs::metadata(&paused.part_path).expect("part file").len(),
            "reported progress must match the bytes written to .part"
        );
        assert!(
            paused.part_path.exists(),
            "paused partial must stay on disk"
        );
        assert!(
            !paused.meta_path.exists(),
            "single-stream has no resume metadata to leave behind"
        );

        engine.resume(id);
        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(fs::read(&done.target_path).expect("read target"), body);
        assert!(!done.part_path.exists());
        assert!(!done.meta_path.exists());

        // A second download cancelled mid-transfer must leave no .part or .meta behind, and no
        // blocking write may recreate the .part after removal.
        let id2 = engine
            .add_download(AddDownloadRequest {
                url,
                ..Default::default()
            })
            .expect("add second");
        wait_for_status(&mut rx, id2, |s| matches!(s, DownloadStatus::Downloading)).await;
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let downloaded = rx
                .borrow()
                .items
                .iter()
                .find(|i| i.id == id2)
                .map_or(0, |i| i.downloaded_bytes);
            if downloaded >= 512 * 1024 || Instant::now() >= deadline {
                break;
            }
            let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
        }
        let paths2 = {
            let snap = engine.snapshot();
            snap.items
                .iter()
                .find(|i| i.id == id2)
                .map(|i| (i.part_path.clone(), i.meta_path.clone()))
        };
        let Some((part_path2, meta_path2)) = paths2 else {
            panic!("second row vanished before cancel");
        };
        engine.cancel_remove(id2, false);
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snap = engine.snapshot();
            let row_gone = !snap.items.iter().any(|i| i.id == id2);
            let tasks_done = snap.running_tasks == 0;
            let deletes_done = engine.deletion_jobs_in_flight.load(Ordering::SeqCst) == 0;
            if row_gone && tasks_done && deletes_done {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "cancelled row or its cleanup did not finish in time (row_gone={row_gone}, tasks_done={tasks_done}, deletes_done={deletes_done})"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            !part_path2.exists(),
            "no .part may remain after cancel_remove (no orphaned write)"
        );
        assert!(
            !meta_path2.exists(),
            "no .meta may remain after cancel_remove"
        );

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
        assert_eq!(
            fs::read(&done.target_path).expect("read target"),
            new_payload
        );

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

    // RB-22: HEAD omits Accept-Ranges but GET honours Range; the probe confirms with a one-byte
    // Range GET and the download runs multi-segment instead of single-stream.
    #[tokio::test]
    async fn range_get_confirms_ranges_when_head_omits_accept_ranges() {
        let dir = fresh_dir("rb22_no_accept_ranges");
        let body = payload(100_000);
        let handler_body = body.clone();
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(handler_body.len(), ""))];
            }
            match req.range() {
                Some((s, e)) => {
                    let e = e.min(handler_body.len() - 1);
                    vec![
                        Step::Write(partial_head(s, e, handler_body.len(), "")),
                        Step::Write(handler_body[s..=e].to_vec()),
                    ]
                }
                None => vec![
                    Step::Write(head_ok(handler_body.len(), "")),
                    Step::Write(handler_body.clone()),
                ],
            }
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 15).await.expect("final");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert!(
            done.supports_ranges,
            "a confirming Range GET must enable the multi-segment path"
        );
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // RB-20: HEAD advertises ranges but reports a lying Content-Length; the confirming Range
    // GET's 206 Content-Range total is authoritative, so the download completes instead of
    // failing on a HEAD/GET total conflict and looping on every retry.
    #[tokio::test]
    async fn head_total_conflict_uses_the_get_range_total() {
        let dir = fresh_dir("rb20_head_total_conflict");
        let body = payload(180_000);
        let handler_body = body.clone();
        let lying_total = handler_body.len() + 50_000;
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    lying_total,
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            match req.range() {
                Some((s, e)) => {
                    let e = e.min(handler_body.len() - 1);
                    vec![
                        Step::Write(partial_head(s, e, handler_body.len(), "ETag: \"v1\"\r\n")),
                        Step::Write(handler_body[s..=e].to_vec()),
                    ]
                }
                None => vec![
                    Step::Write(head_ok(handler_body.len(), "ETag: \"v1\"\r\n")),
                    Step::Write(handler_body.clone()),
                ],
            }
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 15).await.expect("final");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert_eq!(done.total_bytes, Some(body.len() as u64));
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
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
            assert!(
                Instant::now() < deadline,
                "single-stream download never started"
            );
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
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // RB-19: a 206 to a rangeless GET whose Content-Range total is unknown (`*`) does not
    // prove the body is the whole representation. Accepting it would publish a truncated file
    // as complete, so the transfer must fail and leave no target behind.
    #[tokio::test]
    async fn single_stream_partial_response_with_unknown_total_fails() {
        let dir = fresh_dir("rb19_star");
        let body = payload(100);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                // No Accept-Ranges: the engine probes a plain length and takes the single-stream path.
                return vec![Step::Write(head_ok(body.len(), ""))];
            }
            let mut out = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-99/*\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .into_bytes();
            out.extend_from_slice(&body);
            vec![Step::Write(out)]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(is_failed(&done.status), "{:?}", done.status);
        assert!(
            !done.target_path.exists(),
            "a partial response with an unknown total must not publish a target"
        );
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // RB-19 control: a 206 with a numeric total that covers the body from byte 0 is still a
    // complete single-stream download (this is the non-conforming-server leniency we keep).
    #[tokio::test]
    async fn single_stream_partial_response_with_numeric_total_completes() {
        let dir = fresh_dir("rb19_num");
        let body = payload(100);
        let server_body = body.clone();
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(server_body.len(), ""))];
            }
            let mut out = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-99/100\r\nConnection: close\r\n\r\n",
                server_body.len()
            )
            .into_bytes();
            out.extend_from_slice(&server_body);
            vec![Step::Write(out)]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert_eq!(fs::read(&done.target_path).expect("read"), body);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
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
        // A sibling restart is only a symptom of another segment's error. When the user paused or
        // removed at the same time, the user action must win instead of becoming a hard failure.
        assert!(matches!(
            map_segment_err(SegmentErr::SiblingRestarted, StopReason::Pause),
            TaskAbort::Paused
        ));
        assert!(matches!(
            map_segment_err(SegmentErr::SiblingRestarted, StopReason::CancelRemove),
            TaskAbort::Removed
        ));
        assert!(matches!(
            map_segment_err(SegmentErr::SiblingRestarted, StopReason::Running),
            TaskAbort::Failed(_)
        ));
    }

    // A failing session must not wait for a rate-limited sibling's full throttle sleep before the
    // download can report the failure.
    #[tokio::test]
    async fn sibling_failure_interrupts_a_throttled_peer() {
        let dir = fresh_dir("e_throttle_restart");
        let total = 100_000usize;
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(total, "Accept-Ranges: bytes\r\n"))];
            }
            let (s, e) = req.range().unwrap_or((0, total - 1));
            if s == 0 {
                // Fail just after the peer has read its first chunk and entered the throttle.
                return vec![
                    Step::Sleep(Duration::from_millis(150)),
                    Step::Write(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec(),
                    ),
                ];
            }
            // Healthy range: hand over one chunk immediately, then stall while throttled.
            vec![
                Step::Write(partial_head(s, e, total, "")),
                Step::Write(vec![0x5Au8; 8 * 1024]),
                Step::Hang,
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |cfg| {
            cfg.segments_per_download = 2;
            // ~16 s to acquire one 8 KiB chunk at 500 B/s without the restart wake-up.
            cfg.global_speed_limit_bps = 500;
        });
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);

        let started = Instant::now();
        let failed = wait_within(&mut rx, id, is_final, 3).await;
        assert!(
            failed.is_some_and(|item| is_failed(&item.status)),
            "download did not fail within 3 s (took {:?}); a throttled sibling kept it alive",
            started.elapsed()
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // A failing segment must also wake siblings that are still waiting for response headers.
    #[tokio::test]
    async fn sibling_restart_interrupts_a_header_wait() {
        let dir = fresh_dir("sibling_header_restart");
        let total = 100_000usize;
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(total, "Accept-Ranges: bytes\r\n"))];
            }
            let (s, _e) = req.range().unwrap_or((0, total - 1));
            if s == 0 {
                return vec![Step::Write(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                )];
            }
            // Never send response headers: the old code waited the full 10 s header timeout.
            vec![Step::Hang]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let mut cfg = test_config(&dir);
        cfg.segments_per_download = 2;
        let engine = DownloadEngine::new_with_timeouts(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
            Duration::from_secs(30),
            Duration::from_secs(10),
        )
        .expect("engine");
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);

        let started = Instant::now();
        let failed = wait_within(&mut rx, id, is_final, 3).await;
        assert!(
            failed.is_some_and(|item| is_failed(&item.status)),
            "header-wait sibling kept the failed download alive"
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "header-wait sibling delayed the failure for {:?}",
            started.elapsed()
        );

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // A server may answer a range request with a body that runs past the requested end (some
    // ignore the end offset). The worker must keep the extra bytes out of neighbouring segments.
    #[tokio::test]
    async fn overlong_206_body_is_capped_to_the_requested_range() {
        let dir = fresh_dir("long_206");
        let payload = payload(1024 * 1024);
        let body_for_handler = payload.clone();
        let total = body_for_handler.len();
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(total, "Accept-Ranges: bytes\r\n"))];
            }
            let (s, _e) = req.range().unwrap_or((0, total - 1));
            // Content-Range and body both extend to EOF, not just to the requested end.
            vec![
                Step::Write(partial_head(s, total - 1, total, "")),
                Step::Write(body_for_handler[s..].to_vec()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |cfg| cfg.segments_per_download = 4);
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);

        let done = wait_within(&mut rx, id, is_final, 20)
            .await
            .expect("long-body 206 download must finish");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert_eq!(
            fs::read(&done.target_path).expect("read target"),
            payload,
            "an overlong 206 body must not splice bytes past the segment boundary"
        );
        assert!(!done.part_path.exists());
        assert!(!done.meta_path.exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn claim_or_steal_segment_claims_unclaimed_segments_in_order() {
        let seg0 = Arc::new(ActiveSegment {
            bounds: Mutex::new(SegmentBounds {
                start: 0,
                pos: 100,
                end: 255,
            }),
            downloaded: Arc::new(AtomicU64::new(0)),
            len: Arc::new(AtomicU64::new(256)),
        });
        let seg1 = Arc::new(ActiveSegment {
            bounds: Mutex::new(SegmentBounds {
                start: 256,
                pos: 256,
                end: 511,
            }),
            downloaded: Arc::new(AtomicU64::new(0)),
            len: Arc::new(AtomicU64::new(256)),
        });
        let table = Mutex::new(WorkTable {
            segments: vec![Arc::clone(&seg0), Arc::clone(&seg1)],
            next_unclaimed: 0,
        });

        let first = claim_or_steal_segment(&table, None).expect("first claim");
        assert!(Arc::ptr_eq(&first.0, &seg0));
        assert_eq!((first.1, first.2), (100, 255));

        let second = claim_or_steal_segment(&table, None).expect("second claim");
        assert!(Arc::ptr_eq(&second.0, &seg1));
        assert_eq!((second.1, second.2), (256, 511));

        // Both remainders are below the split floor, so nothing is stolen.
        assert!(claim_or_steal_segment(&table, None).is_none());
        assert_eq!(table.lock().expect("table").next_unclaimed, 2);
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
        // The returned Arc is the very segment stored in the table (moved in,
        // cloned once for the caller) and the counters entry points at the
        // same downloaded/len atomics as that stored segment.
        {
            let table_guard = table.lock().expect("table");
            let stored = table_guard.segments.last().expect("stolen segment stored");
            assert!(Arc::ptr_eq(&stolen.0, stored));
            let counters_guard = counters.lock().expect("counters");
            assert!(Arc::ptr_eq(&counters_guard[1].0, &stored.downloaded));
            assert!(Arc::ptr_eq(&counters_guard[1].1, &stored.len));
        }
    }
}

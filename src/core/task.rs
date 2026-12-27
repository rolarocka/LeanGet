//! One download task: probe, target claiming, transfer orchestration and post-processing.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use reqwest::StatusCode;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_TYPE};
use tokio::sync::watch;
use url::Url;

use crate::core::archive::{
    ZoneMark, apply_motw_with_retry, extract_archive_safely_cancellable_from_file,
    is_reparse_or_symlink, is_supported_archive, open_downloaded_archive_handle,
};
use crate::core::engine::*;
use crate::core::filename::{
    deduplicate_path_avoiding, meta_path_for, part_path_for, resolve_filename,
    sanitize_windows_filename,
};
use crate::core::hash::compute_sha256_hex_from_reader;
use crate::core::http::*;
use crate::core::log_redact::redact_log_text;
use crate::core::model::{DownloadId, DownloadItem, DownloadStatus, PartMeta, PostPhase};
use crate::core::part_file::*;
use crate::core::ranged::*;
use crate::io::{atomic_fs, win32_shell};

/// RAII guard for [`DownloadEngine::run_download_task`] (LG-007): if the task body panics
/// (unwind), the guard's `Drop` frees the active slot and marks the row Failed instead of
/// leaking both forever. The normal path removes the slot itself and disarms the guard.
/// Note: release builds use `panic = "abort"`, where no `Drop` runs — the guard covers the
/// unwind path (debug/test and any future unwind profile); under abort the process ends
/// anyway, so no slot can leak into a continuing process.
struct TaskPanicGuard {
    engine: Arc<DownloadEngine>,
    id: DownloadId,
    armed: bool,
}

impl TaskPanicGuard {
    fn new(engine: Arc<DownloadEngine>, id: DownloadId) -> Self {
        Self {
            engine,
            id,
            armed: true,
        }
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TaskPanicGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // WHY: release builds have no console; `diag` is the only durable channel (P3-5).
        crate::io::diag::note(&format!(
            "download task for {:?} panicked; freeing its slot and marking it Failed",
            self.id
        ));
        {
            let mut guard = match self.engine.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => {
                    self.engine.state.clear_poison();
                    poisoned.into_inner()
                }
            };
            guard.active.remove(&self.id);
            guard.post_resumes.remove(&self.id);
            if let Some(entry) = guard.item_mut(self.id) {
                entry.status = DownloadStatus::Failed {
                    error: "internal error".to_string(),
                };
                entry.speed_bps = 0;
                entry.eta_secs = None;
            }
            guard.bump_content_revision();
        }
        self.engine.request_persist_state();
        self.engine.publish_snapshot();
        self.engine.schedule_queue();
    }
}

/// Current `.part` length, stat'ed off the Tokio worker (LG-007) so the
/// resume gate never trusts a snapshot taken before the probe round-trip.
async fn fresh_part_len_of(part_path: PathBuf) -> Option<u64> {
    tokio::task::spawn_blocking(move || fs::metadata(&part_path).ok().map(|md| md.len()))
        .await
        .unwrap_or(None)
}

/// LG-R16-001: a persisted meta may only resume when the `.part` length
/// re-stat'ed immediately before the resume decision still equals the meta's
/// claimed total. A shrunk/deleted `.part` (fresh length `None` or mismatched)
/// fails closed into the fresh-start path, which discards meta and `.part`.
fn resume_meta_matches_part_len(meta: &PartMeta, fresh_len: Option<u64>) -> bool {
    fresh_len.is_some_and(|len| meta.total_bytes == Some(len))
}

/// How often the cancel watcher re-reads the gate atomics. The shutdown /
/// power / final-flush gates are plain `Arc<AtomicBool>`s polled everywhere in
/// the engine — there is no watch/notify wakeup to select on — so the watcher
/// polls them on this tick alongside (not instead of) the stop-reason watch.
const CANCEL_WATCHER_GATE_POLL: Duration = Duration::from_millis(200);

/// Sets `flag` as soon as the task's post-processing is explicitly cancelled
/// (`CancelPostProcessing`/`CancelRemove`) or a shutdown/final-flush/power
/// gate fires: the blocking hash/extract workers poll it between chunks.
/// `Pause` deliberately does not set the flag (LG-001): quitting or pausing
/// everything must let a running hash/extract finish instead of silently
/// skipping it — the gate poll must therefore never treat `Pause` as a cancel.
/// A stop or gate already signalled before the watcher starts is caught by the
/// initial check. LG-R16-003: without the gate poll, quitting mid-extract
/// still published the extraction (or orphaned its staging) after the final
/// flush because the watcher only ever observed the watch channel.
fn spawn_cancel_watcher(
    cancel_rx: &watch::Receiver<StopReason>,
    flag: Arc<AtomicBool>,
    gates: Vec<Arc<AtomicBool>>,
) -> tokio::task::JoinHandle<()> {
    let mut rx = cancel_rx.clone();
    tokio::spawn(async move {
        let explicit_cancel = |rx: &watch::Receiver<StopReason>| {
            matches!(
                *rx.borrow(),
                StopReason::CancelPostProcessing | StopReason::CancelRemove
            )
        };
        let gate_fired =
            |gates: &[Arc<AtomicBool>]| gates.iter().any(|gate| gate.load(Ordering::SeqCst));
        // Loop until an explicit cancel or a fired gate: a plain Pause
        // (quit / pause-all) is seen first and must not end the watch, or a
        // later explicit cancel of the still-running hash/extract would never
        // set the flag.
        loop {
            if explicit_cancel(&rx) || gate_fired(&gates) {
                flag.store(true, Ordering::SeqCst);
                return;
            }
            tokio::select! {
                changed = rx.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
                _ = tokio::time::sleep(CANCEL_WATCHER_GATE_POLL) => {}
            }
        }
    })
}

/// Reader wrapper for the post-processing hash (R10 P2-1): `compute_sha256_hex_from_reader`
/// takes no cancel flag, so the polling lives here — each read checks the flag first and
/// fails with `Interrupted` ("hashing cancelled", the same error the path-based
/// cancellable hash produced) to keep LG-011 responsiveness on multi-gigabyte archives.
struct HashCancelGuard<'a> {
    inner: &'a mut File,
    cancelled: &'a AtomicBool,
}

impl std::io::Read for HashCancelGuard<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "hashing cancelled",
            ));
        }
        std::io::Read::read(&mut *self.inner, buf)
    }
}

impl DownloadEngine {
    pub(in crate::core) async fn run_download_task(
        self: Arc<Self>,
        mut item: DownloadItem,
        max_segments: u8,
        cancel_rx: watch::Receiver<StopReason>,
        live_bytes: Arc<AtomicU64>,
    ) {
        let mut panic_guard = TaskPanicGuard::new(Arc::clone(&self), item.id);
        // Counted from task entry (not from the removed-branch): every
        // file deletion this task may perform — resume-mismatch discards,
        // fresh-start replacements, the removed-branch cleanup — happens
        // inside this window, so quit's bounded deletion wait can never
        // observe zero between execute_download returning and the cleanup
        // incrementing.
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        struct TaskDeletionGuard(Arc<AtomicUsize>);
        impl Drop for TaskDeletionGuard {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        let _deletion_guard = TaskDeletionGuard(Arc::clone(&self.deletion_jobs_in_flight));
        #[cfg(test)]
        if self.force_task_panic.swap(false, Ordering::SeqCst) {
            panic!("forced download-task panic (test hook)");
        }
        let outcome = self
            .execute_download(&mut item, max_segments, &cancel_rx, &live_bytes)
            .await;

        let (is_removed, finished_ok, delete_target) = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => {
                    // Clear the poison flag only when the lock was actually poisoned, so
                    // later `publish_snapshot()`/`schedule_queue()` state locks proceed
                    // instead of returning early.
                    self.state.clear_poison();
                    poisoned.into_inner()
                }
            };
            // RB-14: read the stop reason under the same lock `cancel_remove` uses to set it.
            // Reading before the lock let a removal land in between: the task saw `Running`,
            // the remover saw an active control and skipped its own deletion, and neither side
            // removed `.part`/`.meta`/the claim marker.
            let stop_reason = *cancel_rx.borrow();
            let is_removed = matches!(outcome, Err(TaskAbort::Removed))
                || stop_reason == StopReason::CancelRemove;
            // LG-005: a Finalizing row whose post-processing was interrupted
            // by a shutdown/power gate still has its finished target on
            // disk, so an explicit remove-with-file must delete it too.
            let finished_ok = outcome.is_ok() || matches!(item.status, DownloadStatus::Finalizing);
            let removed_ctrl = guard.active.remove(&item.id);
            guard.post_resumes.remove(&item.id);
            let resume_after_stop = removed_ctrl.as_ref().is_some_and(|c| c.resume_after_stop);
            let delete_target = removed_ctrl
                .as_ref()
                .is_some_and(|c| c.delete_target_on_remove);

            if is_removed {
                let items = Arc::make_mut(&mut guard.items);
                items.retain(|i| i.id != item.id);
                guard.ids_revision = guard.ids_revision.wrapping_add(1);
                guard.bump_content_revision();
            } else if let Some(entry) = guard.item_mut(item.id) {
                // The 20 Hz ticker owns the live counters on the shared row; the
                // task's clone never sees those writes. Preserve them across the
                // whole-row replace instead of regressing progress on pause/fail
                // (the outcome match below still overrides status/speed/eta).
                let live_downloaded = entry.downloaded_bytes;
                let live_segments = entry.segment_progress.clone();
                let live_speed = entry.speed_bps;
                let live_eta = entry.eta_secs;
                *entry = item.clone();
                entry.downloaded_bytes = live_downloaded.max(item.downloaded_bytes);
                entry.segment_progress = live_segments;
                entry.speed_bps = live_speed;
                entry.eta_secs = live_eta;
                match outcome {
                    Ok(()) => {
                        entry.status = DownloadStatus::Completed;
                        entry.post_phase = None;
                        entry.speed_bps = 0;
                        entry.eta_secs = Some(0);
                        guard.stats.total_completed_count =
                            guard.stats.total_completed_count.saturating_add(1);
                        guard.stats.total_bytes_downloaded = guard
                            .stats
                            .total_bytes_downloaded
                            .saturating_add(item.downloaded_bytes);
                    }
                    Err(TaskAbort::Paused)
                        if matches!(entry.status, DownloadStatus::Finalizing) =>
                    {
                        // Gate-interrupted post-processing: stay Finalizing
                        // (persisted state + load synthesis resume the rest).
                        entry.speed_bps = 0;
                        entry.eta_secs = None;
                        entry.post_phase = None;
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
                guard.bump_content_revision();
            }
            (is_removed, finished_ok, delete_target)
        };

        // The slot is removed and the final status published above; a later failure here
        // (file removal, persist) must not retroactively fail the row.
        panic_guard.disarm();

        if is_removed {
            // Covered by the entry counter (see run_download_task start).
            remove_file_async(item.part_path.clone()).await;
            remove_file_async(item.meta_path.clone()).await;
            // The download finished in the instant before the removal was observed: honour the
            // caller's request to delete the finished file too.
            if finished_ok && delete_target {
                remove_file_async(item.target_path.clone()).await;
            }
        }

        self.persist_state_off_runtime().await;
        self.publish_snapshot();
        self.schedule_queue();
    }

    pub(in crate::core) async fn execute_download(
        &self,
        item: &mut DownloadItem,
        mut max_segments: u8,
        cancel_rx: &watch::Receiver<StopReason>,
        live_bytes: &Arc<AtomicU64>,
    ) -> Result<(), TaskAbort> {
        // Picked up again after a restart: the file is already in place, so nothing is
        // transferred and a pause or removal cannot turn it back into a download.
        if matches!(item.status, DownloadStatus::Finalizing) {
            let finished = self.post_process(item, cancel_rx).await;
            return if finished {
                Ok(())
            } else {
                // Gate-interrupted: keep the row Finalizing (see the
                // outcome arm) so the remaining steps resume next start.
                Err(TaskAbort::Paused)
            };
        }
        // Spawn-after-lock window: activation happened under the state lock
        // but this task starts polling here — a shutdown/power gate claimed
        // in between must stop the transfer before it begins.
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return Err(TaskAbort::Paused);
        }
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running | StopReason::CancelPostProcessing => {}
        }

        // One blocking probe serves both questions (exists + length): no
        // synchronous metadata call on the Tokio worker (LG-007).
        let part_len: Option<u64> = fresh_part_len_of(item.part_path.clone()).await;
        let existing_meta = load_part_meta_async(item.meta_path.clone())
            .await
            .filter(|m| m.url == item.url && part_len.is_some());

        if item.had_cookies && item.cookies.is_none() {
            return Err(TaskAbort::Failed(
                "Login cookies expired - add the download again from the browser".to_string(),
            ));
        }

        let probe = self.probe_url(item, cancel_rx).await?;
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running | StopReason::CancelPostProcessing => {}
        }

        // LG-R18-004: the transfer is served by the probe's `final_url`
        // (redirect target), not necessarily by the queued URL activation
        // matched rules against. Re-match site rules on `final_url` now —
        // before the fresh/resume segment decision below consumes
        // `max_segments` — so the final host's rule caps segments (final
        // rule wins over the original-URL rule; see
        // `segment_cap_after_probe`). The intake-chosen subfolder stays:
        // a differing final-rule subfolder is warn-only via `diag::note`
        // (host only, never the possibly signed URL).
        if let (Ok(original_parsed), Ok(final_parsed)) =
            (Url::parse(&item.url), Url::parse(&probe.final_url))
            && let Ok(guard) = self.state.lock()
        {
            let final_throttle_cap = normalized_host(&final_parsed).and_then(|host| {
                self.host_caps.lock().ok().and_then(|caps| {
                    caps.get(&host)
                        .filter(|(_, expiry)| *expiry > std::time::Instant::now())
                        .map(|(cap, _)| *cap)
                })
            });
            let decision = segment_cap_after_probe(
                guard.segments_per_download,
                &guard.site_rules,
                &original_parsed,
                &final_parsed,
                final_throttle_cap,
            );
            max_segments = decision.cap;
            if decision.final_subfolder_differs {
                crate::io::diag::note(&format!(
                    "site rule for redirect target host {:?} sets a different subfolder than the rule matched at queue time; keeping the subfolder chosen at queue time for download {:?}",
                    final_parsed.host_str().unwrap_or_default(),
                    item.id
                ));
            }
        }

        // LG-R16-001: `part_len` predates the probe round-trip, during which
        // the `.part` may have shrunk or vanished. Re-stat immediately before
        // the resume decision (and the `set_len` reserve below, which is only
        // reached on the resume arm) and re-filter the meta against the fresh
        // length: a mismatch discards the meta into the fresh-start arm
        // exactly like a stale meta already does. The stale snapshot must
        // never justify resuming into zero-filled gaps.
        let fresh_len = fresh_part_len_of(item.part_path.clone()).await;
        let existing_meta = existing_meta.filter(|m| resume_meta_matches_part_len(m, fresh_len));

        // Update filename from Content-Disposition only if starting fresh (no existing .part).
        if existing_meta.is_none()
            && let Some(cd) = probe.content_disposition.as_deref()
        {
            let previous_part_path = item.part_path.clone();
            let previous_meta_path = item.meta_path.clone();
            let resolved = resolve_filename(Some(cd), Url::parse(&item.url).ok().as_ref(), None);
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
                            let mut renamed = false;
                            if let Some(entry) = guard.item_mut(item.id) {
                                entry.filename = new_name;
                                entry.part_path = part_path_for(&candidate);
                                entry.meta_path = meta_path_for(&candidate);
                                entry.target_path = candidate.clone();
                                renamed = true;
                            }
                            if renamed {
                                guard.bump_content_revision();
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
                        remove_file_async(previous_part_path.clone()).await;
                    }
                    if item.meta_path != previous_meta_path {
                        remove_file_async(previous_meta_path.clone()).await;
                    }
                }
            }
        }

        let mut meta = match existing_meta {
            Some(m)
                if can_resume_meta(&m, &probe)
                    && m.segments_form_partition()
                    && resume_meta_matches_part_len(&m, fresh_len)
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
                remove_file_async(item.part_path.clone()).await;
                remove_file_async(item.meta_path.clone()).await;
                let segments =
                    build_segments(probe.total_bytes, probe.supports_ranges, max_segments);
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
            create_dir_all_async(parent.to_path_buf())
                .await
                .map_err(|e| TaskAbort::Failed(e.to_string()))?;
        }

        if meta.supports_ranges && !meta.segments.is_empty() {
            let total_bytes = meta.total_bytes.unwrap_or(0);
            // Reserving a multi-gigabyte file can take a while: keep it off the runtime.
            let part_path = item.part_path.clone();
            let file = tokio::task::spawn_blocking(move || {
                // A planted symlink at the predictable .part name must not
                // redirect the reserve/truncate/set_len into another file.
                if is_reparse_or_symlink(&part_path) {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::AlreadyExists,
                        "part path is a symbolic link; refusing to follow it",
                    ));
                }
                let file = atomic_fs::open_no_reparse(&part_path, true, false)?;
                // P-03: sparse before set_len so a worker writing near the end of a multi-GB
                // file does not make NTFS synchronously zero-fill the whole valid-data gap.
                let _ = atomic_fs::try_enable_sparse(&file);
                file.set_len(total_bytes)?;
                Ok::<_, std::io::Error>(file)
            })
            .await
            .map_err(|e| TaskAbort::Failed(e.to_string()))?
            .map_err(|e| TaskAbort::Failed(e.to_string()))?;
            let shared_file = Arc::new(file);

            if !save_part_meta_async(item.meta_path.clone(), &meta).await {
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
                    // LG-001: a stop that raced the 200 OK wins before any
                    // .part/.meta unlink; on Pause the resumable partial
                    // data (and its meta snapshot) is kept.
                    let stop_reason = *cancel_rx.borrow();
                    match stop_reason {
                        StopReason::Pause => {
                            let _ = save_part_meta_async(item.meta_path.clone(), &meta).await;
                            item.downloaded_bytes =
                                meta.segments.iter().map(|s| s.downloaded).sum();
                            self.sync_item_metadata(item);
                            return Err(TaskAbort::Paused);
                        }
                        StopReason::CancelRemove => return Err(TaskAbort::Removed),
                        StopReason::Running | StopReason::CancelPostProcessing => {}
                    }
                    // Mirror the single-stream gate: an explicit attachment
                    // disposition wins over a text/html content type (LG-007).
                    let has_attachment = header_str(resp.headers(), CONTENT_DISPOSITION)
                        .as_deref()
                        .is_some_and(is_attachment_disposition);
                    if !has_attachment
                        && is_html_interstitial(
                            header_str(resp.headers(), CONTENT_TYPE).as_deref(),
                            &item.filename,
                        )
                    {
                        return Err(TaskAbort::Failed(
                            "Server returned an HTML page instead of the file - partial data kept"
                                .to_string(),
                        ));
                    }
                    // Server returned 200 OK instead of 206 Partial Content (If-Range mismatch).
                    remove_file_async(item.meta_path.clone()).await;
                    remove_file_async(item.part_path.clone()).await;
                    item.downloaded_bytes = 0;
                    // The file changed on the server: the old total no longer applies.
                    item.total_bytes = None;
                    // LG-028: clear the ranged flag unconditionally; a chunked
                    // 200 OK has no content-length to clear it in the
                    // single-stream path below.
                    item.supports_ranges = false;
                    self.sync_item_metadata(item);
                    // LG-028: the restart is a plain single stream even when
                    // the 200 OK response is chunked (no content-length to
                    // clear the ranged flag in the single-stream path).
                    item.supports_ranges = false;
                    self.sync_item_metadata(item);
                    live_bytes.store(0, Ordering::Relaxed);
                    self.run_single_stream_from_response(item, *resp, cancel_rx, live_bytes)
                        .await?;
                }
                Err(RangedOutcome::RestartSingleStream { final_url }) => {
                    // RB-20: the 206 total disagreed with the HEAD probe on a fresh start with
                    // no saved progress. Retry once as a rangeless GET; the segment offsets built
                    // from the stale total (and any bytes already written) are discarded.
                    // Copy the stop reason out of the watch guard: holding the `Ref`
                    // temporary across the file-removal awaits makes the task future non-Send.
                    let stop_reason = *cancel_rx.borrow();
                    match stop_reason {
                        StopReason::Pause => {
                            remove_file_async(item.part_path.clone()).await;
                            remove_file_async(item.meta_path.clone()).await;
                            item.downloaded_bytes = 0;
                            live_bytes.store(0, Ordering::Relaxed);
                            self.sync_item_metadata(item);
                            return Err(TaskAbort::Paused);
                        }
                        StopReason::CancelRemove => return Err(TaskAbort::Removed),
                        StopReason::Running | StopReason::CancelPostProcessing => {}
                    }
                    remove_file_async(item.part_path.clone()).await;
                    // The HEAD total was wrong; let the GET response supply the total instead.
                    item.total_bytes = None;
                    item.supports_ranges = false;
                    self.sync_item_metadata(item);
                    // LG-R19 rider: `final_url` is now `Option<Arc<str>>` from the
                    // redirect cell; materialize a `String` only at this fallback
                    // boundary (the common path stays refcount-cheap).
                    let fallback_url = final_url
                        .map(|url| url.to_string())
                        .unwrap_or_else(|| probe.final_url.clone());
                    self.run_single_stream_fallback(item, &fallback_url, cancel_rx, live_bytes)
                        .await?;
                }
                Err(RangedOutcome::Abort {
                    abort: TaskAbort::Removed,
                    ..
                }) => {
                    remove_file_async(item.part_path.clone()).await;
                    remove_file_async(item.meta_path.clone()).await;
                    return Err(TaskAbort::Removed);
                }
                Err(RangedOutcome::Abort { abort, part_synced }) => {
                    if part_synced {
                        let _ = save_part_meta_async(item.meta_path.clone(), &meta).await;
                        item.downloaded_bytes = meta.segments.iter().map(|s| s.downloaded).sum();
                    }
                    return Err(abort);
                }
            }
        } else {
            // Single-stream fallback (ranges unsupported or unknown total length).
            self.run_single_stream_fallback(item, &probe.final_url, cancel_rx, live_bytes)
                .await?;
        }

        if *cancel_rx.borrow() == StopReason::CancelRemove {
            remove_file_async(item.part_path.clone()).await;
            remove_file_async(item.meta_path.clone()).await;
            return Err(TaskAbort::Removed);
        }

        // Atomic finalization on the blocking pool: claim a free target name, mark the `.part`
        // and rename it over our own placeholder. A file that appeared at the target meanwhile
        // is never replaced, and the finished file never exists without its Mark-of-the-Web.
        let write_motw = self
            .state
            .lock()
            .map(|g| g.write_zone_identifier)
            .unwrap_or(true);
        let state = Arc::clone(&self.state);
        let owned = item.clone();
        let shutdown_flag = Arc::clone(&self.shutting_down);
        let power_flag = Arc::clone(&self.power_firing);
        let flush_flag = Arc::clone(&self.final_flush_done);
        // LG-R16-004: the blocking finalize must also observe user
        // Pause/CancelRemove, not only the quit/power/flush gates — a pause
        // claimed while the claim/MOTW/rename checkpoints run previously
        // still published the file.
        let finalize_cancel_rx = cancel_rx.clone();
        // LG-R19-002: synchronous persist callback for the blocking finalize,
        // so a deduped claim target reaches state.toml BEFORE the rename
        // publishes it (a crash in that window previously lost the mapping).
        let persist_claimed = self.state_persister.persist_callback();
        let (finalized, outcome) = tokio::task::spawn_blocking(move || {
            finalize_on_disk(
                &state,
                owned,
                write_motw,
                &shutdown_flag,
                &power_flag,
                &flush_flag,
                &finalize_cancel_rx,
                &*persist_claimed,
            )
        })
        .await
        .map_err(|err| TaskAbort::Failed(err.to_string()))?;
        *item = finalized;
        outcome?;

        item.downloaded_bytes = live_bytes.load(Ordering::Relaxed);
        if item.total_bytes.is_none() {
            item.total_bytes = Some(item.downloaded_bytes);
        }

        // The target is already atomically in place. Persist that before SHA-256/extraction so a
        // quit or crash during post-processing cannot make the next session re-download it; the
        // next session finishes the post-processing instead. The row stays active until
        // `run_download_task` marks it `Completed` and counts it.
        item.status = DownloadStatus::Finalizing;
        self.sync_item_metadata(item);
        self.persist_state_off_runtime().await;

        let finished = self.post_process(item, cancel_rx).await;
        if finished {
            Ok(())
        } else {
            Err(TaskAbort::Paused)
        }
    }

    /// Rangeless GET fallback for downloads that cannot continue as ranged segments (ranges
    /// unsupported or unknown total, or a fresh-start total conflict). The probe may have seen
    /// no `Content-Type` at all; the body that would actually be saved gets the same checks.
    async fn run_single_stream_fallback(
        &self,
        item: &mut DownloadItem,
        final_url: &str,
        cancel_rx: &watch::Receiver<StopReason>,
        live_bytes: &Arc<AtomicU64>,
    ) -> Result<(), TaskAbort> {
        remove_file_async(item.meta_path.clone()).await;
        item.downloaded_bytes = 0;
        live_bytes.store(0, Ordering::Relaxed);
        // LG-R12-003: mirror the ranged path for rate limits — record the per-host cap and
        // wait `rate_limit_delay(Retry-After, ..)` (cancellable) before retrying, bounded by
        // the same retry budget, instead of failing on the first 429/503.
        let mut consecutive_failures = 0u32;
        let resp = loop {
            let request = self
                .build_get_request_url(final_url, item)
                .header(ACCEPT_ENCODING, "identity");
            let resp = self
                .send_with_cancel_redirectless(request, cancel_rx)
                .await?;
            let status = resp.status();
            if status.is_success() {
                break resp;
            }
            let rate_limited = matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
            );
            if rate_limited {
                self.record_host_throttle(final_url, 1);
            }
            if !rate_limited || consecutive_failures >= MAX_SEGMENT_RETRIES {
                return Err(TaskAbort::Failed(describe_status(status, resp.headers())));
            }
            let delay = rate_limit_delay(parse_retry_after(resp.headers()), consecutive_failures);
            consecutive_failures += 1;
            let mut cancel = cancel_rx.clone();
            // LG-R14-P3: mirror the ranged precedent (ranged.rs retry wait), where `Running`
            // on the cancel watch is a no-op rather than a failure. Re-enter the sleep-select
            // with the remaining budget; `CancelPostProcessing` keeps failing closed.
            let deadline = tokio::time::Instant::now() + delay;
            loop {
                let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
                if remaining.is_zero() {
                    break;
                }
                tokio::select! {
                    biased;
                    changed = cancel.changed() => {
                        if changed.is_err() {
                            // Sender gone: no stop can arrive any more; sleep out the rest.
                            tokio::time::sleep(remaining).await;
                            break;
                        }
                        match *cancel.borrow() {
                            StopReason::Pause => return Err(TaskAbort::Paused),
                            StopReason::CancelRemove => return Err(TaskAbort::Removed),
                            StopReason::Running => continue,
                            StopReason::CancelPostProcessing => {
                                return Err(TaskAbort::Failed(
                                    "download stop state changed unexpectedly".to_string(),
                                ));
                            }
                        }
                    },
                    _ = tokio::time::sleep(remaining) => break,
                }
            }
        };
        let has_attachment = header_str(resp.headers(), CONTENT_DISPOSITION)
            .as_deref()
            .is_some_and(is_attachment_disposition);
        if !has_attachment
            && is_html_interstitial(
                header_str(resp.headers(), CONTENT_TYPE).as_deref(),
                &item.filename,
            )
        {
            return Err(TaskAbort::Failed(WEB_PAGE_INSTEAD_OF_FILE.to_string()));
        }
        if item.total_bytes.is_none()
            && let Some(len) = resp.content_length()
        {
            item.total_bytes = Some(len);
            self.sync_item_metadata(item);
        }
        item.supports_ranges = false;
        self.run_single_stream_from_response(item, resp, cancel_rx, live_bytes)
            .await
    }

    /// The gate atomics the cancel watchers poll (LG-R16-003): final flush,
    /// shutdown and a firing power action all abort a running hash/extract
    /// cooperatively so the row stays Finalizing instead of publishing
    /// post-processing work after the quit/flush boundary.
    fn cancelling_gates(&self) -> Vec<Arc<AtomicBool>> {
        vec![
            Arc::clone(&self.final_flush_done),
            Arc::clone(&self.shutting_down),
            Arc::clone(&self.power_firing),
        ]
    }

    /// SHA-256 verification and auto-extraction of a finished file. Failures are reported on the
    /// row (hash) or logged (extraction); neither turns the download into a failed one.
    /// Only an explicit post-processing cancel (`CancelPostProcessing`, LG-001) or a removal
    /// skips whatever step has not started and aborts the running step cooperatively; the
    /// finished file stays and counts as completed. `Pause` is ignored here so that quitting
    /// or `Pause All` cannot silently discard the remaining steps.
    /// Returns `false` when a gate (flush/shutdown/power) interrupted the
    /// remaining steps — the caller must keep the row Finalizing so the
    /// work resumes next start instead of being marked Completed.
    async fn post_process(
        &self,
        item: &mut DownloadItem,
        cancel_rx: &watch::Receiver<StopReason>,
    ) -> bool {
        #[cfg(test)]
        {
            let gate = self
                .post_processing_gate
                .lock()
                .ok()
                .and_then(|gate| gate.clone());
            if let Some(gate) = gate {
                gate.reached.notify_one();
                gate.release.notified().await;
            }
        }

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

        // Explicit user cancel finishes the row as Completed (steps
        // skipped by request). A *gate* interruption (final flush,
        // shutdown, firing power action) must instead report
        // "not finished" so the row stays Finalizing: only Finalizing
        // rows get their pending post-processing synthesized at load,
        // so marking Completed here would silently lose the remaining
        // hash/extract steps forever.
        let explicit_cancel = || {
            matches!(
                *cancel_rx.borrow(),
                StopReason::CancelPostProcessing | StopReason::CancelRemove
            )
        };
        let gate_cancelled = || {
            self.final_flush_done.load(Ordering::SeqCst)
                || self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
        };
        let is_cancelled = || explicit_cancel() || gate_cancelled();
        if is_cancelled() {
            return !gate_cancelled();
        }

        // R10 P2-1: the archive is opened once (no-reparse, deny-write/delete sharing)
        // and that same handle is hashed here and handed to extraction below, so a swap
        // of `target_path` between the verdict and extraction cannot substitute bytes.
        // Extraction rewinds the handle itself; every other outcome drops it unused.
        let mut archive_handle: Option<File> = None;

        // LG-R13 rehash (cross-run resume only): a persisted `Some(true)` verdict
        // from an earlier run says nothing about the bytes now at `target_path` —
        // a same-size swap between runs would otherwise reuse the stale verdict,
        // pass `allow_auto_extract`, and extract unverified content. A handle can
        // never persist across runs, so `archive_handle.is_none()` here means no
        // verdict was computed through a handle in this run; clear only `Some(true)`
        // (with an expected hash) so the guard below re-hashes the current bytes.
        // `Some(false)`/`sha256_error` rows are left untouched and keep failing
        // closed without a rehash. In-run, the hash step sets `archive_handle`
        // when it records its fresh verdict and extraction reuses that handle, so
        // a fresh verdict is never cleared here (this point precedes the guard).
        if item.expected_sha256.is_some()
            && item.sha256_verified == Some(true)
            && archive_handle.is_none()
        {
            item.sha256_verified = None;
        }

        if let Some(expected) = item.expected_sha256.clone()
            && item.sha256_verified.is_none()
            && item.sha256_error.is_none()
        {
            item.post_phase = Some(PostPhase::Hashing);
            if item.post_started_unix.is_none() {
                item.post_started_unix = Some(unix_now());
            }
            self.sync_item_metadata(item);
            let verify_path = item.target_path.clone();
            let flag = Arc::new(AtomicBool::new(false));
            let watcher =
                spawn_cancel_watcher(cancel_rx, Arc::clone(&flag), self.cancelling_gates());
            let hash_flag = Arc::clone(&flag);
            let hashed = tokio::task::spawn_blocking(move || {
                // Open once through the verified handle and hash through it; the handle
                // comes back so extraction below reads the identical file object. The
                // reader's byte count is sanity-checked against the handle's metadata
                // length: a size change while hashing (concurrent truncation/growth)
                // fails the verdict instead of hashing a moving target.
                match open_downloaded_archive_handle(&verify_path) {
                    Ok(mut file) => {
                        let result = {
                            let expected_len = file.metadata().map(|meta| meta.len());
                            let mut guarded = HashCancelGuard {
                                inner: &mut file,
                                cancelled: &hash_flag,
                            };
                            compute_sha256_hex_from_reader(&mut guarded).and_then(
                                |(hex, bytes)| match expected_len {
                                    Ok(len) if len == bytes => Ok(hex),
                                    Ok(len) => Err(std::io::Error::new(
                                        std::io::ErrorKind::InvalidData,
                                        format!(
                                            "archive changed size while hashing: expected {len} bytes, read {bytes}"
                                        ),
                                    )),
                                    Err(err) => Err(err),
                                },
                            )
                        };
                        (Some(file), result)
                    }
                    Err(err) => (None, Err(err)),
                }
            })
            .await;
            watcher.abort();
            if is_cancelled() || flag.load(Ordering::SeqCst) {
                return !gate_cancelled();
            }
            let outcome = match hashed {
                Ok((handle, Ok(actual))) => {
                    archive_handle = handle;
                    Ok(actual)
                }
                Ok((_, Err(err))) => Err(err.to_string()),
                Err(err) => Err(format!("hash task failed: {err}")),
            };
            if let Some(message) = apply_expected_hash(item, &expected, outcome) {
                // WHY: release builds have no console; a user-requested verification must not
                // fail silently (P3-6).
                crate::io::diag::note(&message);
            }
            // RB-15: persist the finished hash step before moving on, so a crash before the
            // final `Completed` persist does not redo it on the next start.
            self.sync_item_metadata(item);
            self.persist_state_off_runtime().await;
        }

        if should_extract && !item.post_extract_done && is_supported_archive(&item.target_path) {
            if is_cancelled() {
                return !gate_cancelled();
            }
            if !allow_auto_extract(
                item.expected_sha256.as_deref(),
                item.sha256_verified,
                item.sha256_error.as_deref(),
            ) {
                // WHY: an archive whose requested SHA-256 verdict failed (mismatch, or the
                // hash step could not run) must stay on disk unextracted — and unrecycled —
                // for inspection. Settling like the give-up path (`post_extract_done`)
                // keeps the resume machinery from retrying the extraction forever.
                item.extract_error = Some("skipped: SHA-256 verification failed".to_string());
                item.post_extract_done = true;
                self.sync_item_metadata(item);
                self.persist_state_off_runtime().await;
                return true;
            }
            item.extract_error = None;
            item.post_phase = Some(PostPhase::Extracting);
            if item.post_started_unix.is_none() {
                item.post_started_unix = Some(unix_now());
            }
            self.sync_item_metadata(item);
            let archive_path = item.target_path.clone();
            // Extracted files inherit the archive's Mark-of-the-Web (as Explorer does).
            let zone = write_motw.then(|| ZoneMark {
                referrer: item.referrer.clone(),
                host_url: Some(item.url.clone()),
            });
            let flag = Arc::new(AtomicBool::new(false));
            let watcher =
                spawn_cancel_watcher(cancel_rx, Arc::clone(&flag), self.cancelling_gates());
            let extract_flag = Arc::clone(&flag);
            let extract_path = archive_path.clone();
            // Reuse the handle the hash verdict was computed through; only a resumed
            // item whose hash step finished in an earlier run opens (once) here.
            let handle_for_extract = archive_handle.take();
            let outcome = tokio::task::spawn_blocking(move || {
                let file = match handle_for_extract {
                    Some(file) => file,
                    None => {
                        open_downloaded_archive_handle(&extract_path).map_err(|e| e.to_string())?
                    }
                };
                extract_archive_safely_cancellable_from_file(
                    &extract_path,
                    file,
                    zone.as_ref(),
                    &extract_flag,
                )
            })
            .await;
            watcher.abort();
            let was_cancelled = flag.load(Ordering::SeqCst);
            // Gate claimed during the long extract: report not-finished
            // (like the hash path) so the row stays Finalizing instead of
            // completing with a latch-blocked persist that redoes the
            // extraction into a duplicate folder next start.
            if gate_cancelled() {
                return false;
            }
            // Recycle only a complete extraction: with skipped entries
            // the archive is the only copy of the missing content. The recycle
            // runs after the extraction outcome is persisted (RB-15).
            let recycle_after_extract = matches!(
                &outcome,
                Ok(Ok(outcome))
                    if outcome.extracted
                        && outcome.skipped_entries == 0
                        && recycle_archive
                        && !was_cancelled
                        && !is_cancelled()
            );
            match outcome {
                Ok(Ok(outcome)) if outcome.extracted && outcome.skipped_entries > 0 => {
                    let message = skipped_entries_message(outcome.skipped_entries);
                    item.extract_error = Some(message.clone());
                    crate::io::diag::note(&format!(
                        "auto-extract incomplete for {}: {message}",
                        archive_path.display()
                    ));
                }
                Ok(Ok(_)) => {}
                Ok(Err(err)) => {
                    if was_cancelled {
                        crate::io::diag::note(&format!(
                            "extraction cancelled for {}",
                            archive_path.display()
                        ));
                    } else {
                        let message = redact_log_text(&err);
                        item.extract_error = Some(message.clone());
                        crate::io::diag::note(&format!(
                            "auto-extract failed for {}: {message}",
                            archive_path.display()
                        ));
                    }
                }
                Err(err) => {
                    let message = redact_log_text(&err.to_string());
                    item.extract_error = Some(message.clone());
                    crate::io::diag::note(&format!(
                        "auto-extract task failed for {}: {message}",
                        archive_path.display()
                    ));
                }
            }
            // RB-15: the extraction step has a recorded outcome (success, skipped entries or
            // error). Persist it before returning so a crash before `Completed` is persisted
            // does not re-run extraction into a duplicate `<name> (1)` folder on restart.
            item.post_extract_done = true;
            self.sync_item_metadata(item);
            self.persist_state_off_runtime().await;
            #[cfg(test)]
            {
                // Test hook: hold between the extraction persist and the recycle/finish so a
                // test can prove the intermediate state is on disk (RB-15).
                let gate = self
                    .post_extract_gate
                    .lock()
                    .ok()
                    .and_then(|gate| gate.clone());
                if let Some(gate) = gate {
                    gate.reached.notify_one();
                    gate.release.notified().await;
                }
            }
            // LG-R16-002: `recycle_after_extract` was computed before the
            // persist await above (and the test gate), while the watcher was
            // aborted after extraction — a cancel/gate claimed in that window
            // must still win. Recheck immediately before spawning the recycle;
            // when fired, the archive stays on disk for inspection.
            if recycle_after_extract && is_cancelled() {
                crate::io::diag::note(&format!(
                    "recycle after extract skipped for {}: cancelled before recycle; archive kept",
                    archive_path.display()
                ));
            } else if recycle_after_extract {
                // SHFileOperationW is synchronous shell work; keep it off the
                // 2-worker runtime like the hash/extract steps above.
                // LG-R13-002 accepted residual: between the extraction handle's
                // drop (above) and this `recycle_file(&archive_path)` there is a
                // window in which a same-user process could swap the path, so the
                // file recycled might not be the bytes that were extracted.
                // Accepted: the precondition is same-user code execution, the
                // recycle is undoable via the Recycle Bin (never a permanent
                // delete), and anchoring the path/handle would buy nothing
                // against an actor who can already rewrite the persisted state.
                let recycle_path = archive_path.clone();
                match tokio::task::spawn_blocking(move || win32_shell::recycle_file(&recycle_path))
                    .await
                {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        crate::io::diag::note(&format!(
                            "recycle after extract failed for {}: {}",
                            archive_path.display(),
                            redact_log_text(&err.to_string())
                        ));
                    }
                    Err(err) => {
                        crate::io::diag::note(&format!(
                            "recycle task failed for {}: {}",
                            archive_path.display(),
                            redact_log_text(&err.to_string())
                        ));
                    }
                }
            }
        }
        true
    }

    /// Sidecar proving that a 0-byte target is LeanGet's own claim placeholder, not a foreign
    /// file that happened to be empty. Removed after a successful rename.
    pub(in crate::core) fn claim_marker_for(target: &Path) -> PathBuf {
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string());
        target.with_file_name(format!("{name}.leanget.claim"))
    }

    /// Marker body binding the placeholder to one download row. An empty or
    /// foreign `.leanget.claim` file proves nothing and is never trusted.
    pub(in crate::core) fn claim_marker_body(item: &DownloadItem) -> String {
        format!(
            "{CLAIM_MARKER_MAGIC}\nid={}\nname={}\npid={}\n",
            item.id.0,
            item.filename,
            std::process::id()
        )
    }

    /// True when `marker` carries LeanGet's magic and names exactly this
    /// row/target, so its 0-byte sibling is our crash placeholder.
    pub(in crate::core) fn claim_marker_matches(marker: &Path, item: &DownloadItem) -> bool {
        let Some(raw) = atomic_fs::read_capped(marker, 1024) else {
            return false;
        };
        let Ok(text) = String::from_utf8(raw) else {
            return false;
        };
        let mut lines = text.lines();
        lines.next() == Some(CLAIM_MARKER_MAGIC)
            && lines.any(|line| line == format!("id={}", item.id.0))
            && text
                .lines()
                .any(|line| line == format!("name={}", item.filename))
    }

    pub(in crate::core) fn sync_item_metadata(&self, item: &DownloadItem) {
        if let Ok(mut guard) = self.state.lock() {
            let mut content_changed = false;
            if let Some(entry) = guard.item_mut(item.id) {
                // Funnel for every local-clone status/filename change (task start,
                // finalizing, claim rename, post-processing): bump only when the
                // RowIndexMap inputs actually change, so progress-only syncs keep
                // the UI cache valid.
                content_changed = entry.status != item.status || entry.filename != item.filename;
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
                entry.post_phase = item.post_phase;
                entry.post_started_unix = item.post_started_unix;
                entry.sha256_verified = item.sha256_verified;
                entry.sha256_error = item.sha256_error.clone();
                entry.extract_error = item.extract_error.clone();
                entry.post_extract_done = item.post_extract_done;
                if matches!(entry.status, DownloadStatus::Finalizing) {
                    entry.speed_bps = 0;
                    entry.eta_secs = Some(0);
                    // The ticker skips this row from now on, so its last sample must not stick.
                    entry.segment_progress.fill(1.0);
                }
            }
            if content_changed {
                guard.bump_content_revision();
            }
        }
        self.publish_snapshot();
    }
}

const CLAIM_MARKER_MAGIC: &str = "leanget-claim-v1";

/// Crashed finalization leftovers are only leftovers once they are this old.
const STALE_DOWNLOAD_ARTIFACT_AGE: Duration = Duration::from_secs(60 * 60);
const MAX_SWEEP_ENTRIES: usize = 4096;

/// Best-effort startup sweep of crashed-finalization claim markers in
/// `dir`, older than an hour. Only markers carrying LeanGet's magic body
/// are removed: a user file that merely matches the name pattern is never
/// deleted. Remote-ZIP `<name>.tmp.<pid>.<seq>` payloads carry no owner
/// marker, so they are deliberately not swept by name pattern any more.
/// Only the single-instance primary calls this.
pub(in crate::core) fn sweep_stale_download_artifacts(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let now = SystemTime::now();
    for entry in entries.flatten().take(MAX_SWEEP_ENTRIES) {
        let file_name = entry.file_name();
        let file_name = file_name.to_string_lossy();
        if !file_name.ends_with(".leanget.claim") {
            continue;
        }
        // P3-1 (same pattern as the tmp sweep): never judge a candidate by
        // its target's age or unlink a name whose final component is a
        // symlink/reparse point planted under the claim name.
        if is_reparse_or_symlink(&entry.path()) {
            crate::io::diag::note(&format!(
                "skipping stale-claim sweep for reparse candidate {}; keeping it",
                entry.path().display()
            ));
            continue;
        }
        let is_stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|modified| now.duration_since(modified).ok())
            .is_some_and(|age| age >= STALE_DOWNLOAD_ARTIFACT_AGE);
        if is_stale && claim_marker_has_magic(&entry.path()) {
            // RB-17: a crash between claiming the final name and the rename leaves an empty
            // placeholder next to our marker. Sweep both together, or the orphan blocks the
            // name forever and the retry lands on `name (1).ext`. Only a 0-byte regular file
            // is removed; a real user file is never touched.
            if let Some(target_name) = file_name.strip_suffix(".leanget.claim") {
                let target = entry.path().with_file_name(target_name);
                // Describe the placeholder itself: a symlink/junction target
                // (even to a 0-byte file) is not our crash placeholder.
                if !is_reparse_or_symlink(&target)
                    && fs::symlink_metadata(&target).is_ok_and(|m| m.is_file() && m.len() == 0)
                {
                    let _ = fs::remove_file(&target);
                }
            }
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn claim_marker_has_magic(marker: &Path) -> bool {
    atomic_fs::read_capped(marker, 1024)
        .and_then(|raw| String::from_utf8(raw).ok())
        .is_some_and(|text| text.lines().next() == Some(CLAIM_MARKER_MAGIC))
}

/// Row-visible note for a partial extraction (singular/plural pinned by test).
fn skipped_entries_message(skipped: usize) -> String {
    if skipped == 1 {
        "1 archive entry skipped".to_string()
    } else {
        format!("{skipped} archive entries skipped")
    }
}

/// Whether auto-extraction may proceed for a row with this hash state. No requested
/// verification means nothing to gate on; a verified match proceeds as before. Anything
/// else blocks extraction (and with it, the recycle) so the unverified archive stays on
/// disk for inspection: a settled negative verdict — mismatch (`Some(false)`) or a hash
/// step that could not run (`sha256_error`) — and, defensively, a still-pending verdict
/// (`None`/`None`). Pending cannot reach the extract step today (the hash step above
/// settles it first), but the predicate must not rely on that ordering.
fn allow_auto_extract(
    expected_sha256: Option<&str>,
    sha256_verified: Option<bool>,
    _sha256_error: Option<&str>,
) -> bool {
    expected_sha256.is_none() || sha256_verified == Some(true)
}

/// Records the requested SHA-256 verdict, or a redacted failure reason when the check could not
/// run (unreadable/locked file, panicked worker). Returns the line to log on failure, `None` on
/// success. Pure apart from the item update so the error path is testable without a filesystem.
fn apply_expected_hash(
    item: &mut DownloadItem,
    expected: &str,
    outcome: Result<String, String>,
) -> Option<String> {
    match outcome {
        Ok(actual) => {
            item.sha256_verified = Some(actual.eq_ignore_ascii_case(expected));
            item.sha256_error = None;
            None
        }
        Err(error) => {
            let error = redact_log_text(&error);
            item.sha256_verified = None;
            item.sha256_error = Some(error.clone());
            Some(format!(
                "SHA-256 verification failed for {}: {error}",
                item.filename
            ))
        }
    }
}

/// LG-R19-002: when the claim deduped the target, fold the deduped
/// filename/target_path into the engine-state row and invoke `persist_claimed`
/// (a synchronous state.toml snapshot) BEFORE the rename publishes the file.
/// No-op when the claim kept the pre-claim target — the post-finalize sync in
/// `run_download_task` already persists that case. Deadlock discipline: the
/// state lock is released BEFORE `persist_claimed` runs, because the persist
/// snapshot re-locks state internally. Only filename/target_path are touched,
/// never the task-local clone's status/counters (the row may be fresher).
fn persist_claimed_target(
    state: &Mutex<EngineState>,
    pre_claim: &DownloadItem,
    claimed: &DownloadItem,
    persist_claimed: &(dyn Fn() + Send + Sync),
) {
    if claimed.target_path == pre_claim.target_path && claimed.filename == pre_claim.filename {
        return;
    }
    if let Ok(mut guard) = state.lock()
        && let Some(entry) = guard.item_mut(claimed.id)
    {
        entry.filename = claimed.filename.clone();
        entry.target_path = claimed.target_path.clone();
    }
    persist_claimed();
}

/// Claims the target, writes the Mark-of-the-Web onto the `.part` file (the stream moves with
/// the rename) and publishes it. The item is returned in every case because claiming may have
/// moved it to another name.
#[allow(clippy::too_many_arguments)]
fn finalize_on_disk(
    state: &Mutex<EngineState>,
    item: DownloadItem,
    write_motw: bool,
    shutting_down: &AtomicBool,
    power_firing: &AtomicBool,
    final_flush_done: &AtomicBool,
    cancel_rx: &watch::Receiver<StopReason>,
    persist_claimed: &(dyn Fn() + Send + Sync),
) -> (DownloadItem, Result<(), TaskAbort>) {
    // Quit, a firing power action, or the completed final flush all mean
    // "do not publish now": the .part + meta stay on disk and the next
    // start re-finalizes from the persisted Finalizing state. LG-R16-004:
    // a user Pause/CancelRemove folds into the same checkpoints — finalize
    // itself removes only the claim placeholder + marker and publishes
    // nothing; a CancelRemove still surfaces as Paused here because
    // `run_download_task` re-reads the stop reason under the state lock and
    // removes the row (and, by its own cleanup, part/meta) itself.
    let aborted = || {
        shutting_down.load(Ordering::SeqCst)
            || power_firing.load(Ordering::SeqCst)
            || final_flush_done.load(Ordering::SeqCst)
            || matches!(
                *cancel_rx.borrow(),
                StopReason::Pause | StopReason::CancelRemove
            )
    };
    if aborted() {
        return (item, Err(TaskAbort::Paused));
    }
    // A truncated/forged .part whose meta claims full segments must not be
    // published as complete (zero-filled gaps would pass silently). Transient
    // metadata errors must NOT discard a resumable .part/.meta.
    if let Some(total) = item.total_bytes {
        match std::fs::metadata(&item.part_path) {
            Ok(meta) if meta.len() == total => {}
            Ok(_) => {
                // Re-check gates right before deleting: on a slow FS the metadata
                // probe above can straddle a quit/power claim, and deleting the
                // resumable part/meta is exactly what the abort path must avoid.
                if aborted() {
                    return (item, Err(TaskAbort::Paused));
                }
                let _ = fs::remove_file(&item.part_path);
                let _ = fs::remove_file(&item.meta_path);
                return (
                    item,
                    Err(TaskAbort::Failed(
                        "part file size does not match the download; discarding partial data"
                            .to_string(),
                    )),
                );
            }
            Err(err) => {
                if aborted() {
                    return (item, Err(TaskAbort::Paused));
                }
                return (
                    item,
                    Err(TaskAbort::Failed(format!(
                        "could not inspect part file before finalizing: {err}"
                    ))),
                );
            }
        }
    }
    let pre_claim_item = item.clone();
    let item = match claim_final_target_on_disk(state, item.clone()) {
        Ok(claimed) => claimed,
        Err(abort) => return (item, Err(abort)),
    };
    // LG-R13-013: surface (do not change outcome) an overlong final target
    // while long paths are disabled; shortening is an R15+ decision.
    crate::io::long_path::note_if_overlong_path(&item.target_path);
    // LG-R16-004: a pause/cancel/gate claimed during the claim above must
    // stop before the MOTW write: drop only our placeholder + marker and
    // leave .part/.meta untouched for the next start.
    if aborted() {
        let marker = DownloadEngine::claim_marker_for(&item.target_path);
        let _ = fs::remove_file(&item.target_path);
        let _ = fs::remove_file(&marker);
        return (pre_claim_item, Err(TaskAbort::Paused));
    }
    // LG-R19-002: the claim may have deduped the target (foreign file present).
    // Persist that mapping NOW — synced to state.toml before the MOTW write and
    // rename below publish it — so a crash in the rename/meta-delete window
    // cannot resurrect the pre-claim target for a file that now lives at the
    // deduped name. The marker already binds this id to the deduped name, and
    // re-finalization from the persisted deduped target is idempotent (claim
    // reuses its own placeholder or dedups again around foreign files).
    persist_claimed_target(state, &pre_claim_item, &item, persist_claimed);
    if write_motw {
        // LG-022: one retry (after 100 ms) for a transient AV/indexer lock on
        // the ADS, then a visible log line. Non-NTFS targets keep working;
        // executables fail closed and leave .part/.meta for a later retry.
        if let Err(msg) = apply_motw_with_retry(&item.target_path, &item.filename, || {
            atomic_fs::write_zone_identifier(
                &item.part_path,
                item.referrer.as_deref(),
                Some(&item.url),
            )
        }) {
            let marker = DownloadEngine::claim_marker_for(&item.target_path);
            let _ = fs::remove_file(&item.target_path);
            let _ = fs::remove_file(&marker);
            return (pre_claim_item, Err(TaskAbort::Failed(msg)));
        }
    }
    let marker = DownloadEngine::claim_marker_for(&item.target_path);
    if aborted() {
        let _ = fs::remove_file(&item.target_path);
        let _ = fs::remove_file(&marker);
        return (pre_claim_item, Err(TaskAbort::Paused));
    }
    if let Err(err) =
        atomic_fs::rename_with_retry_unless(&item.part_path, &item.target_path, aborted)
    {
        // The placeholder is the empty file claiming just created.
        let _ = fs::remove_file(&item.target_path);
        let _ = fs::remove_file(marker);
        // A gate claimed during the rename backoff must stay a pause, not a
        // failure: the .part/.meta pair is intact for the next start (LG-006).
        if aborted() {
            return (pre_claim_item, Err(TaskAbort::Paused));
        }
        let message = err.to_string();
        return (pre_claim_item, Err(TaskAbort::Failed(message)));
    }
    let _ = fs::remove_file(&item.meta_path);
    let _ = fs::remove_file(marker);
    (item, Ok(()))
}

/// Blocking half of finalization: atomically claim a free final path by creating an empty
/// placeholder with `create_new`, write the claim marker, and deduplicate when needed. Runs on
/// the blocking pool so the clamped-worker network runtime keeps servicing other bodies.
fn claim_final_target_on_disk(
    state: &Mutex<EngineState>,
    mut item: DownloadItem,
) -> Result<DownloadItem, TaskAbort> {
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
                let marker = DownloadEngine::claim_marker_for(&item.target_path);
                // Exclusive-create the marker: on a taken name (stale or planted
                // symlink) unlink the name itself first, never write through it.
                let body = DownloadEngine::claim_marker_body(&item);
                let write_marker = |path: &Path| {
                    use std::io::Write as _;
                    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
                    file.write_all(body.as_bytes())?;
                    file.sync_all()
                };
                let marker_result = write_marker(&marker).or_else(|err| {
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        let _ = fs::remove_file(&marker);
                        write_marker(&marker)
                    } else {
                        Err(err)
                    }
                });
                if let Err(err) = marker_result {
                    let _ = fs::remove_file(&item.target_path);
                    return Err(TaskAbort::Failed(format!(
                        "failed to create finalization marker: {err}"
                    )));
                }
                return Ok(item);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Only reuse a 0-byte target when our own marker proves it is a crash
                // placeholder; a foreign empty file must be deduplicated instead.
                if candidate == item.target_path
                    && DownloadEngine::claim_marker_matches(
                        &DownloadEngine::claim_marker_for(&candidate),
                        &item,
                    )
                    && fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() == 0)
                {
                    return Ok(item);
                }
                let name = candidate
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| item.filename.clone());
                let dir = candidate
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let reserved = reserved_target_names_in(state, item.id);
                candidate = deduplicate_path_avoiding(&dir, &name, &reserved);
            }
            Err(e) => return Err(TaskAbort::Failed(e.to_string())),
        }
    }
    Err(TaskAbort::Failed(
        "could not find a free file name for the finished download".to_string(),
    ))
}

fn reserved_target_names_in(state: &Mutex<EngineState>, except: DownloadId) -> HashSet<String> {
    state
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

#[cfg(test)]
mod tests;

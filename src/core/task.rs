//! One download task: probe, target claiming, transfer orchestration and post-processing.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use reqwest::StatusCode;
use reqwest::header::{ACCEPT_ENCODING, CONTENT_DISPOSITION, CONTENT_TYPE};
use tokio::sync::watch;

use crate::core::archive::{ZoneMark, extract_archive_safely_cancellable, is_supported_archive};
use crate::core::engine::*;
use crate::core::filename::{
    deduplicate_path_avoiding, meta_path_for, part_path_for, resolve_filename,
    sanitize_windows_filename,
};
use crate::core::hash::compute_sha256_hex_cancellable;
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
        }
        self.engine.request_persist_state();
        self.engine.publish_snapshot();
        self.engine.schedule_queue();
    }
}

/// Sets `flag` as soon as the task's post-processing is explicitly cancelled
/// (`CancelPostProcessing`/`CancelRemove`): the blocking hash/extract workers poll it
/// between chunks. `Pause` deliberately does not set the flag (LG-001): quitting or
/// pausing everything must let a running hash/extract finish instead of silently
/// skipping it. A stop already signalled before the watcher starts is caught by the
/// initial borrow check.
fn spawn_cancel_watcher(
    cancel_rx: &watch::Receiver<StopReason>,
    flag: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    let mut rx = cancel_rx.clone();
    tokio::spawn(async move {
        let stopped = |rx: &watch::Receiver<StopReason>| {
            matches!(
                *rx.borrow(),
                StopReason::CancelPostProcessing | StopReason::CancelRemove
            )
        };
        // Loop until an explicit cancel: a plain Pause (quit / pause-all) is
        // seen first and must not end the watch, or a later explicit cancel of
        // the still-running hash/extract would never set the flag.
        loop {
            if stopped(&rx) {
                flag.store(true, Ordering::SeqCst);
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    })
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
            let finished_ok = outcome.is_ok();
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
        max_segments: u8,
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
        let part_len: Option<u64> = {
            let part_path = item.part_path.clone();
            tokio::task::spawn_blocking(move || fs::metadata(&part_path).ok().map(|md| md.len()))
                .await
                .unwrap_or(None)
        };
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
                            if let Some(entry) = guard.item_mut(item.id) {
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
                    && part_len == m.total_bytes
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
                    live_bytes.store(0, Ordering::Relaxed);
                    self.run_single_stream_from_response(item, *resp, cancel_rx, live_bytes)
                        .await?;
                }
                Err(RangedOutcome::RestartSingleStream) => {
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
                    self.run_single_stream_fallback(item, &probe.final_url, cancel_rx, live_bytes)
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
        let (finalized, outcome) = tokio::task::spawn_blocking(move || {
            finalize_on_disk(
                &state,
                owned,
                write_motw,
                &shutdown_flag,
                &power_flag,
                &flush_flag,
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
        let request = self
            .build_get_request_url(final_url, item)
            .header(ACCEPT_ENCODING, "identity");
        let resp = self
            .send_with_cancel_redirectless(request, cancel_rx)
            .await?;
        let status = resp.status();
        if !status.is_success() {
            if matches!(
                status,
                StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
            ) {
                self.record_host_throttle(final_url, 1);
            }
            return Err(TaskAbort::Failed(describe_status(status, resp.headers())));
        }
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
            let watcher = spawn_cancel_watcher(cancel_rx, Arc::clone(&flag));
            let hash_flag = Arc::clone(&flag);
            let hashed = tokio::task::spawn_blocking(move || {
                compute_sha256_hex_cancellable(&verify_path, &hash_flag)
            })
            .await;
            watcher.abort();
            if is_cancelled() || flag.load(Ordering::SeqCst) {
                return !gate_cancelled();
            }
            let outcome = match hashed {
                Ok(Ok(actual)) => Ok(actual),
                Ok(Err(err)) => Err(err.to_string()),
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
            let watcher = spawn_cancel_watcher(cancel_rx, Arc::clone(&flag));
            let extract_flag = Arc::clone(&flag);
            let extract_path = archive_path.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                extract_archive_safely_cancellable(&extract_path, zone.as_ref(), &extract_flag)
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
            if recycle_after_extract {
                // SHFileOperationW is synchronous shell work; keep it off the
                // 2-worker runtime like the hash/extract steps above.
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
        if let Ok(mut guard) = self.state.lock()
            && let Some(entry) = guard.item_mut(item.id)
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
                if fs::metadata(&target).is_ok_and(|m| m.is_file() && m.len() == 0) {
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

/// Claims the target, writes the Mark-of-the-Web onto the `.part` file (the stream moves with
/// the rename) and publishes it. The item is returned in every case because claiming may have
/// moved it to another name.
fn finalize_on_disk(
    state: &Mutex<EngineState>,
    item: DownloadItem,
    write_motw: bool,
    shutting_down: &AtomicBool,
    power_firing: &AtomicBool,
    final_flush_done: &AtomicBool,
) -> (DownloadItem, Result<(), TaskAbort>) {
    // Quit, a firing power action, or the completed final flush all mean
    // "do not publish now": the .part + meta stay on disk and the next
    // start re-finalizes from the persisted Finalizing state.
    let aborted = || {
        shutting_down.load(Ordering::SeqCst)
            || power_firing.load(Ordering::SeqCst)
            || final_flush_done.load(Ordering::SeqCst)
    };
    if aborted() {
        return (item, Err(TaskAbort::Paused));
    }
    // A truncated/forged .part whose meta claims full segments must not be
    // published as complete (zero-filled gaps would pass silently).
    if let Some(total) = item.total_bytes
        && std::fs::metadata(&item.part_path)
            .map(|m| m.len())
            .unwrap_or(u64::MAX)
            != total
    {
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
                "part file size does not match the download; discarding partial data".to_string(),
            )),
        );
    }
    let pre_claim_item = item.clone();
    let item = match claim_final_target_on_disk(state, item.clone()) {
        Ok(claimed) => claimed,
        Err(abort) => return (item, Err(abort)),
    };
    if write_motw {
        // LG-022: one retry for a transient AV/indexer lock on the ADS, then a visible log
        // line. The download itself is not failed: non-NTFS targets (FAT32/exFAT USB) can
        // never carry a Mark-of-the-Web, and failing those downloads would be worse than
        // the missing SmartScreen prompt. The failure is no longer silent.
        let mark = || {
            atomic_fs::write_zone_identifier(
                &item.part_path,
                item.referrer.as_deref(),
                Some(&item.url),
            )
        };
        if let Err(err) = mark().or_else(|_| mark()) {
            // Executables fail closed (same rule as archive extraction): an
            // unmarked .exe must not reach the user's disk. The .part and
            // its meta stay for a later retry; only the claim is released.
            if atomic_fs::is_executable_extension(&item.target_path) {
                let marker = DownloadEngine::claim_marker_for(&item.target_path);
                let _ = fs::remove_file(&item.target_path);
                let _ = fs::remove_file(&marker);
                return (
                    pre_claim_item,
                    Err(TaskAbort::Failed(format!(
                        "Mark-of-the-Web could not be applied: {err}"
                    ))),
                );
            }
            crate::io::diag::note(&format!(
                "Mark-of-the-Web failed for {} after retry: {err}",
                item.filename
            ));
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
/// the blocking pool so the 2-worker network runtime keeps servicing other bodies.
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
mod tests {
    use super::*;
    use crate::config::*;
    use crate::core::model::*;
    use crate::core::test_support::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    fn item_for_hash(filename: &str) -> DownloadItem {
        DownloadItem {
            id: DownloadId(1),
            url: format!("https://example.com/{filename}"),
            filename: filename.to_string(),
            target_path: PathBuf::from(filename),
            part_path: PathBuf::from(format!("{filename}.leanget.part")),
            meta_path: PathBuf::from(format!("{filename}.leanget.meta")),
            status: DownloadStatus::Completed,
            total_bytes: Some(10),
            downloaded_bytes: 10,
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
            expected_sha256: Some("abcd".to_string()),
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
        }
    }

    // P3-6: a requested verification that cannot run must be visible, not a neutral chip.
    #[test]
    fn a_requested_hash_that_cannot_run_sets_a_visible_error() {
        let mut item = item_for_hash("locked.bin");
        let message = apply_expected_hash(&mut item, "abcd", Err("access denied".to_string()))
            .expect("a failure must produce a log line");
        assert_eq!(item.sha256_verified, None);
        assert_eq!(item.sha256_error.as_deref(), Some("access denied"));
        assert!(message.contains("locked.bin"), "{message}");
    }

    #[test]
    fn a_successful_hash_clears_a_previous_error() {
        let mut item = item_for_hash("ok.bin");
        item.sha256_error = Some("old failure".to_string());
        assert!(apply_expected_hash(&mut item, "ABCD", Ok("abcd".to_string())).is_none());
        assert_eq!(item.sha256_verified, Some(true));
        assert_eq!(item.sha256_error, None);
    }

    #[test]
    fn skipped_entries_message_names_the_count() {
        assert_eq!(skipped_entries_message(1), "1 archive entry skipped");
        assert_eq!(skipped_entries_message(3), "3 archive entries skipped");
    }

    #[test]
    fn a_hash_mismatch_is_a_verdict_not_an_error() {
        let mut item = item_for_hash("bad.bin");
        assert!(apply_expected_hash(&mut item, "abcd", Ok("ffff".to_string())).is_none());
        assert_eq!(item.sha256_verified, Some(false));
        assert_eq!(item.sha256_error, None);
    }

    // LG-006: a gate claimed while the finalization rename backs off on a
    // transient (Defender-style) lock must surface as Paused, not Failed,
    // with .part/.meta intact and the claim placeholder/marker removed.
    #[tokio::test]
    async fn finalize_abort_during_rename_backoff_returns_paused_and_keeps_part() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = fresh_dir("finalize_abort_rename");
        let engine = engine_for(&dir, |_| {});
        let mut item = item_for_hash("payload.bin");
        item.target_path = dir.join("payload.bin");
        item.part_path = dir.join("payload.bin.leanget.part");
        item.meta_path = dir.join("payload.bin.leanget.meta");
        item.total_bytes = None;
        let target_path = item.target_path.clone();
        let part_path = item.part_path.clone();
        let meta_path = item.meta_path.clone();
        let marker = DownloadEngine::claim_marker_for(&target_path);
        fs::write(&part_path, b"complete payload").expect("write part");
        fs::write(&meta_path, b"meta").expect("write meta");

        let shutting_down = Arc::new(AtomicBool::new(false));
        let power_firing = Arc::new(AtomicBool::new(false));
        let final_flush_done = Arc::new(AtomicBool::new(false));
        let ready = Arc::new(AtomicBool::new(false));
        let release_holder = Arc::new(AtomicBool::new(false));
        let holder = {
            let lock_part = part_path.clone();
            let ready = Arc::clone(&ready);
            let abort_flag = Arc::clone(&shutting_down);
            let release_holder = Arc::clone(&release_holder);
            std::thread::spawn(move || {
                // No sharing at all: renaming this .part fails with a
                // sharing violation for as long as the holder lives.
                let file = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(&lock_part)
                    .expect("hold part open");
                ready.store(true, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(200));
                abort_flag.store(true, Ordering::SeqCst);
                // Keep holding the lock until finalize has returned: dropping
                // the file right after setting the flag races the next rename
                // attempt, which may then legitimately succeed (CI flake).
                while !release_holder.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                drop(file);
            })
        };
        while !ready.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let (_returned, result) = finalize_on_disk(
            &engine.state,
            item,
            false,
            &shutting_down,
            &power_firing,
            &final_flush_done,
        );
        release_holder.store(true, Ordering::SeqCst);
        holder.join().expect("holder thread");
        assert!(
            matches!(result, Err(TaskAbort::Paused)),
            "abort during rename backoff must return Paused"
        );
        assert_eq!(
            fs::read(&part_path).expect("part read"),
            b"complete payload",
            ".part must stay intact for the next start"
        );
        assert!(meta_path.exists(), ".meta must stay intact");
        assert!(!target_path.exists(), "claim placeholder must be removed");
        assert!(!marker.exists(), "claim marker must be removed");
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

    /// Ages a test file without a `filetime` dependency so the sweep's stale check can fire.
    fn set_age(path: &Path, age: Duration) {
        let modified = SystemTime::now() - age;
        fs::File::options()
            .write(true)
            .open(path)
            .expect("open for mtime")
            .set_modified(modified)
            .expect("set mtime");
    }

    // P3-4: a crash between claim and rename (or during Remote-ZIP extraction) must not leave
    // permanent droppings, and the sweep must never touch a live or ordinary file.
    #[test]
    fn startup_sweep_removes_only_stale_claim_and_remote_zip_temp_files() {
        let dir = fresh_dir("sweep_artifacts");
        let old = STALE_DOWNLOAD_ARTIFACT_AGE + Duration::from_secs(60);
        let stale_claim = dir.join("a.bin.leanget.claim");
        let fresh_claim = dir.join("b.bin.leanget.claim");
        let foreign_claim = dir.join("g.bin.leanget.claim");
        let stale_tmp = dir.join("c.bin.tmp.123.7");
        let stale_target = dir.join("a.bin");
        let ordinary = dir.join("f.bin");
        fs::write(
            &stale_claim,
            format!("{CLAIM_MARKER_MAGIC}\nid=1\nname=a.bin\n"),
        )
        .expect("seed claim");
        fs::write(&stale_target, b"").expect("seed crash placeholder");
        fs::write(
            &fresh_claim,
            format!("{CLAIM_MARKER_MAGIC}\nid=2\nname=b.bin\n"),
        )
        .expect("seed fresh claim");
        for path in [&foreign_claim, &stale_tmp, &ordinary] {
            fs::write(path, b"user data").expect("seed");
        }
        set_age(&stale_claim, old);
        set_age(&foreign_claim, old);
        set_age(&stale_tmp, old);
        set_age(&ordinary, old);

        sweep_stale_download_artifacts(&dir);

        assert!(
            !stale_claim.exists(),
            "stale magic claim marker must be swept"
        );
        assert!(
            !stale_target.exists(),
            "the 0-byte placeholder of a swept magic claim must go with it"
        );
        assert!(
            foreign_claim.exists(),
            "a claim-named user file without our magic is never swept"
        );
        assert!(
            stale_tmp.exists(),
            "tmp-pattern files carry no owner marker and are not swept by name"
        );
        assert!(
            fresh_claim.exists(),
            "a recent claim marker may belong to a live finalize"
        );
        assert!(ordinary.exists(), "ordinary user files are never swept");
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
        let p1 = &snap
            .items
            .iter()
            .find(|i| i.id == id1)
            .expect("i1")
            .target_path;
        let p2 = &snap
            .items
            .iter()
            .find(|i| i.id == id2)
            .expect("i2")
            .target_path;
        assert_ne!(p1, p2);

        engine.cancel_remove(id1, false);
        engine.cancel_remove(id2, false);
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
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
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
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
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
        assert_eq!(
            live.len(),
            6,
            "targets collided while downloading: {live:?}"
        );

        let mut finals = Vec::new();
        for id in &ids {
            let done = wait_within(&mut rx, *id, is_final, 10)
                .await
                .expect("final");
            assert!(
                matches!(done.status, DownloadStatus::Completed),
                "{:?}",
                done.status
            );
            assert!(done.target_path.exists());
            finals.push(done.target_path.to_string_lossy().to_lowercase());
        }
        finals.sort();
        finals.dedup();
        assert_eq!(finals.len(), 6);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    /// HEAD without `Accept-Ranges`/`Content-Type`, so the transfer takes the single-stream path;
    /// the GET answer is whatever the test scripts.
    async fn single_stream_outcome(
        tag: &str,
        filename: &str,
        get_head: &'static str,
        body: &'static [u8],
    ) -> (DownloadItem, Arc<DownloadEngine>, std::path::PathBuf) {
        let dir = fresh_dir(tag);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body.len(), ""))];
            }
            let head = format!(
                "HTTP/1.1 {get_head}Content-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            vec![Step::Write(head.into_bytes()), Step::Write(body.to_vec())]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = engine
            .add_download(AddDownloadRequest {
                url,
                filename: Some(filename.to_string()),
                ..Default::default()
            })
            .expect("add");
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        server.abort();
        (done, engine, dir)
    }

    fn failure_text(item: &DownloadItem) -> &str {
        match &item.status {
            DownloadStatus::Failed { error } => error,
            other => panic!("expected a failure, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn single_stream_html_page_is_not_saved_under_a_binary_name() {
        let (done, _engine, dir) = single_stream_outcome(
            "single_html",
            "archive.zip",
            "200 OK\r\nContent-Type: text/html; charset=utf-8\r\n",
            b"<html>please log in</html>",
        )
        .await;
        assert!(
            failure_text(&done).contains("web page instead of a file"),
            "{:?}",
            done.status
        );
        assert!(
            !done.target_path.exists(),
            "HTML must not be published as the file"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn single_stream_cloudflare_challenge_keeps_the_hint() {
        let (done, _engine, dir) = single_stream_outcome(
            "single_cf",
            "archive.zip",
            "403 Forbidden\r\ncf-mitigated: challenge\r\n",
            b"blocked",
        )
        .await;
        assert!(
            failure_text(&done).contains("Cloudflare browser challenge"),
            "{:?}",
            done.status
        );
        assert!(!done.target_path.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn single_stream_rate_limit_caps_the_host() {
        let (done, engine, dir) = single_stream_outcome(
            "single_429",
            "archive.zip",
            "429 Too Many Requests\r\n",
            b"slow down",
        )
        .await;
        assert!(failure_text(&done).contains("429"), "{:?}", done.status);
        let cap = engine
            .host_caps
            .lock()
            .expect("host caps")
            .get("127.0.0.1")
            .map(|(cap, _)| *cap);
        assert_eq!(cap, Some(1));
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn single_stream_html_is_accepted_for_pages_and_attachments() {
        const PAGE: &[u8] = b"<html>real content</html>";
        for (tag, filename, head) in [
            (
                "single_page",
                "page.html",
                "200 OK\r\nContent-Type: text/html\r\n",
            ),
            (
                "single_attach",
                "export.dat",
                "200 OK\r\nContent-Type: text/html\r\nContent-Disposition: attachment\r\n",
            ),
        ] {
            let (done, _engine, dir) = single_stream_outcome(tag, filename, head, PAGE).await;
            assert!(
                matches!(done.status, DownloadStatus::Completed),
                "{filename}: {:?}",
                done.status
            );
            assert_eq!(fs::read(&done.target_path).expect("read target"), PAGE);
            let _ = fs::remove_dir_all(&dir);
        }
    }

    // LG-007: a ranged restart (200 instead of 206) whose response is
    // text/html but carries an attachment disposition must complete via the
    // single-stream restart, not fail as an HTML interstitial.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ranged_restart_attachment_html_completes_instead_of_failing() {
        let dir = fresh_dir("ranged_restart_attach");
        let body = payload(4 * 1024 * 1024);
        let restart_mode = Arc::new(AtomicBool::new(false));
        let handler_body = body.clone();
        let flag = Arc::clone(&restart_mode);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    handler_body.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            if flag.load(Ordering::SeqCst) {
                // Server ignores Range/If-Range and answers 200 with an HTML
                // content type but an explicit attachment disposition.
                return vec![
                    Step::Write(head_ok(
                        handler_body.len(),
                        "Content-Type: text/html\r\nContent-Disposition: attachment; filename=\"export.dat\"\r\n",
                    )),
                    Step::Write(handler_body.clone()),
                ];
            }
            match req.range() {
                Some((s, e)) => {
                    let e = e.min(handler_body.len() - 1);
                    let mut steps = vec![Step::Write(partial_head(
                        s,
                        e,
                        handler_body.len(),
                        "ETag: \"v1\"\r\n",
                    ))];
                    for chunk in handler_body[s..=e].chunks(8192) {
                        steps.push(Step::Write(chunk.to_vec()));
                        steps.push(Step::Sleep(Duration::from_millis(50)));
                    }
                    steps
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
        let running =
            wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
        engine.pause_all();
        {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_active_tasks(Duration::from_secs(10))
            })
            .await
            .expect("waiter");
        }
        assert!(
            load_part_meta(&running.meta_path).is_some(),
            "paused ranged transfer must leave resume metadata"
        );
        restart_mode.store(true, Ordering::SeqCst);
        engine.resume_all();
        let done = wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Completed), 15)
            .await
            .expect("ranged restart with attachment disposition must complete");
        assert_eq!(fs::read(&done.target_path).expect("read target"), body);
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // RB-20 acceptance: once resume progress exists, a 206 total that disagrees with the probe
    // must still fail (keeping the partial data) instead of falling back and discarding it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn total_conflict_with_resume_progress_still_fails() {
        let dir = fresh_dir("rb20_resume_conflict");
        // 3 MiB across 4 segments (768 KiB each): the first 512 KiB hand-off commits while the
        // remaining 256 KiB per segment is still streaming, so progress is visible before the
        // pause even with the 512 KiB double-buffered write buffers (P-01).
        let body = payload(3 * 1024 * 1024);
        let conflict = Arc::new(AtomicBool::new(false));
        let handler_body = body.clone();
        let flag = Arc::clone(&conflict);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    handler_body.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            let reported_total = if flag.load(Ordering::SeqCst) {
                handler_body.len() + 1
            } else {
                handler_body.len()
            };
            match req.range() {
                Some((s, e)) => {
                    let e = e.min(handler_body.len() - 1);
                    let mut steps = vec![Step::Write(partial_head(
                        s,
                        e,
                        reported_total,
                        "ETag: \"v1\"\r\n",
                    ))];
                    for chunk in handler_body[s..=e].chunks(8192) {
                        steps.push(Step::Write(chunk.to_vec()));
                        steps.push(Step::Sleep(Duration::from_millis(50)));
                    }
                    steps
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
        wait_for_item_within(
            &mut rx,
            id,
            |item| matches!(item.status, DownloadStatus::Downloading) && item.downloaded_bytes > 0,
            10,
        )
        .await
        .expect("progress before pause");
        engine.pause_all();
        {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_active_tasks(Duration::from_secs(10))
            })
            .await
            .expect("waiter");
        }
        conflict.store(true, Ordering::SeqCst);
        engine.resume_all();
        let done = wait_within(&mut rx, id, is_failed, 15)
            .await
            .expect("resume total mismatch must fail");
        assert!(is_failed(&done.status), "{:?}", done.status);
        assert!(!done.target_path.exists());
        assert!(
            done.meta_path.exists(),
            "resume progress must be kept for a later retry"
        );
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // Hashing and extraction run after the final rename. Until they finish the download must
    // still count as active (sleep inhibitor, "after completion" actions) and stay in the list.
    #[tokio::test]
    async fn post_processing_keeps_the_download_active_until_it_finishes() {
        let dir = fresh_dir("finalizing");
        let body = payload(4096);
        let (url, _log, server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
        let engine = engine_for(&dir, |_| {});
        let gate = Arc::new(PostProcessingGate::default());
        *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("post-processing reached");

        // Let the 20 Hz ticker run a few times while the task is held.
        tokio::time::sleep(Duration::from_millis(200)).await;
        let held = engine.snapshot();
        assert_eq!(
            held.active_count, 1,
            "post-processing must keep the engine busy"
        );
        assert!(!held.has_completed, "nothing is clearable yet");
        assert_eq!(held.total_speed_bps, 0);
        assert_eq!(held.items[0].speed_bps, 0);
        assert_eq!(held.items[0].eta_secs, Some(0));
        assert!(held.items[0].target_path.exists());
        let saved = PersistedState::load_from(&dir.join("state.toml"));
        assert!(
            matches!(saved.items[0].status, DownloadStatus::Completed),
            "a restart now must not download again: {:?}",
            saved.items[0].status
        );

        engine.clear_completed();
        engine.pause(id);
        assert_eq!(
            engine.snapshot().items.len(),
            1,
            "the row stays until the task is done"
        );

        gate.release.notify_one();
        let done = wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Completed), 10)
            .await
            .expect("completed");
        assert_eq!(fs::read(&done.target_path).expect("read target"), body);
        let after = engine.snapshot();
        assert_eq!(after.active_count, 0);
        assert!(after.has_completed);
        assert_eq!(after.stats.total_completed_count, 1);
        assert_eq!(after.stats.total_bytes_downloaded, 4096);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // LG-007: a panic inside a download task must not leak the active slot. The row ends
    // Failed("internal error") and the scheduler can use the slot again.
    #[tokio::test]
    async fn a_panicking_task_marks_the_row_failed_and_frees_the_slot() {
        let dir = fresh_dir("panic_guard");
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        engine.force_task_panic.store(true, Ordering::SeqCst);
        let id = add_url(&engine, "https://127.0.0.1:1/panic.bin");

        let failed = wait_within(&mut rx, id, is_failed, 10)
            .await
            .expect("panicking task must surface as a Failed row");
        assert!(
            matches!(&failed.status, DownloadStatus::Failed { error } if error.contains("internal error")),
            "{:?}",
            failed.status
        );
        assert!(
            engine.state.lock().expect("state").active.is_empty(),
            "the active slot must be freed"
        );
        assert_eq!(engine.snapshot().running_tasks, 0);

        let _ = fs::remove_dir_all(&dir);
    }

    // The UI offers no removal while finalizing, but a click can race the status change: the
    // existing `cancel_remove` contract still holds once the task finishes.
    #[tokio::test]
    async fn removal_during_post_processing_deletes_the_file_when_asked() {
        let dir = fresh_dir("finalizing_remove");
        let body = payload(4096);
        let (url, _log, server) = spawn_script_server(ranged_handler(body, "")).await;
        let engine = engine_for(&dir, |_| {});
        let gate = Arc::new(PostProcessingGate::default());
        *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
        let id = add_url(&engine, &url);
        tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("post-processing reached");
        let target = engine.snapshot().items[0].target_path.clone();

        engine.cancel_remove(id, true);
        assert!(engine.snapshot().items.is_empty());
        gate.release.notify_one();
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while target.exists() || !engine.state.lock().expect("state").active.is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "removal did not finish"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(engine.snapshot().stats.total_completed_count, 0);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // AR-052: a planted symlink at the predictable .part name must not
    // redirect the ranged reserve/write into the victim file on resume.
    // The victim is sized exactly like the download so the resume
    // metadata check (part length == total, following the link) passes
    // and the reserve guard is the thing that has to refuse.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn planted_symlink_at_part_path_is_refused_on_resume() {
        let dir = fresh_dir("part_symlink_resume");
        let body = payload(512 * 1024);
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(50),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let running =
            wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
        engine.pause_all();
        {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_active_tasks(Duration::from_secs(10))
            })
            .await
            .expect("waiter");
        }
        let item = running;
        assert!(
            load_part_meta(&item.meta_path).is_some(),
            "paused transfer must leave resume metadata"
        );
        let victim = dir.join("victim.bin");
        let victim_bytes = vec![b'O'; body.len()];
        fs::write(&victim, &victim_bytes).expect("victim");
        fs::remove_file(&item.part_path).expect("remove real part");
        std::os::windows::fs::symlink_file(&victim, &item.part_path).expect("plant symlink");

        engine.resume_all();
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(is_failed(&done.status), "{:?}", done.status);
        assert_eq!(
            fs::read(&victim).expect("victim read"),
            victim_bytes,
            "no reserved/written byte may land in the symlink target"
        );
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // AR-052 fresh-download variant: a planted junction at the .part name
    // is unlinked as a stale artifact (never followed), the download
    // completes into a regular file, and the junction target stays empty.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn planted_junction_at_part_path_is_not_followed_fresh() {
        let dir = fresh_dir("part_junction_single");
        let victim_dir = dir.join("victim_dir");
        fs::create_dir_all(&victim_dir).expect("mkdir");
        let part = dir.join("victim.bin.leanget.part");
        std::os::windows::fs::symlink_dir(&victim_dir, &part).expect("plant junction");
        let body = payload(4096);
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: false,
            chunk_delay: Duration::from_millis(1),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = engine
            .add_download(AddDownloadRequest {
                url,
                filename: Some("victim.bin".to_string()),
                ..Default::default()
            })
            .expect("add");
        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(!is_failed(&done.status), "{:?}", done.status);
        assert_eq!(fs::read(&done.target_path).expect("target read"), body);
        assert_eq!(
            fs::read_dir(&victim_dir).expect("victim dir").count(),
            0,
            "nothing may be written through the junction"
        );
        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // The last progress sample can predate the final bytes; the rows must not keep showing
    // half-filled segment bars (or a speed) for as long as hashing and extraction take.
    #[tokio::test]
    async fn entering_finalizing_fills_the_segment_bars() {
        let dir = fresh_dir("finalizing_bars");
        let engine = engine_for(&dir, |_| {});
        let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        add_url(&engine, &url);
        let item = {
            let mut guard = engine.state.lock().expect("state");
            let entry = Arc::make_mut(&mut Arc::make_mut(&mut guard.items)[0]);
            entry.status = DownloadStatus::Finalizing;
            entry.segment_progress = vec![0.4, 0.9];
            entry.speed_bps = 5;
            entry.clone()
        };

        engine.sync_item_metadata(&item);

        let row = engine.snapshot().items[0].clone();
        assert_eq!(row.segment_progress, vec![1.0, 1.0]);
        assert_eq!(row.speed_bps, 0);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    /// Runs a ZIP download until post-processing is reached and holds it there, as a quit or a
    /// crash would. Returns the directory, the held engine and the archive bytes.
    async fn interrupted_in_post_processing(
        tag: &str,
        expected_sha: bool,
    ) -> (std::path::PathBuf, Arc<DownloadEngine>, Vec<u8>) {
        let dir = fresh_dir(tag);
        let source = dir.join("source.bin");
        write_test_zip(&source, &[("inner.txt", b"inner payload")], &[]);
        let body = fs::read(&source).expect("zip bytes");
        let digest =
            expected_sha.then(|| crate::core::hash::compute_sha256_hex(&source).expect("digest"));
        let (url, _log, _server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
        let engine = engine_for(&dir, |cfg| cfg.auto_extract_zip = true);
        let gate = Arc::new(PostProcessingGate::default());
        *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
        engine
            .add_download(AddDownloadRequest {
                url,
                filename: Some("bundle.zip".to_string()),
                expected_sha256: digest,
                ..Default::default()
            })
            .expect("add");
        tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("post-processing reached");
        (dir, engine, body)
    }

    /// The next start, before anything asked it to resume.
    fn restart(dir: &std::path::Path, persisted: PersistedState) -> Arc<DownloadEngine> {
        DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &Config {
                auto_extract_zip: true,
                ..test_config(dir)
            },
            persisted,
            dir.join("state-restarted.toml"),
        )
        .expect("restarted engine")
    }

    // Quitting right after the rename must never leave an unmarked file, and the state file has
    // to stay readable for a build that does not know `Finalizing`.
    #[tokio::test]
    async fn the_finished_file_is_marked_and_saved_compatibly_before_post_processing() {
        let (dir, engine, _body) = interrupted_in_post_processing("motw_first", false).await;
        let target = engine.snapshot().items[0].target_path.clone();

        let mut ads = target.as_os_str().to_os_string();
        ads.push(":Zone.Identifier");
        let zone = fs::read_to_string(std::path::PathBuf::from(ads)).expect("zone stream");
        assert!(zone.contains("ZoneId=3"), "{zone}");
        let saved = fs::read_to_string(dir.join("state.toml")).expect("state file");
        assert!(saved.contains("\"Completed\""), "{saved}");
        assert!(!saved.contains("\"Finalizing\""), "{saved}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn interrupted_post_processing_is_finished_after_a_restart() {
        let (dir, held, body) = interrupted_in_post_processing("resume_post", true).await;
        let persisted = PersistedState::load_from(&dir.join("state.toml"));

        let engine = restart(&dir, persisted);
        let mut rx = engine.subscribe();
        assert_eq!(engine.resume_interrupted_post_processing(), 0);
        let id = engine.snapshot().items[0].id;
        let done = wait_for_item_within(
            &mut rx,
            id,
            |item| item.status == DownloadStatus::Completed && item.sha256_verified.is_some(),
            10,
        )
        .await
        .expect("post-processing finished after the restart");
        assert_eq!(done.sha256_verified, Some(true));
        assert_eq!(
            fs::read(dir.join("bundle").join("inner.txt")).expect("extracted"),
            b"inner payload"
        );
        assert_eq!(
            fs::read(&done.target_path).expect("archive untouched"),
            body
        );
        let stats = engine.snapshot().stats;
        assert_eq!(stats.total_completed_count, 1);
        assert_eq!(stats.total_bytes_downloaded, body.len() as u64);
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    // A file that takes the process down during post-processing must not do so on every start.
    #[tokio::test]
    async fn post_processing_is_not_resumed_forever() {
        let (dir, held, _body) = interrupted_in_post_processing("resume_limit", false).await;
        let mut persisted = PersistedState::load_from(&dir.join("state.toml"));
        assert_eq!(persisted.post_processing.len(), 1);
        persisted.post_processing[0].resumes = MAX_POST_PROCESSING_RESUMES;

        let engine = restart(&dir, persisted);
        assert_eq!(engine.resume_interrupted_post_processing(), 1);
        let snap = engine.snapshot();
        assert_eq!(snap.active_count, 0);
        assert_eq!(snap.items[0].status, DownloadStatus::Completed);
        assert!(
            !dir.join("bundle").exists(),
            "nothing may be extracted any more"
        );
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    // RB-15: extraction success (and the hash result) is persisted before the task completes;
    // a crash in that window must not re-extract the archive into a duplicate `bundle (1)`
    // folder on the next start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn extraction_success_is_persisted_before_completion_and_not_repeated_after_restart() {
        let dir = fresh_dir("post_extract_persist");
        let source = dir.join("source.bin");
        write_test_zip(&source, &[("inner.txt", b"inner payload")], &[]);
        let body = fs::read(&source).expect("zip bytes");
        let digest = crate::core::hash::compute_sha256_hex(&source).expect("digest");
        let (url, _log, _server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
        let engine = engine_for(&dir, |cfg| cfg.auto_extract_zip = true);
        let gate = Arc::new(PostProcessingGate::default());
        *engine.post_extract_gate.lock().expect("gate") = Some(Arc::clone(&gate));
        engine
            .add_download(AddDownloadRequest {
                url,
                filename: Some("bundle.zip".to_string()),
                expected_sha256: Some(digest),
                ..Default::default()
            })
            .expect("add");
        tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("extraction outcome persisted");

        let persisted = PersistedState::load_from(&dir.join("state.toml"));
        assert_eq!(persisted.post_processing.len(), 1);
        assert!(
            persisted.items[0].post_extract_done,
            "post_extract_done must be persisted before completion"
        );
        assert_eq!(persisted.items[0].sha256_verified, Some(true));
        assert!(dir.join("bundle").join("inner.txt").is_file());

        // Simulate a crash right here: the next start sees the completed work in the persisted
        // snapshot and must drop the pending entry without extracting a second folder.
        let restarted = restart(&dir, persisted);
        assert_eq!(restarted.resume_interrupted_post_processing(), 0);
        restarted.flush_state().expect("flush restarted state");
        let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
        assert!(
            saved.post_processing.is_empty(),
            "finished post-processing must not stay pending"
        );
        assert_eq!(saved.items[0].status, DownloadStatus::Completed);
        assert!(
            !dir.join("bundle (1)").exists(),
            "restart must not create a duplicate extraction folder"
        );

        gate.release.notify_one();
        tokio::task::yield_now().await;
        drop(restarted);
        drop(engine);
        let _ = fs::remove_dir_all(&dir);
    }

    // RB-16: giving up on interrupted post-processing must be visible on the row (hash/
    // extraction were requested but abandoned), not just in the log.
    #[tokio::test]
    async fn post_processing_give_up_marks_the_abandoned_steps_on_the_row() {
        let (dir, held, _body) = interrupted_in_post_processing("resume_limit_visible", true).await;
        let mut persisted = PersistedState::load_from(&dir.join("state.toml"));
        assert_eq!(persisted.post_processing.len(), 1);
        persisted.post_processing[0].resumes = MAX_POST_PROCESSING_RESUMES;

        let engine = restart(&dir, persisted);
        assert_eq!(engine.resume_interrupted_post_processing(), 1);
        let snap = engine.snapshot();
        let row = &snap.items[0];
        assert_eq!(row.status, DownloadStatus::Completed);
        assert!(row.expected_sha256.is_some());
        assert!(
            row.sha256_error
                .as_deref()
                .is_some_and(|error| error.contains("repeated interruptions")),
            "hash give-up must be visible on the row: {:?}",
            row.sha256_error
        );
        assert!(
            row.extract_error
                .as_deref()
                .is_some_and(|error| error.contains("repeated interruptions")),
            "extraction give-up must be visible on the row: {:?}",
            row.extract_error
        );

        engine.flush_state().expect("flush");
        let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
        assert!(saved.items[0].sha256_error.is_some());
        assert!(saved.items[0].extract_error.is_some());
        assert!(saved.post_processing.is_empty());
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    // Smoke runs and instances without IPC share the state file with the real app: merely
    // starting an engine must not start work, and saving its state must not lose the entry.
    #[tokio::test]
    async fn an_engine_that_is_not_asked_to_resume_keeps_the_pending_work() {
        let (dir, held, _body) = interrupted_in_post_processing("resume_deferred", false).await;
        let persisted = PersistedState::load_from(&dir.join("state.toml"));

        let engine = restart(&dir, persisted);
        assert_eq!(engine.snapshot().active_count, 0);
        engine.flush_state().expect("flush");
        let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
        assert_eq!(saved.post_processing.len(), 1);
        assert_eq!(saved.post_processing[0].resumes, 0);
        assert!(!dir.join("bundle").exists());
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    // A download folder that is not mounted at startup must not lose the pending verification:
    // the entry stays while the row exists, so a later start can still finish it.
    #[tokio::test]
    async fn post_processing_waits_when_the_target_file_is_missing() {
        let (dir, held, _body) = interrupted_in_post_processing("resume_missing", false).await;
        let persisted = PersistedState::load_from(&dir.join("state.toml"));
        assert_eq!(persisted.post_processing.len(), 1);
        let target = persisted.items[0].target_path.clone();
        fs::remove_file(&target).expect("remove target");

        let engine = restart(&dir, persisted);
        assert_eq!(engine.resume_interrupted_post_processing(), 0);
        let snap = engine.snapshot();
        assert_eq!(snap.active_count, 0, "a missing file must not start work");
        assert_eq!(snap.items[0].status, DownloadStatus::Completed);
        engine.flush_state().expect("flush");
        let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
        assert_eq!(
            saved.post_processing.len(),
            1,
            "the pending entry must survive a missing target"
        );
        assert_eq!(saved.post_processing[0].resumes, 0);
        assert!(!dir.join("bundle").exists());
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    // The limit only holds if the attempt is on disk before the work starts, and it must count
    // crashes, not the user quitting.
    #[tokio::test]
    async fn a_resume_attempt_is_saved_before_the_work_and_forgiven_on_an_orderly_quit() {
        let (dir, held, _body) = interrupted_in_post_processing("resume_count", false).await;
        let persisted = PersistedState::load_from(&dir.join("state.toml"));
        let engine = restart(&dir, persisted);
        let gate = Arc::new(PostProcessingGate::default());
        *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
        let state_file = dir.join("state-restarted.toml");

        engine.resume_interrupted_post_processing();
        assert_eq!(
            PersistedState::load_from(&state_file).post_processing[0].resumes,
            1
        );
        tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("resumed work reached");

        engine.forgive_interrupted_post_processing();
        engine.flush_state().expect("flush");
        assert_eq!(
            PersistedState::load_from(&state_file).post_processing[0].resumes,
            0
        );
        drop(held);
        let _ = fs::remove_dir_all(&dir);
    }

    // Work that finishes while the app is quitting must be recorded, not repeated next start.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_quit_waits_for_post_processing_that_is_about_to_end() {
        let (dir, engine, _body) = interrupted_in_post_processing("quit_grace", false).await;
        let gate = engine
            .post_processing_gate
            .lock()
            .expect("gate")
            .clone()
            .expect("held");
        let waiter = {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_post_processing(Duration::from_secs(20))
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !waiter.is_finished(),
            "the quit must wait while the work runs"
        );

        gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("returns as soon as the work ends")
            .expect("waiter");
        engine.flush_state().expect("flush");
        let saved = PersistedState::load_from(&dir.join("state.toml"));
        assert!(
            saved.post_processing.is_empty(),
            "nothing is left to repeat"
        );
        assert_eq!(saved.items[0].status, DownloadStatus::Completed);
        let _ = fs::remove_dir_all(&dir);
    }

    // Removing a `Finalizing` row takes it out of `items`, but its task keeps hashing and
    // extracting. The engine must still report running work, or a queued sleep/shutdown fires
    // in the middle of the write.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_removed_finalizing_row_still_counts_as_running_work() {
        let (dir, engine, _body) =
            interrupted_in_post_processing("finalizing_removed", false).await;
        let gate = engine
            .post_processing_gate
            .lock()
            .expect("gate")
            .clone()
            .expect("held");
        let id = engine.snapshot().items[0].id;

        engine.cancel_remove(id, false);
        engine.publish_snapshot();
        let snap = engine.snapshot();
        assert!(!snap.items.iter().any(|item| item.id == id), "row is gone");
        assert_eq!(snap.active_count, 0, "no row claims to be active");
        assert_eq!(
            snap.running_tasks, 1,
            "the post-processing is still running"
        );

        gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), async {
            while engine.snapshot().running_tasks > 0 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the task ends");
        let _ = fs::remove_dir_all(&dir);
    }

    // A `Finalizing` row counts as active by its status alone.
    #[tokio::test]
    async fn finalizing_row_counts_as_active_and_survives_clear_completed() {
        let dir = fresh_dir("finalizing_row");
        let engine = engine_for(&dir, |_| {});
        let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        let id = add_url(&engine, &url);
        if let Ok(mut guard) = engine.state.lock() {
            Arc::make_mut(&mut Arc::make_mut(&mut guard.items)[0]).status =
                DownloadStatus::Finalizing;
        }
        engine.publish_snapshot();

        let snap = engine.snapshot();
        assert_eq!(snap.active_count, 1);
        assert!(!snap.has_completed);
        engine.clear_completed();
        assert!(engine.snapshot().items.iter().any(|i| i.id == id));

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // On quit, `pause_all` stops an active transfer; `wait_for_active_tasks` must wait until it
    // flushed its `.leanget.meta` resume metadata. A task already in post-processing is not
    // cancelled and is allowed to finish within the same deadline.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_all_and_wait_for_active_tasks_flushes_a_transfer_and_lets_finalizing_finish() {
        let dir = fresh_dir("quit_flush");
        let body = payload(512 * 1024);
        let (url, slow_server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(50),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let running =
            wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;

        engine.pause_all();
        {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_active_tasks(Duration::from_secs(10))
            })
            .await
            .expect("waiter");
        }

        let paused = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .cloned()
            .expect("row survives a pause");
        assert!(
            matches!(paused.status, DownloadStatus::Paused),
            "{:?}",
            paused.status
        );
        assert!(
            load_part_meta(&running.meta_path).is_some(),
            "the paused transfer must leave resume metadata behind"
        );
        engine.flush_state().expect("flush state");
        let saved = PersistedState::load_from(&dir.join("state.toml"));
        assert!(
            matches!(saved.items[0].status, DownloadStatus::Paused),
            "{:?}",
            saved.items[0].status
        );

        // Phase 1 flushed through the shutdown path, which latches
        // `final_flush_done`; phase 2 reuses this engine, so unlatch it.
        engine.final_flush_done.store(false, Ordering::SeqCst);

        // Phase 2: a finished file in post-processing must finish instead of being aborted.
        slow_server.abort();
        let finished = payload(4096);
        let (fast_url, _log, fast_server) =
            spawn_script_server(ranged_handler(finished.clone(), "")).await;
        let gate = Arc::new(PostProcessingGate::default());
        *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
        let id2 = engine
            .add_download(AddDownloadRequest {
                url: fast_url,
                filename: Some("finishing.bin".to_string()),
                ..Default::default()
            })
            .expect("add second");
        tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
            .await
            .expect("post-processing reached");

        engine.pause_all();
        let waiter = {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_active_tasks(Duration::from_secs(20))
            })
        };
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!waiter.is_finished(), "post-processing is still running");

        gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("returns when post-processing ends")
            .expect("waiter");
        let done = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id2)
            .cloned()
            .expect("second row");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert_eq!(fs::read(&done.target_path).expect("target"), finished);

        fast_server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // LG-001 (external review 2026-12-06): Pause All — including the quit path in
    // `main.rs`, which calls `pause_all()` + `wait_for_active_tasks` — must never abort a
    // download that is already post-processing. The earlier quit test ran without an expected
    // hash and without auto-extract, so it could not see the hash/extract steps being skipped.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn pause_all_does_not_abort_finalizing_hash_and_extract() {
        let (dir, engine, body) =
            interrupted_in_post_processing("pause_finalizing_zip", true).await;
        let gate = engine
            .post_processing_gate
            .lock()
            .expect("gate")
            .clone()
            .expect("held");
        let id = engine.snapshot().items[0].id;
        assert_eq!(
            engine.snapshot().items[0].status,
            DownloadStatus::Finalizing
        );

        engine.pause_all();
        let waiter = {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_active_tasks(Duration::from_secs(20))
            })
        };
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            !waiter.is_finished(),
            "pause_all must not abort finalizing post-processing"
        );

        gate.release.notify_one();
        tokio::time::timeout(Duration::from_secs(10), waiter)
            .await
            .expect("waiter returns")
            .expect("waiter");

        let done = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .cloned()
            .expect("row survives");
        assert_eq!(done.status, DownloadStatus::Completed);
        assert_eq!(
            done.sha256_verified,
            Some(true),
            "the expected SHA-256 must still be verified after pause_all"
        );
        assert_eq!(
            fs::read(dir.join("bundle").join("inner.txt")).expect("extracted entry"),
            b"inner payload",
            "auto-extract must still run after pause_all"
        );
        assert_eq!(fs::read(&done.target_path).expect("archive"), body);
        drop(engine);
        let _ = fs::remove_dir_all(&dir);
    }

    // LG-005 (engine half): the explicit Finalizing cancel aborts hash/extract
    // cooperatively; the finished file stays and the row completes without them.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancel_post_processing_aborts_hash_and_extract_but_keeps_the_file() {
        let (dir, engine, body) = interrupted_in_post_processing("cancel_post", true).await;
        let gate = engine
            .post_processing_gate
            .lock()
            .expect("gate")
            .clone()
            .expect("held");
        let id = engine.snapshot().items[0].id;

        engine.cancel_post_processing(id);
        gate.release.notify_one();
        {
            let engine = Arc::clone(&engine);
            tokio::task::spawn_blocking(move || {
                engine.wait_for_active_tasks(Duration::from_secs(10))
            })
            .await
            .expect("waiter");
        }

        let done = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .cloned()
            .expect("row completes");
        assert_eq!(done.status, DownloadStatus::Completed);
        assert_eq!(done.sha256_verified, None, "hashing was cancelled");
        assert!(
            !dir.join("bundle").join("inner.txt").exists(),
            "extraction must not run after an explicit cancel"
        );
        assert_eq!(fs::read(&done.target_path).expect("archive"), body);
        drop(engine);
        let _ = fs::remove_dir_all(&dir);
    }
}

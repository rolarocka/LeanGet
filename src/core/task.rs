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
    deduplicate_path_avoiding, meta_path_for, ntfs_casefold_key, part_path_for, resolve_filename,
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
                // Recycle-only, identity-bound, honest on failure (the row
                // is already gone, so the diag log is the surface).
                let target = item.target_path.clone();
                let identity = crate::io::atomic_fs::path_identity_no_reparse(&target);
                let outcome = tokio::task::spawn_blocking(move || {
                    let identity = identity.ok_or_else(|| {
                        "the finished file could not be identified (missing or a link)".to_string()
                    })?;
                    crate::io::win32_shell::recycle_file_with_identity(&target, Some(identity))
                        .map_err(|err| err.to_string())
                })
                .await;
                match outcome {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => crate::io::diag::note(&format!(
                        "finished-file recycle failed for {}: {}; file kept",
                        item.target_path.display(),
                        redact_log_text(&err)
                    )),
                    Err(err) => crate::io::diag::note(&format!(
                        "finished-file recycle task failed for {}: {}; file kept",
                        item.target_path.display(),
                        redact_log_text(&err.to_string())
                    )),
                }
            }
        }

        // Publish the terminal status before awaiting the state persist:
        // the persist job queues on the blocking pool behind other saves
        // (and the save lock), and waiters/UI must not see a finished
        // download as still running until that write lands. The ticker
        // already publishes the same in-memory status, so this ordering
        // changes no crash semantics; the persist still runs before the
        // next queued download is scheduled.
        self.publish_snapshot();
        self.persist_state_off_runtime().await;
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
                            .map(|i| ntfs_casefold_key(&i.target_path.to_string_lossy()))
                            .collect(),
                        Err(_) => break None,
                    };
                    let candidate = deduplicate_path_avoiding(&parent, &sanitized, &reserved);
                    let candidate_key = ntfs_casefold_key(&candidate.to_string_lossy());
                    // `None` = a concurrent rename claimed the candidate
                    // first; retry with a fresh reservation snapshot.
                    let committed = match self.state.lock() {
                        Ok(mut guard) => {
                            let conflict = guard.items.iter().any(|i| {
                                i.id != item.id
                                    && ntfs_casefold_key(&i.target_path.to_string_lossy())
                                        == candidate_key
                            });
                            if conflict {
                                None
                            } else {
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
                                Some(Some(candidate))
                            }
                        }
                        Err(_) => Some(None),
                    };
                    match committed {
                        Some(result) => break result,
                        // Yield instead of tight-spinning on disk probes +
                        // the state lock: with several concurrent renames
                        // the spinners would starve the very tasks (and
                        // the mock/real server tasks) that must progress
                        // for a candidate to settle.
                        None => tokio::task::yield_now().await,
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
                    // Sidecars under the previous name are NOT deleted:
                    // this branch runs precisely when no valid meta proved
                    // them ours (`existing_meta` is None), so they may be
                    // another download's or a foreign file that merely
                    // matches the name. Keeping them costs a dedup slot;
                    // deleting them could destroy foreign partial data.
                    let _ = (previous_part_path, previous_meta_path);
                }
            }
        }

        // Fresh start with sidecars that no valid meta proved ours: they
        // may belong to another download (stale batch snapshot, external
        // plant, corrupt own meta). Never delete them to adopt the name —
        // deduplicate this row to the next free name instead, exactly like
        // intake would have had the sidecars been visible then.
        if existing_meta.is_none() {
            let part_probe = item.part_path.clone();
            let meta_probe = item.meta_path.clone();
            let sidecars_exist = tokio::task::spawn_blocking(move || {
                part_probe.symlink_metadata().is_ok() || meta_probe.symlink_metadata().is_ok()
            })
            .await
            .unwrap_or(true);
            if sidecars_exist && let Some(parent) = item.target_path.parent().map(Path::to_path_buf)
            {
                crate::io::diag::note(&format!(
                    "sidecar files already exist for download {:?} without resume metadata proving ownership; keeping them and deduplicating to a new name instead of deleting foreign partial data",
                    item.id
                ));
                loop {
                    let reserved: HashSet<String> = match self.state.lock() {
                        Ok(guard) => guard
                            .items
                            .iter()
                            .filter(|i| i.id != item.id)
                            .map(|i| ntfs_casefold_key(&i.target_path.to_string_lossy()))
                            .collect(),
                        Err(_) => break,
                    };
                    let candidate = deduplicate_path_avoiding(&parent, &item.filename, &reserved);
                    if candidate == item.target_path {
                        break;
                    }
                    let candidate_key = ntfs_casefold_key(&candidate.to_string_lossy());
                    // `None` = a concurrent rename claimed the candidate
                    // first; retry with a fresh reservation snapshot.
                    let committed = match self.state.lock() {
                        Ok(mut guard) => {
                            let conflict = guard.items.iter().any(|i| {
                                i.id != item.id
                                    && ntfs_casefold_key(&i.target_path.to_string_lossy())
                                        == candidate_key
                            });
                            if conflict {
                                None
                            } else {
                                item.filename = candidate
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| item.filename.clone());
                                item.part_path = part_path_for(&candidate);
                                item.meta_path = meta_path_for(&candidate);
                                item.target_path = candidate;
                                if let Some(entry) = guard.item_mut(item.id) {
                                    entry.filename = item.filename.clone();
                                    entry.part_path = item.part_path.clone();
                                    entry.meta_path = item.meta_path.clone();
                                    entry.target_path = item.target_path.clone();
                                }
                                guard.bump_content_revision();
                                Some(())
                            }
                        }
                        Err(_) => Some(()),
                    };
                    match committed {
                        Some(()) => break,
                        // Yield instead of tight-spinning (see the
                        // Content-Disposition rename loop above).
                        None => tokio::task::yield_now().await,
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
                    integrity: None,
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
        // Capture the target directory's identity now that it exists: a
        // rename/delete/junction-swap of the folder mid-transfer must be
        // detected at meta-save/finalize time instead of splitting .part
        // (open handle, renamed folder) from .meta/target (recreated path).
        let expected_dir = {
            let parent = item
                .target_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
                .map(Path::to_path_buf)
                .unwrap_or_else(|| PathBuf::from("."));
            let captured =
                tokio::task::spawn_blocking(move || crate::io::win32_file::dir_identity(&parent))
                    .await;
            require_expected_dir(captured)?
        };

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
                        expected_dir,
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
                            item.downloaded_bytes =
                                meta.segments.iter().map(|s| s.downloaded).sum();
                            self.sync_item_metadata(item);
                            if !save_part_meta_async(item.meta_path.clone(), &meta).await {
                                return Err(TaskAbort::Failed(
                                    "failed to write resume metadata (.leanget.meta); partial data kept"
                                        .to_string(),
                                ));
                            }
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
                    // Do not delete .part/.meta up front: the single-stream
                    // writer truncates/removes them only after the response
                    // passes its checks, so a failed restart keeps the
                    // partial data instead of leaving nothing.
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
                Err(RangedOutcome::RestartSingleStream {
                    final_url,
                    had_progress,
                }) => {
                    // Copy the stop reason out of the watch guard: holding
                    // the `Ref` temporary across awaits makes the task
                    // future non-Send.
                    let stop_reason = *cancel_rx.borrow();
                    match stop_reason {
                        StopReason::Pause => {
                            // A pause never deletes resumable data, even
                            // when a restart was pending: persist the meta
                            // snapshot and keep .part/.meta.
                            item.downloaded_bytes =
                                meta.segments.iter().map(|s| s.downloaded).sum();
                            live_bytes.store(item.downloaded_bytes, Ordering::Relaxed);
                            self.sync_item_metadata(item);
                            if !save_part_meta_async(item.meta_path.clone(), &meta).await {
                                return Err(TaskAbort::Failed(
                                    "failed to write resume metadata (.leanget.meta); partial data kept"
                                        .to_string(),
                                ));
                            }
                            return Err(TaskAbort::Paused);
                        }
                        StopReason::CancelRemove => return Err(TaskAbort::Removed),
                        StopReason::Running | StopReason::CancelPostProcessing => {}
                    }
                    if had_progress {
                        // The file changed under a resumable download.
                        // Discarding the partial data for a rangeless
                        // retry that may itself fail (403, expired link)
                        // would leave nothing; keep .part/.meta and fail
                        // loudly so the user can relink or restart
                        // deliberately.
                        item.downloaded_bytes = meta.segments.iter().map(|s| s.downloaded).sum();
                        self.sync_item_metadata(item);
                        if !save_part_meta_async(item.meta_path.clone(), &meta).await {
                            return Err(TaskAbort::Failed(
                                "failed to write resume metadata (.leanget.meta); partial data kept"
                                    .to_string(),
                            ));
                        }
                        return Err(TaskAbort::Failed(
                            "server file changed while resuming; partial data kept".to_string(),
                        ));
                    }
                    // Fresh start, no saved progress: retry once as a
                    // rangeless GET. .part/.meta are not deleted up front;
                    // the single-stream writer truncates/removes them only
                    // after a successful response, so a 403 keeps them.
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
                        item.downloaded_bytes = meta.segments.iter().map(|s| s.downloaded).sum();
                        if !save_part_meta_async(item.meta_path.clone(), &meta).await
                            && matches!(abort, TaskAbort::Paused)
                        {
                            // A pause that could not persist its resume
                            // snapshot must not look resumable.
                            return Err(TaskAbort::Failed(
                                "failed to write resume metadata (.leanget.meta); partial data kept"
                                    .to_string(),
                            ));
                        }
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
                expected_dir,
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
        // Meta is removed by the single-stream writer only after a
        // successful response passes its checks: a 403/429 here must not
        // destroy the resume state of the partial data still on disk.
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
                            // Neither Running nor CancelPostProcessing stops
                            // a transfer; keep waiting out the retry delay.
                            StopReason::Running | StopReason::CancelPostProcessing => continue,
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

        // Crash-intent resume: extraction finished in an earlier run and
        // the recycle was persisted as pending but never completed. Run
        // only the recycle now (never re-extract). A missing file means
        // the recycle landed before the crash; a size change means the
        // bytes are no longer the extracted archive — keep and report.
        if item.recycle_pending && item.post_extract_done {
            if gate_cancelled() {
                return false;
            }
            let archive_path = item.target_path.clone();
            let still_enabled = self
                .state
                .lock()
                .map(|g| g.recycle_archive_after_extract)
                .unwrap_or(false);
            if explicit_cancel() || !still_enabled {
                item.recycle_pending = false;
                self.sync_item_metadata(item);
                self.persist_state_off_runtime().await;
                crate::io::diag::note(&format!(
                    "pending recycle dropped for {}: {}; archive kept",
                    archive_path.display(),
                    if explicit_cancel() {
                        "cancelled"
                    } else {
                        "disabled in settings"
                    }
                ));
                return true;
            }
            match archive_path.symlink_metadata() {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                    item.recycle_pending = false;
                    item.recycle_error = None;
                    self.sync_item_metadata(item);
                    self.persist_state_off_runtime().await;
                    return true;
                }
                Ok(meta) if item.downloaded_bytes > 0 && meta.len() != item.downloaded_bytes => {
                    item.recycle_pending = false;
                    item.recycle_error = Some(
                        "recycle after extract skipped: the archive changed size since extraction; keeping it"
                            .to_string(),
                    );
                    self.sync_item_metadata(item);
                    self.persist_state_off_runtime().await;
                    return true;
                }
                _ => {}
            }
            let identity = crate::io::atomic_fs::path_identity_no_reparse(&archive_path);
            let recycle_path = archive_path.clone();
            let outcome = tokio::task::spawn_blocking(move || {
                win32_shell::recycle_file_with_identity(&recycle_path, identity)
            })
            .await;
            item.recycle_pending = false;
            item.recycle_error = match outcome {
                Ok(Ok(())) => None,
                Ok(Err(err)) => Some(format!(
                    "recycle after extract failed: {}",
                    redact_log_text(&err.to_string())
                )),
                Err(err) => Some(format!(
                    "recycle after extract failed: {}",
                    redact_log_text(&err.to_string())
                )),
            };
            if let Some(message) = &item.recycle_error {
                crate::io::diag::note(&format!("{message} ({})", archive_path.display()));
            }
            self.sync_item_metadata(item);
            self.persist_state_off_runtime().await;
            return true;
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
            // Preserve a download-level MOTW warning across extraction: a
            // clean extraction must not silently clear it.
            let prior_motw_warning = item
                .extract_error
                .take()
                .filter(|msg| msg.starts_with("Mark-of-the-Web could not be applied"));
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
            if let Ok(Ok(outcome)) = &outcome
                && outcome.extracted
            {
                item.extracted_dir = outcome.dest_root.clone();
                item.extracted_dir_identity = outcome.dest_identity.map(|(a, b, c)| [a, b, c]);
            }
            let recycle_after_extract = matches!(
                &outcome,
                Ok(Ok(outcome))
                    if outcome.extracted
                        && outcome.skipped_entries == 0
                        && outcome.motw_failures == 0
                        && recycle_archive
                        && !was_cancelled
                        && !is_cancelled()
            );
            match outcome {
                Ok(Ok(outcome))
                    if outcome.extracted
                        && (outcome.skipped_entries > 0 || outcome.motw_failures > 0) =>
                {
                    let mut message = skipped_entries_message(outcome.skipped_entries);
                    if outcome.motw_failures > 0 {
                        if outcome.skipped_entries > 0 {
                            message.push_str("; ");
                        } else {
                            message.clear();
                        }
                        message.push_str(&format!(
                            "Mark-of-the-Web could not be applied to {} extracted file(s)",
                            outcome.motw_failures
                        ));
                    }
                    item.extract_error = Some(message.clone());
                    crate::io::diag::note(&format!(
                        "auto-extract incomplete for {}: {message}",
                        archive_path.display()
                    ));
                }
                Ok(Ok(_)) => {
                    if let Some(warning) = prior_motw_warning {
                        item.extract_error = Some(warning);
                    }
                }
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
            // Settings race: the toggle may have been switched off while
            // extraction ran. The fresh value at recycle time wins, not the
            // snapshot from post-processing start.
            let recycle_still_enabled = self
                .state
                .lock()
                .map(|g| g.recycle_archive_after_extract)
                .unwrap_or(false);
            if recycle_after_extract && !recycle_still_enabled {
                crate::io::diag::note(&format!(
                    "recycle after extract skipped for {}: disabled in settings before recycle; archive kept",
                    archive_path.display()
                ));
            } else if recycle_after_extract && is_cancelled() {
                crate::io::diag::note(&format!(
                    "recycle after extract skipped for {}: cancelled before recycle; archive kept",
                    archive_path.display()
                ));
            } else if recycle_after_extract {
                // Crash intent first: persist `recycle_pending` before the
                // shell runs, so a crash during/before the recycle resumes
                // it next start instead of silently keeping the archive.
                // Identity is captured now and re-verified by the sink at
                // delete time, so a swapped file is never recycled.
                let identity = crate::io::atomic_fs::path_identity_no_reparse(&archive_path);
                item.recycle_pending = true;
                item.recycle_error = None;
                self.sync_item_metadata(item);
                self.persist_state_off_runtime().await;
                if explicit_cancel() {
                    item.recycle_pending = false;
                    self.sync_item_metadata(item);
                    self.persist_state_off_runtime().await;
                    crate::io::diag::note(&format!(
                        "recycle after extract cancelled for {}; archive kept",
                        archive_path.display()
                    ));
                } else if gate_cancelled() {
                    // Keep the persisted intent: the next start resumes it.
                    return false;
                } else {
                    let recycle_path = archive_path.clone();
                    let outcome = tokio::task::spawn_blocking(move || {
                        win32_shell::recycle_file_with_identity(&recycle_path, identity)
                    })
                    .await;
                    item.recycle_pending = false;
                    match outcome {
                        Ok(Ok(())) => {
                            item.recycle_error = None;
                        }
                        Ok(Err(err)) => {
                            let message = format!(
                                "recycle after extract failed: {}",
                                redact_log_text(&err.to_string())
                            );
                            crate::io::diag::note(&format!(
                                "{message} ({})",
                                archive_path.display()
                            ));
                            item.recycle_error = Some(message);
                        }
                        Err(err) => {
                            let message = format!(
                                "recycle after extract failed: {}",
                                redact_log_text(&err.to_string())
                            );
                            crate::io::diag::note(&format!(
                                "{message} ({})",
                                archive_path.display()
                            ));
                            item.recycle_error = Some(message);
                        }
                    }
                    self.sync_item_metadata(item);
                    self.persist_state_off_runtime().await;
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

    /// Marker body binding the placeholder to one download row and file object.
    /// The file identity includes creation time to guard against file-ID reuse.
    pub(in crate::core) fn claim_marker_body(
        item: &DownloadItem,
        placeholder_identity: Option<crate::io::win32_file::FileObjectIdentity>,
    ) -> String {
        let identity = placeholder_identity
            .map(|(volume, high, low, created)| {
                format!("{volume:08x}:{high:08x}:{low:08x}:{created:016x}")
            })
            .unwrap_or_else(|| "unknown".to_string());
        format!(
            "{CLAIM_MARKER_MAGIC}\nid={}\nname={}\npid={}\nfile_identity={identity}\n",
            item.id.0,
            item.filename,
            std::process::id()
        )
    }

    /// True when `marker` carries LeanGet's magic and names exactly this
    /// row/target, so its 0-byte sibling is our crash placeholder.
    /// Removes a row's marker only after validating and deleting the same
    /// opened object from its anchored target directory.
    pub(in crate::core) fn remove_claim_marker_if_matches(
        marker: &Path,
        item: &DownloadItem,
    ) -> bool {
        let parent = marker
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let Ok(anchor) = crate::io::win32_file::open_dir_anchor(parent) else {
            return false;
        };
        let Some(marker_file) = open_claim_marker_if_matches(marker, item, &anchor) else {
            return false;
        };
        atomic_fs::delete_file_via_handle(&marker_file)
    }

    pub(in crate::core) fn sync_item_metadata(&self, item: &DownloadItem) {
        if let Ok(mut guard) = self.state.lock() {
            let mut content_changed = false;
            if let Some(entry) = guard.item_mut(item.id) {
                // Funnel for every local-clone status/filename change (task start,
                // finalizing, claim rename, post-processing): bump only when the
                // RowIndexMap inputs actually change, so progress-only syncs keep
                // the UI cache valid.
                // Monotonic merge (stale-clone generation guard): the
                // task-local clone may predate a duplicate-merge, claim
                // persist or post-processing verdict that already landed
                // on the row. Settled facts never regress through a sync:
                // a known total, a hash verdict/error, an extract outcome
                // and Finalizing/Completed status are only ever refined,
                // never erased by an older clone.
                let status_regresses = (matches!(entry.status, DownloadStatus::Completed)
                    && matches!(
                        item.status,
                        DownloadStatus::Queued
                            | DownloadStatus::Probing
                            | DownloadStatus::Downloading
                            | DownloadStatus::Paused
                            | DownloadStatus::Finalizing
                    ))
                    || (matches!(entry.status, DownloadStatus::Finalizing)
                        && matches!(
                            item.status,
                            DownloadStatus::Queued
                                | DownloadStatus::Probing
                                | DownloadStatus::Downloading
                                | DownloadStatus::Paused
                        ));
                content_changed = (!status_regresses && entry.status != item.status)
                    || entry.filename != item.filename;
                entry.filename = item.filename.clone();
                entry.target_path = item.target_path.clone();
                entry.part_path = item.part_path.clone();
                entry.meta_path = item.meta_path.clone();
                if item.total_bytes.is_some() || entry.total_bytes.is_none() {
                    entry.total_bytes = item.total_bytes;
                }
                entry.supports_ranges = item.supports_ranges;
                if item.etag.is_some() || entry.etag.is_none() {
                    entry.etag = item.etag.clone();
                }
                if item.last_modified.is_some() || entry.last_modified.is_none() {
                    entry.last_modified = item.last_modified.clone();
                }
                if !status_regresses {
                    entry.status = item.status.clone();
                }
                // Progress may legitimately reset (single-stream restart),
                // so downloaded_bytes is not monotonic.
                entry.downloaded_bytes = item.downloaded_bytes;
                entry.post_phase = item.post_phase;
                entry.post_started_unix = item.post_started_unix;
                if item.sha256_verified.is_some() || entry.sha256_verified.is_none() {
                    entry.sha256_verified = item.sha256_verified;
                }
                if item.sha256_error.is_some() || entry.sha256_error.is_none() {
                    entry.sha256_error = item.sha256_error.clone();
                }
                if item.extract_error.is_some() || entry.extract_error.is_none() {
                    entry.extract_error = item.extract_error.clone();
                }
                entry.post_extract_done |= item.post_extract_done;
                if item.extracted_dir.is_some() || entry.extracted_dir.is_none() {
                    entry.extracted_dir = item.extracted_dir.clone();
                    entry.extracted_dir_identity = item.extracted_dir_identity;
                }
                entry.recycle_pending = item.recycle_pending;
                entry.recycle_error = item.recycle_error.clone();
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

const CLAIM_MARKER_MAGIC: &str = "leanget-claim-v2";
const LEGACY_CLAIM_MARKER_MAGIC: &str = "leanget-claim-v1";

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
    // Downloads also land in category/site-rule subfolders, so the sweep
    // recurses (bounded depth + total entries, reparse directories never
    // entered) instead of only scanning the top level and leaving stale
    // claim markers in subfolders forever.
    const MAX_SWEEP_DEPTH: usize = 4;
    let now = SystemTime::now();
    let mut budget = MAX_SWEEP_ENTRIES;
    let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    while let Some((current, depth)) = stack.pop() {
        let Ok(anchor) = crate::io::win32_file::open_dir_anchor(&current) else {
            continue;
        };
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            if budget == 0 {
                return;
            }
            budget -= 1;
            let entry_path = entry.path();
            let is_dir = entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false);
            if is_dir {
                if depth < MAX_SWEEP_DEPTH && !is_reparse_or_symlink(&entry_path) {
                    stack.push((entry_path, depth + 1));
                }
                continue;
            }
            let file_name = entry.file_name();
            let file_name = file_name.to_string_lossy();
            if !file_name.ends_with(".leanget.claim") {
                continue;
            }
            let Some((marker_file, marker_contents)) =
                open_claim_marker_with_magic(&entry_path, &anchor)
            else {
                continue;
            };
            let is_stale = marker_file
                .metadata()
                .and_then(|meta| meta.modified())
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= STALE_DOWNLOAD_ARTIFACT_AGE);
            if is_stale {
                // A stale marker may release its sibling only when it carries
                // the identity of the exact placeholder object. Legacy v1
                // markers have no such identity: remove the marker, but leave
                // the empty sibling untouched rather than guessing by name.
                if let Some(placeholder_identity) =
                    claim_marker_placeholder_identity(&marker_contents)
                    && let Some(target_name) = file_name.strip_suffix(".leanget.claim")
                {
                    let target = entry_path.with_file_name(target_name);
                    if let Ok(target_file) = atomic_fs::open_delete_no_reparse(&target)
                        && handle_directly_inside(&target_file, &anchor)
                        && atomic_fs::handle_file_attributes(&target_file)
                            .is_ok_and(|attrs| attrs & 0x0000_0400 == 0)
                        && target_file
                            .metadata()
                            .is_ok_and(|meta| meta.is_file() && meta.len() == 0)
                        && crate::io::win32_file::file_object_identity_of(&target_file)
                            .is_ok_and(|identity| identity == placeholder_identity)
                    {
                        atomic_fs::delete_file_via_handle(&target_file);
                    }
                }
                atomic_fs::delete_file_via_handle(&marker_file);
            }
        }
    }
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
    sha256_error: Option<&str>,
) -> bool {
    // A recorded hash error blocks even alongside a stale `Some(true)`
    // verdict (inconsistent persisted state must fail closed, not extract).
    expected_sha256.is_none() || (sha256_verified == Some(true) && sha256_error.is_none())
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

fn claim_marker_contents_match(raw: &[u8], item: &DownloadItem) -> bool {
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let mut lines = text.lines();
    lines.next() == Some(CLAIM_MARKER_MAGIC)
        && lines.any(|line| line == format!("id={}", item.id.0))
        && text
            .lines()
            .any(|line| line == format!("name={}", item.filename))
}

fn claim_marker_placeholder_identity(
    raw: &[u8],
) -> Option<crate::io::win32_file::FileObjectIdentity> {
    let text = std::str::from_utf8(raw).ok()?;
    if text.lines().next() != Some(CLAIM_MARKER_MAGIC) {
        return None;
    }
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix("file_identity="))?;
    let mut parts = value.split(':');
    let volume = u32::from_str_radix(parts.next()?, 16).ok()?;
    let high = u32::from_str_radix(parts.next()?, 16).ok()?;
    let low = u32::from_str_radix(parts.next()?, 16).ok()?;
    let created = u64::from_str_radix(parts.next()?, 16).ok()?;
    if parts.next().is_some() || created == 0 {
        return None;
    }
    Some((volume, high, low, created))
}

/// Opens and validates a claim marker through one handle. The caller must
/// delete through this handle too; re-resolving the path after validation
/// would reintroduce a swap window.
fn open_claim_marker_contents(
    marker: &Path,
    anchor: &crate::io::win32_file::DirAnchor,
) -> Option<(File, Vec<u8>)> {
    use std::io::Read as _;

    let mut file = atomic_fs::open_delete_no_reparse(marker).ok()?;
    if !handle_directly_inside(&file, anchor)
        || atomic_fs::handle_file_attributes(&file).ok()? & 0x0000_0400 != 0
    {
        return None;
    }
    let mut raw = Vec::with_capacity(1025);
    (&mut file).take(1025).read_to_end(&mut raw).ok()?;
    if raw.len() > 1024 {
        return None;
    }
    Some((file, raw))
}

fn open_claim_marker_if_matches(
    marker: &Path,
    item: &DownloadItem,
    anchor: &crate::io::win32_file::DirAnchor,
) -> Option<File> {
    let (file, raw) = open_claim_marker_contents(marker, anchor)?;
    claim_marker_contents_match(&raw, item).then_some(file)
}

fn open_claim_marker_with_placeholder_identity(
    marker: &Path,
    item: &DownloadItem,
    anchor: &crate::io::win32_file::DirAnchor,
) -> Option<(File, crate::io::win32_file::FileObjectIdentity)> {
    let (file, raw) = open_claim_marker_contents(marker, anchor)?;
    if !claim_marker_contents_match(&raw, item) {
        return None;
    }
    Some((file, claim_marker_placeholder_identity(&raw)?))
}

fn open_claim_marker_with_magic(
    marker: &Path,
    anchor: &crate::io::win32_file::DirAnchor,
) -> Option<(File, Vec<u8>)> {
    let (file, raw) = open_claim_marker_contents(marker, anchor)?;
    let text = std::str::from_utf8(&raw).ok()?;
    let magic = text.lines().next();
    (magic == Some(CLAIM_MARKER_MAGIC) || magic == Some(LEGACY_CLAIM_MARKER_MAGIC))
        .then_some((file, raw))
}

/// Rollback of a claim: unlink the placeholder and marker only when the
/// marker still proves they are this row's own (magic + id + name) and the
/// placeholder is still the 0-byte regular file claiming created. A foreign
/// file swapped in at either name after the claim is never deleted by name
/// alone; the worst case is a leaked placeholder, not foreign data loss.
fn remove_own_claim(
    item: &DownloadItem,
    placeholder_id: Option<crate::io::win32_file::FileObjectIdentity>,
    anchor: &crate::io::win32_file::DirAnchor,
) {
    let marker = DownloadEngine::claim_marker_for(&item.target_path);
    let Some(marker_file) = open_claim_marker_if_matches(&marker, item, anchor) else {
        return;
    };
    // A zero-byte file at the claimed name is not proof that it is our placeholder.
    // Only the identity captured from create_new may authorize its deletion.
    remove_claim_placeholder(&item.target_path, placeholder_id);
    atomic_fs::delete_file_via_handle(&marker_file);
}

/// Marker-only variant for after the rename published the real target:
/// unlink the marker only when the open file itself proves it is this row's.
fn remove_own_claim_marker(item: &DownloadItem, anchor: &crate::io::win32_file::DirAnchor) {
    let marker = DownloadEngine::claim_marker_for(&item.target_path);
    if let Some(marker_file) = open_claim_marker_if_matches(&marker, item, anchor) {
        atomic_fs::delete_file_via_handle(&marker_file);
    }
}

/// Claims the target, writes the Mark-of-the-Web onto the `.part` file (the stream moves with
/// the rename) and publishes it. The item is returned in every case because claiming may have
/// moved it to another name.
///
/// Identity discipline: the target directory is anchored (held deny-delete)
/// for the whole sequence and must still be the directory captured when the
/// transfer started (`expected_dir`); the `.part` is opened once
/// (no-reparse, write+delete) and that verified handle is marked and
/// renamed, never re-resolved by name; the claim placeholder's file
/// identity is captured at claim time and re-proven before it is deleted
/// to make room, and the publish rename refuses to replace an existing
/// target. An ancestor junction swap, a folder rename/delete, or a
/// placeholder/part swap after the claim therefore fails loudly instead
/// of publishing or deleting a foreign file.
fn require_expected_dir(
    captured: Result<Option<crate::io::win32_file::DirIdentity>, tokio::task::JoinError>,
) -> Result<crate::io::win32_file::DirIdentity, TaskAbort> {
    match captured {
        Ok(Some(identity)) => Ok(identity),
        Ok(None) => Err(TaskAbort::Failed(
            "could not verify target folder identity before starting download".to_string(),
        )),
        Err(err) => Err(TaskAbort::Failed(format!(
            "could not verify target folder identity before starting download: {err}"
        ))),
    }
}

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
    expected_dir: crate::io::win32_file::DirIdentity,
) -> (DownloadItem, Result<(), TaskAbort>) {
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
    // Anchor the target directory before touching anything in it.
    let parent = item
        .target_path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."));
    let anchor = match crate::io::win32_file::open_dir_anchor(&parent) {
        Ok(anchor) => anchor,
        Err(err) => {
            return (
                item,
                Err(TaskAbort::Failed(format!(
                    "target folder is no longer available; partial data kept: {err}"
                ))),
            );
        }
    };
    if expected_dir != anchor.identity() {
        crate::io::diag::note(&format!(
            "target folder for download {:?} changed identity during the transfer (renamed, deleted or junction swapped); refusing to publish into the new folder, partial data kept",
            item.id
        ));
        return (
            item,
            Err(TaskAbort::Failed(
                "target folder changed during the download; partial data kept".to_string(),
            )),
        );
    }
    // Open the .part once, without following a planted link, and verify
    // size + location on the handle. This handle is marked and renamed
    // below, so a later name swap cannot substitute foreign bytes.
    // Transient-lock backoff on the open itself (Defender/indexer holding
    // the .part with no sharing): a gate claimed during the backoff must
    // surface as Paused with .part/.meta intact, exactly like the former
    // rename backoff did.
    let mut open_result = atomic_fs::open_write_delete_no_reparse(&item.part_path);
    for wait_ms in [25u64, 50, 75, 100, 150, 200, 300, 400] {
        match &open_result {
            Ok(_) => break,
            Err(err)
                if matches!(err.raw_os_error(), Some(5) | Some(32))
                    || err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                if aborted() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                if aborted() {
                    break;
                }
                open_result = atomic_fs::open_write_delete_no_reparse(&item.part_path);
            }
            Err(_) => break,
        }
    }
    let part_file = match open_result {
        Ok(file) => file,
        Err(err) => {
            if aborted() {
                return (item, Err(TaskAbort::Paused));
            }
            return (
                item,
                Err(TaskAbort::Failed(format!(
                    "could not open part file before finalizing: {err}"
                ))),
            );
        }
    };
    let part_len = part_file.metadata().map(|meta| meta.len());
    if let Some(total) = item.total_bytes {
        match part_len {
            Ok(len) if len == total => {}
            Ok(_) => {
                if aborted() {
                    return (item, Err(TaskAbort::Paused));
                }
                drop(part_file);
                atomic_fs::remove_file_verified(&item.part_path);
                atomic_fs::remove_file_verified(&item.meta_path);
                return (
                    item,
                    Err(TaskAbort::Failed(
                        "part file size does not match the download; discarding partial data"
                            .to_string(),
                    )),
                );
            }
            Err(err) => {
                return (
                    item,
                    Err(TaskAbort::Failed(format!(
                        "could not inspect part file before finalizing: {err}"
                    ))),
                );
            }
        }
    }
    if !handle_directly_inside(&part_file, &anchor) {
        return (
            item,
            Err(TaskAbort::Failed(
                "part file resolves outside the target folder; refusing to publish it".to_string(),
            )),
        );
    }
    let pre_claim_item = item.clone();
    let (item, placeholder_id) = match claim_final_target_on_disk(state, item.clone(), &anchor) {
        Ok(claimed) => claimed,
        Err(abort) => return (item, Err(abort)),
    };
    crate::io::long_path::note_if_overlong_path(&item.target_path);
    if aborted() || !anchor.still_names(&parent) {
        remove_own_claim(&item, placeholder_id, &anchor);
        return (pre_claim_item, Err(TaskAbort::Paused));
    }
    persist_claimed_target(state, &pre_claim_item, &item, persist_claimed);
    if write_motw
        && let Err(msg) = apply_motw_with_retry(&item.target_path, &item.filename, || {
            atomic_fs::write_zone_identifier_for_file(
                &part_file,
                &item.part_path,
                item.referrer.as_deref(),
                Some(&item.url),
            )
        })
    {
        remove_own_claim(&item, placeholder_id, &anchor);
        return (pre_claim_item, Err(TaskAbort::Failed(msg)));
    }
    if aborted() || !anchor.still_names(&parent) {
        remove_own_claim(&item, placeholder_id, &anchor);
        return (pre_claim_item, Err(TaskAbort::Paused));
    }
    // Re-prove the placeholder is still the exact 0-byte object claiming
    // created, then free the target name. Classic delete + immediate
    // name reuse is unreliable on Windows: while another handle
    // (antivirus/indexer) holds the placeholder, the name stays
    // delete-pending and the publish rename fails with
    // ERROR_INVALID_NAME (123) or lands and vanishes. Primary path is
    // POSIX-semantics delete through the handle: closing it unlinks
    // the name at once, other holders keep only the unnamed object.
    // Fallbacks, in order: rename aside through the handle (frees the
    // name atomically), then classic delete. Release failure is never
    // fatal by itself: identity is proven, and the no-replace publish
    // rename below (with its backoff) is the real gate — a name that
    // is still occupied fails there loudly instead of overwriting.
    // A swapped-in foreign file is never deleted or overwritten.
    let mut placeholder_open = atomic_fs::open_delete_no_reparse(&item.target_path);
    for wait_ms in [25u64, 50, 100, 200] {
        match &placeholder_open {
            Ok(_) => break,
            Err(err)
                if matches!(err.raw_os_error(), Some(5) | Some(32))
                    || err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                if aborted() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(wait_ms));
                placeholder_open = atomic_fs::open_delete_no_reparse(&item.target_path);
            }
            Err(_) => break,
        }
    }
    match placeholder_open {
        Ok(placeholder) => {
            let identity_ok = claim_placeholder_matches(&placeholder, placeholder_id)
                && placeholder
                    .metadata()
                    .is_ok_and(|meta| meta.is_file() && meta.len() == 0);
            if !identity_ok {
                crate::io::diag::note(&format!(
                    "finalization placeholder for download {:?} changed identity after the claim; refusing to delete or overwrite it, partial data kept",
                    item.id
                ));
                // Remove only this row's still-verified claim objects; never touch the replacement.
                remove_own_claim(&item, placeholder_id, &anchor);
                return (
                    pre_claim_item,
                    Err(TaskAbort::Failed(
                        "target file changed during finalization; partial data kept".to_string(),
                    )),
                );
            }
            if atomic_fs::delete_file_posix_via_handle(&placeholder) {
                // Closing the issuing handle unlinks the name now.
                drop(placeholder);
            } else {
                static PLACEHOLDER_ASIDE_SEQ: AtomicU64 = AtomicU64::new(0);
                let aside_seq = PLACEHOLDER_ASIDE_SEQ.fetch_add(1, Ordering::Relaxed);
                let aside_nanos = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .map(|d| d.as_nanos())
                    .unwrap_or(0);
                // Aside name inside the anchored directory's resolved
                // final path: `parent` may be relative or a junction
                // spelling handle-rename cannot use. Short fixed shape
                // so a near-255-char filename cannot overflow it.
                let aside_name = format!(
                    "leanget-placeholder-{}-{}-{}-{}",
                    std::process::id(),
                    item.id.0,
                    aside_seq,
                    aside_nanos
                );
                let aside_path = PathBuf::from(anchor.final_path()).join(aside_name);
                let mut aside_result =
                    crate::io::win32_file::rename_via_handle(&placeholder, &aside_path, false);
                for wait_ms in [25u64, 50, 100, 200] {
                    match &aside_result {
                        Ok(()) => break,
                        Err(err)
                            if matches!(err.raw_os_error(), Some(5) | Some(32) | Some(123))
                                || err.kind() == std::io::ErrorKind::PermissionDenied =>
                        {
                            if aborted() {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(wait_ms));
                            aside_result = crate::io::win32_file::rename_via_handle(
                                &placeholder,
                                &aside_path,
                                false,
                            );
                        }
                        Err(_) => break,
                    }
                }
                if let Err(err) = &aside_result {
                    crate::io::diag::note(&format!(
                        "placeholder aside-rename for download {:?} failed ({err}); falling back to classic delete, publish rename remains the gate",
                        item.id
                    ));
                }
                atomic_fs::delete_file_via_handle(&placeholder);
                drop(placeholder);
            }
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            // Placeholder vanished externally; the no-replace handle
            // rename below still cannot overwrite anything planted.
        }
        Err(err) => {
            // The placeholder could not be opened safely. Release only claim objects whose
            // identities/marker contents still match this row; leave the target path alone.
            remove_own_claim(&item, placeholder_id, &anchor);
            return (
                pre_claim_item,
                Err(TaskAbort::Failed(format!(
                    "could not verify the finalization placeholder: {err}"
                ))),
            );
        }
    }
    // Publish by renaming the verified .part handle, refusing to
    // replace an existing target. Destination is built from the
    // anchored directory's resolved final path plus the claimed file
    // name: item.target_path may be relative or junction-spelled,
    // which handle-rename rejects or resolves against the wrong cwd.
    // Transient codes: 5/32 sharing, 123 delete-pending name,
    // 183 name not yet freed, 2/3 name/parent not yet visible.
    let publish_path = item
        .target_path
        .file_name()
        .map(|name| PathBuf::from(anchor.final_path()).join(name))
        .unwrap_or_else(|| item.target_path.clone());
    let mut rename_result = publish_part_handle(&part_file, &publish_path);
    for wait_ms in [25u64, 50, 75, 100, 150, 200, 300, 400, 500, 700] {
        match &rename_result {
            Ok(()) => break,
            Err(err)
                if matches!(
                    err.raw_os_error(),
                    Some(2) | Some(3) | Some(5) | Some(32) | Some(123) | Some(183)
                ) || err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                if aborted() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(wait_ms));
                if aborted() {
                    break;
                }
                rename_result = publish_part_handle(&part_file, &publish_path);
            }
            Err(_) => break,
        }
    }
    if let Err(err) = rename_result {
        remove_own_claim_marker(&item, &anchor);
        if aborted() {
            return (pre_claim_item, Err(TaskAbort::Paused));
        }
        return (
            pre_claim_item,
            Err(TaskAbort::Failed(format!(
                "failed to publish the finished download: {err}"
            ))),
        );
    }
    // A rename that reports success must leave the target in place;
    // never report Completed for a file that is not there. Verify on
    // the still-open handle (its final path must be the publish
    // destination) plus a path probe, with a short settle retry for
    // filesystem/AV visibility lag.
    let mut verified = false;
    for attempt in 0..6 {
        let handle_at_target =
            crate::io::win32_file::final_path_of(&part_file).is_some_and(|final_path| {
                ntfs_casefold_key(&final_path) == ntfs_casefold_key(&publish_path.to_string_lossy())
            });
        if handle_at_target && publish_path.is_file() {
            verified = true;
            break;
        }
        if attempt < 5 {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    if !verified {
        remove_own_claim_marker(&item, &anchor);
        return (
            pre_claim_item,
            Err(TaskAbort::Failed(
                "failed to publish the finished download: target missing after rename".to_string(),
            )),
        );
    }
    drop(part_file);
    atomic_fs::remove_file_verified(&item.meta_path);
    remove_own_claim_marker(&item, &anchor);
    drop(anchor);
    (item, Ok(()))
}

/// True when the file behind `file` sits directly in the anchored
/// directory (final-path comparison under NTFS case-folding).
fn handle_directly_inside(file: &File, anchor: &crate::io::win32_file::DirAnchor) -> bool {
    let Some(final_file) = crate::io::win32_file::final_path_of(file) else {
        return false;
    };
    let dir_key = ntfs_casefold_key(anchor.final_path().trim_end_matches('\\'));
    let file_key = ntfs_casefold_key(&final_file);
    file_key
        .strip_prefix(&dir_key)
        .is_some_and(|rest| rest.starts_with('\\') && !rest[1..].contains('\\'))
}

/// Releases a claim placeholder only if the path still names the file created by this row.
/// If identity capture failed, leave the path untouched rather than deleting by name.
fn claim_placeholder_identity(file: &File) -> Option<crate::io::win32_file::FileObjectIdentity> {
    let identity = crate::io::win32_file::file_object_identity_of(file).ok()?;
    (identity.3 != 0).then_some(identity)
}

/// A missing expected identity must never match, even when the observed identity is also unknown.
fn claim_placeholder_matches(
    file: &File,
    expected: Option<crate::io::win32_file::FileObjectIdentity>,
) -> bool {
    expected.is_some_and(|identity| claim_placeholder_identity(file) == Some(identity))
}

/// Delete only the file object captured when the claim placeholder was created.
/// Reopen without following links and delete through that verified handle.
fn remove_claim_placeholder(
    path: &Path,
    identity: Option<crate::io::win32_file::FileObjectIdentity>,
) {
    let Some(identity) = identity else {
        return;
    };
    let Ok(file) = atomic_fs::open_delete_no_reparse(path) else {
        return;
    };
    if claim_placeholder_matches(&file, Some(identity))
        && file
            .metadata()
            .is_ok_and(|meta| meta.is_file() && meta.len() == 0)
    {
        atomic_fs::delete_file_via_handle(&file);
    }
}

/// Blocking half of finalization: atomically claim a free final path by creating an empty
/// placeholder with `create_new`, write the claim marker, and deduplicate when needed. Runs on
/// the blocking pool so the clamped-worker network runtime keeps servicing other bodies.
fn claim_final_target_on_disk(
    state: &Mutex<EngineState>,
    mut item: DownloadItem,
    anchor: &crate::io::win32_file::DirAnchor,
) -> Result<
    (
        DownloadItem,
        Option<crate::io::win32_file::FileObjectIdentity>,
    ),
    TaskAbort,
> {
    let mut candidate = item.target_path.clone();
    for _ in 0..1000 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(placeholder) => {
                // Capture the placeholder's identity from the create handle:
                // finalize re-proves it before deleting the placeholder, so
                // a swap after the claim is never deleted/overwritten.
                let placeholder_id = claim_placeholder_identity(&placeholder);
                drop(placeholder);
                if candidate != item.target_path {
                    item.filename = candidate
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| item.filename.clone());
                    item.target_path = candidate;
                }
                let marker = DownloadEngine::claim_marker_for(&item.target_path);
                // Exclusive-create the marker. A taken marker name is only
                // unlinked when it is provably this row's own stale marker
                // (magic + id + name, the startup sweep's identity rule,
                // tightened to this row; a symlink/reparse point is never
                // unlinked or written through). A foreign marker — a user
                // file that merely matches the name, another row's marker,
                // a planted link — is never deleted: the placeholder is
                // released and the claim deduplicates around it instead.
                let body = DownloadEngine::claim_marker_body(&item, placeholder_id);
                let write_marker = |path: &Path| {
                    use std::io::Write as _;
                    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
                    file.write_all(body.as_bytes())?;
                    file.sync_all()
                };
                let marker_result = write_marker(&marker).or_else(|err| {
                    if err.kind() == std::io::ErrorKind::AlreadyExists
                        && let Some(marker_file) =
                            open_claim_marker_if_matches(&marker, &item, anchor)
                        && atomic_fs::delete_file_via_handle(&marker_file)
                    {
                        // FileDispositionInfo completes deletion when the handle closes.
                        drop(marker_file);
                        write_marker(&marker)
                    } else {
                        Err(err)
                    }
                });
                if let Err(err) = marker_result {
                    remove_claim_placeholder(&item.target_path, placeholder_id);
                    if err.kind() == std::io::ErrorKind::AlreadyExists {
                        // Foreign marker (see above): dedup around it. The
                        // `.claim` sibling counts as taken in deduplication,
                        // so this advances past the blocked name even though
                        // the placeholder was just released.
                        let next = next_claim_candidate(state, &item, &item.target_path);
                        if next != item.target_path {
                            candidate = next;
                            continue;
                        }
                    }
                    return Err(TaskAbort::Failed(format!(
                        "failed to create finalization marker: {err}"
                    )));
                }
                return Ok((item, placeholder_id));
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Only reuse a 0-byte target when our own marker proves it is a crash
                // placeholder; a foreign empty file must be deduplicated instead.
                let marker = DownloadEngine::claim_marker_for(&candidate);
                if candidate == item.target_path
                    && let Some((marker_file, marker_identity)) =
                        open_claim_marker_with_placeholder_identity(&marker, &item, anchor)
                    && let Ok(placeholder_file) = atomic_fs::open_delete_no_reparse(&candidate)
                    && handle_directly_inside(&placeholder_file, anchor)
                    && atomic_fs::handle_file_attributes(&placeholder_file)
                        .is_ok_and(|attrs| attrs & 0x0000_0400 == 0)
                    && placeholder_file
                        .metadata()
                        .is_ok_and(|meta| meta.is_file() && meta.len() == 0)
                    && claim_placeholder_identity(&placeholder_file) == Some(marker_identity)
                {
                    let placeholder_id = claim_placeholder_identity(&placeholder_file);
                    drop(placeholder_file);
                    drop(marker_file);
                    return Ok((item, placeholder_id));
                }
                candidate = next_claim_candidate(state, &item, &candidate);
            }
            Err(e) => return Err(TaskAbort::Failed(e.to_string())),
        }
    }
    Err(TaskAbort::Failed(
        "could not find a free file name for the finished download".to_string(),
    ))
}

/// Next deduplicated claim candidate after `blocked`, avoiding the target
/// names reserved by other rows. Disk sidecars (`.part`/`.meta`/`.claim`)
/// count as taken inside the deduplication.
fn next_claim_candidate(
    state: &Mutex<EngineState>,
    item: &DownloadItem,
    blocked: &Path,
) -> PathBuf {
    let name = blocked
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| item.filename.clone());
    let dir = blocked.parent().map(Path::to_path_buf).unwrap_or_default();
    let reserved = reserved_target_names_in(state, item.id);
    deduplicate_path_avoiding(&dir, &name, &reserved)
}

fn reserved_target_names_in(state: &Mutex<EngineState>, except: DownloadId) -> HashSet<String> {
    state
        .lock()
        .map(|g| {
            g.items
                .iter()
                .filter(|i| i.id != except)
                .map(|i| ntfs_casefold_key(&i.target_path.to_string_lossy()))
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod rename_fault_inject {
    use std::collections::HashMap;
    use std::fs::File;
    use std::sync::{Mutex, OnceLock};

    use crate::io::win32_file::{FileObjectIdentity, file_object_identity_of};

    fn rules() -> &'static Mutex<HashMap<FileObjectIdentity, i32>> {
        static RULES: OnceLock<Mutex<HashMap<FileObjectIdentity, i32>>> = OnceLock::new();
        RULES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(super) struct RenameFaultGuard {
        id: FileObjectIdentity,
    }

    impl Drop for RenameFaultGuard {
        fn drop(&mut self) {
            let mut guard = rules().lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.id);
        }
    }

    pub(super) fn inject_rename_error(file: &File, raw_os_error: i32) -> RenameFaultGuard {
        let id = file_object_identity_of(file).expect("file object identity for rename fault");
        let mut guard = rules().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(id, raw_os_error);
        RenameFaultGuard { id }
    }

    pub(super) fn take_fault(file: &File) -> Option<i32> {
        let id = file_object_identity_of(file).ok()?;
        let guard = rules().lock().unwrap_or_else(|e| e.into_inner());
        guard.get(&id).copied()
    }
}

fn publish_part_handle(part_file: &File, publish_path: &Path) -> std::io::Result<()> {
    #[cfg(test)]
    if let Some(code) = rename_fault_inject::take_fault(part_file) {
        return Err(std::io::Error::from_raw_os_error(code));
    }
    crate::io::win32_file::rename_via_handle(part_file, publish_path, false)
}

#[cfg(test)]
mod tests;

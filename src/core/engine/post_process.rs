use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::core::model::{DownloadId, DownloadStatus, PendingPostProcessing};

use super::{DownloadEngine, MAX_POST_PROCESSING_RESUMES};

impl DownloadEngine {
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
        let (taken, candidates, stale_ids) = {
            let Ok(guard) = self.state.lock() else {
                return 0;
            };
            // Clone, do NOT take: entries stay in `deferred_post_processing`
            // (and thus in every persisted snapshot) while probing, so a
            // quit that detaches this thread mid-probe cannot lose them.
            // They are removed below only once classified (started /
            // given-up / row-gone); unstarted ones simply remain.
            let pending = guard.deferred_post_processing.clone();
            // Duplicate entries for one id (crash/hand-edited state) must
            // not start the work twice or count its stats twice: keep the
            // highest resume count per id.
            let mut deduped: Vec<PendingPostProcessing> = Vec::with_capacity(pending.len());
            for entry in &pending {
                match deduped.iter_mut().find(|kept| kept.id == entry.id) {
                    Some(kept) => kept.resumes = kept.resumes.max(entry.resumes),
                    None => deduped.push(entry.clone()),
                }
            }
            // Entries whose row is gone, no longer Completed, or was
            // re-targeted are stale: they can never legitimately run, and
            // keeping them would resurrect post-processing if the row is
            // ever completed again. They are dropped in the cleanup pass.
            let stale_ids: std::collections::HashSet<DownloadId> = deduped
                .iter()
                .filter(|entry| {
                    !guard.items.iter().any(|item| {
                        item.id == entry.id
                            && matches!(item.status, DownloadStatus::Completed)
                            && (entry.target_path.as_os_str().is_empty()
                                || entry.target_path == item.target_path)
                    })
                })
                .map(|entry| entry.id)
                .collect();
            let candidates: Vec<(PendingPostProcessing, PathBuf, bool, bool)> = deduped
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
                                && !item.recycle_pending
                                && (item.expected_sha256.is_none()
                                    || item.sha256_verified.is_some()
                                    || item.sha256_error.is_some());
                            // Crash intent with extraction done: if the
                            // archive is already gone, the recycle landed
                            // before the crash — finished, not kept forever
                            // waiting for a file that will never return.
                            let recycle_may_have_landed =
                                item.post_extract_done && item.recycle_pending;
                            (
                                entry.clone(),
                                item.target_path.clone(),
                                work_done,
                                recycle_may_have_landed,
                            )
                        })
                })
                .collect();
            (!pending.is_empty(), candidates, stale_ids)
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
        for (entry, target_path, work_done, recycle_may_have_landed) in candidates {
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
            // The resume cap wins over the missing-file keep below: an
            // entry at the cap whose target is (still) missing must be
            // given up with a recorded marker, not kept forever.
            if entry.resumes >= MAX_POST_PROCESSING_RESUMES {
                given_up += 1;
                given_up_entries.push(entry);
                continue;
            }
            if !target_path.is_file() {
                if recycle_may_have_landed {
                    finished.push(entry);
                    continue;
                }
                // WHY: the download folder can be a network or removable volume that is not
                // mounted yet. Dropping the entry here would lose the requested verification or
                // extraction forever; keep it while the row still exists and retry next start.
                kept.push(entry);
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
            if !started.is_empty() {
                guard.bump_content_revision();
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
                let live_ids: std::collections::HashSet<DownloadId> =
                    guard.items.iter().map(|item| item.id).collect();
                let mut seen_deferred: std::collections::HashSet<DownloadId> =
                    std::collections::HashSet::new();
                guard.deferred_post_processing.retain(|entry| {
                    if !seen_deferred.insert(entry.id) {
                        return false;
                    }
                    if stale_ids.contains(&entry.id)
                        || started_ids.contains(&entry.id)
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
                let kept_count = kept
                    .iter()
                    .filter(|e| guard.items.iter().any(|i| i.id == e.id))
                    .count();
                if kept_count > 0 {
                    crate::io::diag::note(&format!(
                        "post-processing kept for {kept_count} download(s) whose file is not available yet"
                    ));
                }
                if !stale_ids.is_empty() {
                    crate::io::diag::note(&format!(
                        "dropped {} stale post-processing entr{} (row gone, not completed, or re-targeted)",
                        stale_ids.len(),
                        if stale_ids.len() == 1 { "y" } else { "ies" }
                    ));
                }
                // RB-16: dropping the entry must not leave a `Completed` row looking as if the
                // requested verification/extraction never existed. Record the abandoned steps
                // on the row (persisted like any other post-processing failure) so the UI shows
                // "Hash failed" / "Extract: ..." instead of a silent success.
                // Work-done entries were never counted either (their task
                // ended at the gate before the Completed transition that
                // counts stats); count them here exactly once — the dedupe
                // above guarantees one entry per id.
                for entry in &finished {
                    if let Some(item) = guard.item_mut(entry.id) {
                        item.recycle_pending = false;
                        let downloaded_bytes = item.downloaded_bytes;
                        guard.stats.total_completed_count =
                            guard.stats.total_completed_count.saturating_add(1);
                        guard.stats.total_bytes_downloaded = guard
                            .stats
                            .total_bytes_downloaded
                            .saturating_add(downloaded_bytes);
                    }
                }
                for entry in &given_up_entries {
                    let Some(item) = guard.item_mut(entry.id) else {
                        continue;
                    };
                    let downloaded_bytes = item.downloaded_bytes;
                    if item.expected_sha256.is_some()
                        && item.sha256_verified.is_none()
                        && item.sha256_error.is_none()
                    {
                        item.sha256_error = Some(
                            "SHA-256 verification abandoned after repeated interruptions during post-processing"
                                .to_string(),
                        );
                    }
                    if item.recycle_pending {
                        item.recycle_pending = false;
                        item.recycle_error = Some(
                            "Recycle after extraction abandoned after repeated interruptions during post-processing"
                                .to_string(),
                        );
                    }
                    if auto_extract_zip
                        && !item.post_extract_done
                        && item.extract_error.is_none()
                        && crate::core::archive::is_supported_archive(&item.target_path)
                    {
                        item.extract_error = Some(
                            "Extraction abandoned after repeated interruptions during post-processing"
                                .to_string(),
                        );
                    }
                    // LG-032: this download was never counted (its task ended
                    // Paused at the gate); count the given-up completion now
                    // or lifetime stats undercount it forever.
                    guard.stats.total_completed_count =
                        guard.stats.total_completed_count.saturating_add(1);
                    guard.stats.total_bytes_downloaded = guard
                        .stats
                        .total_bytes_downloaded
                        .saturating_add(downloaded_bytes);
                }
            }
        }
        if taken {
            self.persist_state();
        }
        if started.is_empty() {
            if given_up > 0 || !finished.is_empty() || !stale_ids.is_empty() {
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
}

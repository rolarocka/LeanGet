use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::core::model::{DownloadId, DownloadStatus};

use super::{ActiveControl, DownloadEngine, EngineState, StopReason};

struct Decrement(Arc<AtomicUsize>);

impl Drop for Decrement {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn wait_for_counter_zero(counter: &AtomicUsize, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while counter.load(Ordering::SeqCst) > 0 {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    true
}

impl DownloadEngine {
    /// Blocks until no active work (transfers or their post-processing) is running, at most for
    /// `limit`. Called on quit after `pause_all` while the runtime is still alive: a transfer that
    /// ends during the grace period flushes its resume metadata instead of being lost. Not for use
    /// on a runtime thread.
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

    /// Takes a concurrency slot for `id` and returns what its task needs to observe.
    pub(super) fn register_task(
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
    /// pool so the clamped-worker network runtime keeps servicing other bodies.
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
            let _guard = Decrement(counter);
            let _ = job();
        })
        .await;
    }

    /// Marks quit intake closed (see `shutting_down`); called before the
    /// pause/flush sequence so every activation path observes it.
    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::SeqCst);
        // LG-021: wake monitors parked on snapshot changes (send_replace
        // because a receiver-less send would store nothing for later subs).
        let _ = self.shutdown_tx.send_replace(true);
    }

    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst)
    }

    /// LG-021: subscribe to the shutdown watch so long-parked loops can
    /// exit promptly at quit instead of relying on runtime teardown.
    pub fn shutdown_watch(&self) -> watch::Receiver<bool> {
        self.shutdown_tx.subscribe()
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
    #[allow(dead_code)]
    pub(super) fn spawn_tracked_deletions(&self, paths: Vec<std::path::PathBuf>) {
        self.spawn_tracked_deletions_inner(paths, false);
    }

    /// Deletions an explicit `cancel_remove` ordered: they run even after
    /// the final flush (the row is always removed, so its files must not
    /// be left behind either), still counted for quit's bounded wait.
    #[allow(dead_code)]
    pub(super) fn spawn_tracked_deletions_forced(&self, paths: Vec<std::path::PathBuf>) {
        self.spawn_tracked_deletions_inner(paths, true);
    }

    /// Identity-checked variant for `cancel_remove`: the async job deletes
    /// only the exact file objects captured at removal time, so a re-added
    /// download that recreated `.part`/`.meta` at the same paths (or a
    /// planted link) is never deleted by the stale job. `None` identity =
    /// missing/link at capture: nothing is deleted.
    pub(super) fn spawn_tracked_deletions_identified_forced(
        &self,
        paths: Vec<(
            std::path::PathBuf,
            Option<crate::io::atomic_fs::FileIdentity>,
        )>,
    ) {
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        let counter = Arc::clone(&self.deletion_jobs_in_flight);
        self.runtime.spawn_blocking(move || {
            let _dec = Decrement(counter);
            for (path, identity) in paths {
                if let Some(identity) = identity {
                    let _ = crate::io::atomic_fs::delete_path_if_identity(&path, identity);
                }
            }
        });
    }

    fn spawn_tracked_deletions_inner(&self, paths: Vec<std::path::PathBuf>, forced: bool) {
        // Mirror the persist latch: after the final flush a deletion job
        // must not spawn unseen past quit's bounded wait (forced
        // cancel_remove deletions are the explicit exception).
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        if !forced && self.final_flush_done.load(Ordering::SeqCst) {
            self.deletion_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        let counter = Arc::clone(&self.deletion_jobs_in_flight);
        self.runtime.spawn_blocking(move || {
            let _dec = Decrement(counter);
            for path in paths {
                crate::io::atomic_fs::remove_file_verified(&path);
            }
        });
    }

    /// Recycles a removed row's finished file (never a permanent delete),
    /// counted like the deletion jobs so quit waits boundedly. The identity
    /// was captured when the user asked for the delete; a swapped file is
    /// kept and the failure is logged honestly instead of silently
    /// deleting whatever now sits at the path.
    pub(super) fn spawn_tracked_recycle(
        &self,
        target: std::path::PathBuf,
        identity: Option<crate::io::atomic_fs::FileIdentity>,
    ) {
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        if self.final_flush_done.load(Ordering::SeqCst) {
            self.deletion_jobs_in_flight.fetch_sub(1, Ordering::SeqCst);
            crate::io::diag::note(&format!(
                "finished-file recycle for {} skipped during shutdown; file kept",
                target.display()
            ));
            return;
        }
        let counter = Arc::clone(&self.deletion_jobs_in_flight);
        self.runtime.spawn_blocking(move || {
            let _dec = Decrement(counter);
            let Some(identity) = identity else {
                crate::io::diag::note(&format!(
                    "finished-file recycle for {} refused: the file could not be identified (missing or a link); file kept",
                    target.display()
                ));
                return;
            };
            if let Err(err) =
                crate::io::win32_shell::recycle_file_with_identity(&target, Some(identity))
            {
                crate::io::diag::note(&format!(
                    "finished-file recycle failed for {}: {}; file kept",
                    target.display(),
                    crate::core::log_redact::redact_log_text(&err.to_string())
                ));
            }
        });
    }

    /// Bounded wait for in-flight Remote-ZIP inspect/extract jobs (quit path).
    pub fn wait_for_zip_jobs(&self, timeout: Duration) -> bool {
        wait_for_counter_zero(&self.zip_jobs_in_flight, timeout)
    }

    /// Bounded wait for tracked deletion jobs (quit path, before pipe release).
    pub fn wait_for_deletion_jobs(&self, timeout: Duration) -> bool {
        wait_for_counter_zero(&self.deletion_jobs_in_flight, timeout)
    }

    /// Bounded quit wait for off-runtime persist jobs, called while this
    /// process still owns the IPC pipe (same successor protection as
    /// `wait_for_state_writer`): a job still writing must not rename its
    /// snapshot over a successor instance's newer state file.
    pub fn wait_for_persist_jobs(&self, timeout: Duration) -> bool {
        wait_for_counter_zero(&self.persist_jobs_in_flight, timeout)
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
            let _dec = Decrement(counter);
            crate::core::task::sweep_stale_download_artifacts(&dir);
        });
    }
}

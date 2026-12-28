//! Debounced, latest-wins persistence for `state.toml`. UI-triggered mutations mark the state
//! dirty; critical completion paths write immediately and wait before proceeding.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
#[cfg(test)]
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
#[cfg(test)]
use std::thread::JoinHandle;
use std::time::Duration;

use crate::config::PersistedState;
use crate::core::engine::EngineState;
use crate::core::log_redact::redact_log_text;
use crate::core::model::{DownloadStatus, PendingPostProcessing};
use crate::io::persist::{DEBOUNCE, DebouncedWriter};
#[cfg(test)]
use crate::io::persist::{DebouncedCommand as Command, FLUSH_TIMEOUT};

pub(in crate::core) struct StatePersister {
    state: Arc<Mutex<EngineState>>,
    path: PathBuf,
    save_lock: Arc<Mutex<()>>,
    /// Plaintext referrer -> sealed `dpapi1:` blob for this engine session (P-07): avoids one
    /// DPAPI/LSASS round-trip per historical row on every state save. Owned per persister
    /// (never process-global), pruned to the live rows on each save (see
    /// `seal_referrers_with_cache`).
    seal_cache: Arc<Mutex<HashMap<String, String>>>,
    writer: DebouncedWriter,
}

impl StatePersister {
    #[allow(dead_code)]
    pub(in crate::core) fn new(
        state: Arc<Mutex<EngineState>>,
        path: PathBuf,
        save_lock: Arc<Mutex<()>>,
    ) -> Result<Self, std::io::Error> {
        Self::new_with_seal_seed(state, path, save_lock, HashMap::new())
    }

    /// Like [`new`](Self::new), but starts with `seal_seed` (plaintext referrer ->
    /// the `dpapi1:` blob it was loaded from; LG-R15-003b) pre-populating the seal
    /// cache, so the session's first save reuses the loaded ciphertexts instead of
    /// re-sealing every historical referrer.
    pub(in crate::core) fn new_with_seal_seed(
        state: Arc<Mutex<EngineState>>,
        path: PathBuf,
        save_lock: Arc<Mutex<()>>,
        seal_seed: HashMap<String, String>,
    ) -> Result<Self, std::io::Error> {
        let worker_state = Arc::clone(&state);
        let worker_path = path.clone();
        let worker_lock = Arc::clone(&save_lock);
        let seal_cache = Arc::new(Mutex::new(seal_seed));
        let worker_cache = Arc::clone(&seal_cache);
        Ok(Self {
            state,
            path,
            save_lock,
            seal_cache,
            writer: DebouncedWriter::spawn(
                "leanget-state-persist",
                DEBOUNCE,
                "state writer stopped",
                "timed out waiting for state write",
                "state writer did not acknowledge shutdown; detaching its thread",
                move || persist_snapshot(&worker_state, &worker_path, &worker_lock, &worker_cache),
            )?,
        })
    }

    pub fn mark_dirty(&self) -> bool {
        self.writer.mark_dirty()
    }

    pub fn flush(&self) -> Result<(), String> {
        self.writer.flush()
    }

    /// Quit path (LG-025): ask the worker to shut down and wait at most `timeout` for it to
    /// acknowledge and exit. Returns `false` when it is still wedged at the deadline (the
    /// caller logs and detaches it); `true` once the thread is joined. Unlike `Drop`, this
    /// bound is long because the caller still holds the IPC pipe: a detached worker must
    /// not be able to rename an older snapshot over a newer instance's `state.toml`.
    pub fn shutdown_bounded(&self, timeout: Duration) -> bool {
        self.writer.shutdown_bounded(
            timeout,
            &format!("state writer did not stop within {timeout:?}; detaching its thread"),
        )
    }

    /// Test hook: lets the engine test hold the same lock the worker uses.
    #[cfg(test)]
    pub(in crate::core) fn test_save_lock(&self) -> &Mutex<()> {
        &self.save_lock
    }

    /// Snapshot and fsync immediately.
    pub(in crate::core) fn persist_now(&self) -> Result<(), String> {
        persist_snapshot(&self.state, &self.path, &self.save_lock, &self.seal_cache)
    }

    /// Repeatable synchronous persist callback (LG-R19-002): snapshots and
    /// fsyncs the CURRENT engine state on the calling thread, under the same
    /// `save_lock` serialization as every other write. Handed into the blocking
    /// finalize so a deduped claim target can be persisted BEFORE the rename
    /// publishes it — the callback itself re-locks state for its snapshot, so
    /// callers must not hold the state lock while invoking it.
    pub(in crate::core) fn persist_callback(&self) -> Arc<dyn Fn() + Send + Sync> {
        let state = Arc::clone(&self.state);
        let path = self.path.clone();
        let save_lock = Arc::clone(&self.save_lock);
        let seal_cache = Arc::clone(&self.seal_cache);
        Arc::new(move || {
            let _ = persist_snapshot(&state, &path, &save_lock, &seal_cache);
        })
    }

    /// The same write as [`Self::persist_now`], detached so async code can run it on the
    /// blocking pool.
    pub(in crate::core) fn persist_job(
        &self,
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        let state = Arc::clone(&self.state);
        let path = self.path.clone();
        let save_lock = Arc::clone(&self.save_lock);
        let seal_cache = Arc::clone(&self.seal_cache);
        move || persist_snapshot(&state, &path, &save_lock, &seal_cache)
    }
}

#[cfg(test)]
fn run_worker_with(rx: Receiver<Command>, persist: impl FnMut() -> Result<(), String>) {
    crate::io::persist::run_debounced_worker_with(rx, DEBOUNCE, persist);
}

/// Running post-processing plus the loaded entries nobody picked up whose row still exists.
fn pending_post_processing(state: &EngineState) -> Vec<PendingPostProcessing> {
    let running = state
        .items
        .iter()
        .filter(|item| matches!(item.status, DownloadStatus::Finalizing))
        .map(|item| PendingPostProcessing {
            id: item.id,
            resumes: state.post_resumes.get(&item.id).copied().unwrap_or(0),
            target_path: item.target_path.clone(),
        });
    let deferred = state
        .deferred_post_processing
        .iter()
        .filter(|entry| state.items.iter().any(|item| item.id == entry.id))
        .cloned();
    // Dedup by id (running entry wins): a row both Finalizing and still in
    // the deferred list must not be persisted — and resumed — twice.
    let mut seen = std::collections::HashSet::new();
    running
        .chain(deferred)
        .filter(|entry| seen.insert(entry.id))
        .collect()
}

fn persist_snapshot(
    state: &Mutex<EngineState>,
    path: &Path,
    save_lock: &Mutex<()>,
    seal_cache: &Mutex<HashMap<String, String>>,
) -> Result<(), String> {
    let _save = save_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let persisted = {
        let guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        PersistedState {
            // LG-R17-004: snapshot does not carry the markers; the save path
            // stamps them on the stored clone.
            sealed_v1: false,
            sealed_url_v1: false,
            // Persisted format stays owned rows; this deep clone runs on the
            // debounced persist path only, never on the 20 Hz ticker (LG-005).
            state_version: crate::config::STATE_FORMAT_VERSION,
            items: guard.items.iter().map(|i| (**i).clone()).collect(),
            stats: guard.stats,
            post_processing: pending_post_processing(&guard),
            extra: guard.persisted_extra.clone(),
            load_blocked: guard.state_load_blocked,
        }
    };
    let result = {
        // Serialized by `save_lock`, so the seal cache is only ever touched by one save at a
        // time; poison recovery mirrors the lock handling above.
        let mut cache = seal_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        persisted.save_to_with_seal_cache(path, &mut cache)
    }
    .map_err(|err| err.to_string());
    if let Err(err) = &result {
        crate::io::diag::note(&format!(
            "failed to persist download state: {}",
            redact_log_text(err)
        ));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn start_counting_worker() -> (Sender<Command>, Arc<AtomicUsize>, JoinHandle<()>) {
        let (tx, rx) = mpsc::channel();
        let writes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&writes);
        let handle = std::thread::spawn(move || {
            run_worker_with(rx, move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        (tx, writes, handle)
    }

    #[test]
    fn flush_during_debounce_writes_once_and_shutdown_after_flush_does_not_rewrite() {
        let (tx, writes, handle) = start_counting_worker();

        tx.send(Command::Dirty).expect("dirty");
        let (ack_tx, ack_rx) = mpsc::channel();
        tx.send(Command::Flush(ack_tx)).expect("flush");
        assert!(ack_rx.recv_timeout(FLUSH_TIMEOUT).expect("ack").is_ok());
        assert_eq!(
            writes.load(Ordering::SeqCst),
            1,
            "Flush during debounce wrote twice"
        );

        let (ack_tx, ack_rx) = mpsc::channel();
        tx.send(Command::Shutdown(ack_tx)).expect("shutdown");
        assert!(ack_rx.recv_timeout(FLUSH_TIMEOUT).expect("ack").is_ok());
        handle.join().expect("worker exit");
        assert_eq!(
            writes.load(Ordering::SeqCst),
            1,
            "Shutdown after a clean Flush wrote again"
        );
    }

    /// Measurement harness for P-07: 1000 rows with 20 distinct referrers (each repeated 50
    /// times). Seeds a sealed state file, times one load and 10 immediate persists through the
    /// engine's session StatePersister (seal cache).
    /// Run with: cargo test --lib measure_state_persist_cost -- --ignored --nocapture
    #[tokio::test]
    #[ignore = "measurement harness; run with --ignored --nocapture"]
    async fn measure_state_persist_cost() {
        use crate::config::Config;
        use crate::core::engine::DownloadEngine;
        use crate::core::model::{DownloadId, DownloadItem, PersistedStats};
        use std::time::Instant;

        fn row(dir: &Path, i: usize) -> DownloadItem {
            let filename = format!("file-{i}.zip");
            let target_path = dir.join(&filename);
            DownloadItem {
                id: DownloadId(i as u64 + 1),
                url: format!("https://example.com/file-{i}.zip"),
                filename,
                part_path: crate::core::filename::part_path_for(&target_path),
                meta_path: crate::core::filename::meta_path_for(&target_path),
                target_path,
                status: DownloadStatus::Paused,
                total_bytes: Some(1000),
                downloaded_bytes: 500,
                speed_bps: 0,
                eta_secs: None,
                supports_ranges: true,
                etag: None,
                last_modified: None,
                referrer: Some(format!(
                    "https://example.com/page/{}.html?token=SECRET{}",
                    i % 20,
                    i % 20
                )),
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
                extracted_dir: None,
                extracted_dir_identity: None,
                recycle_pending: false,
                recycle_error: None,
            }
        }

        let dir = std::env::temp_dir().join(format!("leanget_state_bench_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("state.toml");
        let state = PersistedState {
            items: (0..1000).map(|i| row(&dir, i)).collect(),
            stats: PersistedStats::default(),
            ..Default::default()
        };
        let start = Instant::now();
        state.save_to(&path).expect("seed save");
        let seed = start.elapsed();
        let start = Instant::now();
        let loaded = PersistedState::load_from(&path);
        let load = start.elapsed();
        assert_eq!(loaded.items.len(), 1000);

        let cfg = Config {
            download_dir: dir.clone(),
            ..Config::default()
        };
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            loaded,
            path.clone(),
        )
        .expect("engine");
        let start = Instant::now();
        for _ in 0..10 {
            engine.state_persister.persist_now().expect("persist");
        }
        let saves = start.elapsed();
        eprintln!(
            "state bench rows=1000 seed_save={seed:?} load={load:?} 10x_persist={saves:?} avg={:?}",
            saves / 10
        );

        drop(engine);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shutdown_during_debounce_writes_the_dirty_snapshot_once() {
        let (tx, writes, handle) = start_counting_worker();

        tx.send(Command::Dirty).expect("dirty");
        let (ack_tx, ack_rx) = mpsc::channel();
        tx.send(Command::Shutdown(ack_tx)).expect("shutdown");
        assert!(ack_rx.recv_timeout(FLUSH_TIMEOUT).expect("ack").is_ok());
        handle.join().expect("worker exit");
        assert_eq!(writes.load(Ordering::SeqCst), 1);
    }
}

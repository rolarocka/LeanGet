//! Debounced, latest-wins persistence for `state.toml`. UI-triggered mutations mark the state
//! dirty; critical completion paths write immediately and wait before proceeding.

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
    writer: DebouncedWriter,
}

impl StatePersister {
    pub(in crate::core) fn new(
        state: Arc<Mutex<EngineState>>,
        path: PathBuf,
        save_lock: Arc<Mutex<()>>,
    ) -> Result<Self, std::io::Error> {
        let worker_state = Arc::clone(&state);
        let worker_path = path.clone();
        let worker_lock = Arc::clone(&save_lock);
        Ok(Self {
            state,
            path,
            save_lock,
            writer: DebouncedWriter::spawn(
                "leanget-state-persist",
                DEBOUNCE,
                "state writer stopped",
                "timed out waiting for state write",
                "state writer did not acknowledge shutdown; detaching its thread",
                move || persist_snapshot(&worker_state, &worker_path, &worker_lock),
            )?,
        })
    }

    pub fn mark_dirty(&self) {
        self.writer.mark_dirty();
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
        persist_snapshot(&self.state, &self.path, &self.save_lock)
    }

    /// The same write as [`Self::persist_now`], detached so async code can run it on the
    /// blocking pool.
    pub(in crate::core) fn persist_job(
        &self,
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        let state = Arc::clone(&self.state);
        let path = self.path.clone();
        let save_lock = Arc::clone(&self.save_lock);
        move || persist_snapshot(&state, &path, &save_lock)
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
    running.chain(deferred).collect()
}

fn persist_snapshot(
    state: &Mutex<EngineState>,
    path: &Path,
    save_lock: &Mutex<()>,
) -> Result<(), String> {
    let _save = save_lock
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let persisted = {
        let guard = state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        PersistedState {
            // Persisted format stays owned rows; this deep clone runs on the
            // debounced persist path only, never on the 20 Hz ticker (LG-005).
            items: guard.items.iter().map(|i| (**i).clone()).collect(),
            stats: guard.stats,
            post_processing: pending_post_processing(&guard),
        }
    };
    let result = persisted.save_to(path).map_err(|err| err.to_string());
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
        assert_eq!(writes.load(Ordering::SeqCst), 1, "Flush during debounce wrote twice");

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

//! Debounced, latest-wins persistence for `state.toml`. UI-triggered mutations mark the state
//! dirty; critical completion paths write immediately and wait before proceeding.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::PersistedState;
use crate::core::engine::EngineState;
use crate::core::log_redact::redact_log_text;
use crate::core::model::{DownloadStatus, PendingPostProcessing};

const DEBOUNCE: Duration = Duration::from_millis(300);
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

enum Command {
    Dirty,
    Flush(Sender<Result<(), String>>),
    Shutdown(Sender<Result<(), String>>),
}

pub(in crate::core) struct StatePersister {
    state: Arc<Mutex<EngineState>>,
    path: PathBuf,
    save_lock: Arc<Mutex<()>>,
    tx: Sender<Command>,
    join: Mutex<Option<JoinHandle<()>>>,
}

impl StatePersister {
    pub(in crate::core) fn new(
        state: Arc<Mutex<EngineState>>,
        path: PathBuf,
        save_lock: Arc<Mutex<()>>,
    ) -> Result<Self, std::io::Error> {
        let (tx, rx) = mpsc::channel();
        let worker_state = Arc::clone(&state);
        let worker_path = path.clone();
        let worker_lock = Arc::clone(&save_lock);
        let join = std::thread::Builder::new()
            .name("leanget-state-persist".to_string())
            .spawn(move || run_worker(worker_state, worker_path, worker_lock, rx))?;
        Ok(Self {
            state,
            path,
            save_lock,
            tx,
            join: Mutex::new(Some(join)),
        })
    }

    pub fn mark_dirty(&self) {
        let _ = self.tx.send(Command::Dirty);
    }

    pub fn flush(&self) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Command::Flush(tx))
            .map_err(|_| "state writer stopped".to_string())?;
        rx.recv_timeout(FLUSH_TIMEOUT)
            .unwrap_or_else(|_| Err("timed out waiting for state write".to_string()))
    }

    /// Quit path (LG-025): ask the worker to shut down and wait at most `timeout` for it to
    /// acknowledge and exit. Returns `false` when it is still wedged at the deadline (the
    /// caller logs and detaches it); `true` once the thread is joined. Unlike `Drop`, this
    /// bound is long because the caller still holds the IPC pipe: a detached worker must
    /// not be able to rename an older snapshot over a newer instance's `state.toml`.
    pub fn shutdown_bounded(&self, timeout: Duration) -> bool {
        let (tx, rx) = mpsc::channel();
        let acked = self.tx.send(Command::Shutdown(tx)).is_ok()
            && rx.recv_timeout(timeout).is_ok();
        let deadline = Instant::now() + timeout;
        loop {
            let finished = {
                let mut join = self
                    .join
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                match join.as_ref() {
                    None => return true,
                    Some(handle) if handle.is_finished() => join.take(),
                    Some(_) => None,
                }
            };
            if let Some(handle) = finished {
                let _ = handle.join();
                return true;
            }
            if Instant::now() >= deadline {
                if !acked {
                    crate::io::diag::note(&format!(
                        "state writer did not stop within {timeout:?}; detaching its thread"
                    ));
                }
                return false;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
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

impl Drop for StatePersister {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel();
        let acknowledged = self.tx.send(Command::Shutdown(tx)).is_ok()
            && rx.recv_timeout(FLUSH_TIMEOUT).is_ok();
        let handle = self
            .join
            .lock()
            .ok()
            .and_then(|mut join| join.take());
        if let Some(handle) = handle {
            // WHY: A wedged fsync must not hang process exit for longer than FLUSH_TIMEOUT.
            if acknowledged || handle.is_finished() {
                let _ = handle.join();
            } else {
                crate::io::diag::note(
                    "state writer did not acknowledge shutdown; detaching its thread",
                );
            }
        }
    }
}

fn run_worker(
    state: Arc<Mutex<EngineState>>,
    path: PathBuf,
    save_lock: Arc<Mutex<()>>,
    rx: Receiver<Command>,
) {
    run_worker_with(rx, move || persist_snapshot(&state, &path, &save_lock));
}

fn run_worker_with(rx: Receiver<Command>, mut persist: impl FnMut() -> Result<(), String>) {
    let mut dirty = false;
    loop {
        match rx.recv() {
            Ok(Command::Dirty) => {
                dirty = true;
                let mut deadline = Instant::now() + DEBOUNCE;
                let mut shutdown = None;
                let mut flush = None;
                loop {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match rx.recv_timeout(deadline - now) {
                        Ok(Command::Dirty) => {
                            dirty = true;
                            deadline = Instant::now() + DEBOUNCE;
                        }
                        Ok(Command::Flush(ack)) => {
                            flush = Some(ack);
                            break;
                        }
                        Ok(Command::Shutdown(ack)) => {
                            shutdown = Some(ack);
                            break;
                        }
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                if let Some(ack) = flush {
                    // WHY: The debounce write is superseded by this immediate write; clearing
                    // `dirty` prevents the timer path from writing the same snapshot twice.
                    let result = persist();
                    dirty = false;
                    let _ = ack.send(result);
                    continue;
                }
                if dirty {
                    let result = persist();
                    dirty = false;
                    if let Some(ack) = shutdown {
                        let _ = ack.send(result);
                        return;
                    }
                } else if let Some(ack) = shutdown {
                    let _ = ack.send(Ok(()));
                    return;
                }
            }
            Ok(Command::Flush(ack)) => {
                let result = persist();
                dirty = false;
                let _ = ack.send(result);
            }
            Ok(Command::Shutdown(ack)) => {
                let result = if dirty { persist() } else { Ok(()) };
                let _ = ack.send(result);
                return;
            }
            Err(_) => return,
        }
    }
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
        });
    let deferred = state
        .deferred_post_processing
        .iter()
        .filter(|entry| state.items.iter().any(|item| item.id == entry.id))
        .copied();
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
            items: guard.items.iter().cloned().collect(),
            stats: guard.stats,
            post_processing: pending_post_processing(&guard),
        }
    };
    let result = persisted.save_to(path).map_err(|err| err.to_string());
    if let Err(err) = &result {
        eprintln!(
            "[leanget] failed to persist download state: {}",
            redact_log_text(err)
        );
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

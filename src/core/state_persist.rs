//! Debounced, latest-wins persistence for `state.toml`. UI-triggered mutations mark the state
//! dirty; critical completion paths still call `persist_now` synchronously before proceeding.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::PersistedState;
use crate::core::engine::EngineState;
use crate::core::log_redact::redact_log_text;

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

    /// Test hook: lets the engine test hold the same lock the worker uses.
    #[cfg(test)]
    pub(in crate::core) fn test_save_lock(&self) -> &Mutex<()> {
        &self.save_lock
    }

    /// Snapshot and fsync immediately. Used by critical completion/finalization paths.
    pub(in crate::core) fn persist_now(&self) -> Result<(), String> {
        persist_snapshot(&self.state, &self.path, &self.save_lock)
    }
}

impl Drop for StatePersister {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel();
        if self.tx.send(Command::Shutdown(tx)).is_ok() {
            let _ = rx.recv_timeout(FLUSH_TIMEOUT);
        }
        if let Ok(mut join) = self.join.lock()
            && let Some(handle) = join.take()
        {
            let _ = handle.join();
        }
    }
}

fn run_worker(
    state: Arc<Mutex<EngineState>>,
    path: PathBuf,
    save_lock: Arc<Mutex<()>>,
    rx: Receiver<Command>,
) {
    loop {
        match rx.recv() {
            Ok(Command::Dirty) => {
                let mut deadline = Instant::now() + DEBOUNCE;
                let mut shutdown = None;
                loop {
                    let now = Instant::now();
                    if now >= deadline {
                        break;
                    }
                    match rx.recv_timeout(deadline - now) {
                        Ok(Command::Dirty) => deadline = Instant::now() + DEBOUNCE,
                        Ok(Command::Flush(ack)) => {
                            let _ = ack.send(persist_snapshot(&state, &path, &save_lock));
                        }
                        Ok(Command::Shutdown(ack)) => {
                            shutdown = Some(ack);
                            break;
                        }
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                let result = persist_snapshot(&state, &path, &save_lock);
                if let Some(ack) = shutdown {
                    let _ = ack.send(result);
                    return;
                }
            }
            Ok(Command::Flush(ack)) => {
                let _ = ack.send(persist_snapshot(&state, &path, &save_lock));
            }
            Ok(Command::Shutdown(ack)) => {
                let _ = ack.send(persist_snapshot(&state, &path, &save_lock));
                return;
            }
            Err(_) => return,
        }
    }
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

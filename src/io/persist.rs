//! Debounced, latest-wins config persistence. GPUI event handlers only mutate the in-memory
//! config; a dedicated thread performs the fsync/rename off the UI thread.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::config::Config;

/// Quiet period before the worker writes the latest config snapshot.
pub(crate) const DEBOUNCE: Duration = Duration::from_millis(300);
pub(crate) const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) enum DebouncedCommand {
    Dirty,
    Flush(Sender<Result<(), String>>),
    Shutdown(Sender<Result<(), String>>),
}

type Command = DebouncedCommand;

/// Owns the background writer thread shared by the config and state persisters.
///
/// The facades differ only in their persist closure, thread name, and diagnostic
/// strings; those are supplied at spawn so behaviour (debounce, flush, and the
/// bounded detach on drop) stays identical for both.
pub(crate) struct DebouncedWriter {
    tx: Sender<Command>,
    join: Mutex<Option<JoinHandle<()>>>,
    stopped_message: &'static str,
    flush_timeout_message: &'static str,
    detach_message: &'static str,
    dirty_gate: Arc<std::sync::atomic::AtomicBool>,
    abandoned: Arc<std::sync::atomic::AtomicBool>,
}

impl DebouncedWriter {
    pub(crate) fn spawn(
        thread_name: &str,
        debounce: Duration,
        stopped_message: &'static str,
        flush_timeout_message: &'static str,
        detach_message: &'static str,
        mut persist: impl FnMut() -> Result<(), String> + Send + 'static,
    ) -> Result<Self, std::io::Error> {
        let (tx, rx) = mpsc::channel();
        let dirty_gate = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let abandoned = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_gate = Arc::clone(&dirty_gate);
        let worker_abandoned = Arc::clone(&abandoned);
        let join = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                let mut guarded = move || {
                    if worker_abandoned.load(std::sync::atomic::Ordering::SeqCst) {
                        return Err(
                            "writer was abandoned after a shutdown timeout; refusing a stale write"
                                .to_string(),
                        );
                    }
                    persist()
                };
                run_debounced_worker_gated(rx, debounce, Some(worker_gate), &mut guarded)
            })?;
        Ok(Self {
            tx,
            join: Mutex::new(Some(join)),
            stopped_message,
            flush_timeout_message,
            detach_message,
            dirty_gate,
            abandoned,
        })
    }

    pub(crate) fn mark_dirty(&self) -> bool {
        if self
            .dirty_gate
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return true;
        }
        match self.tx.send(Command::Dirty) {
            Ok(()) => true,
            Err(_) => {
                self.dirty_gate
                    .store(false, std::sync::atomic::Ordering::SeqCst);
                crate::io::diag::note(self.stopped_message);
                false
            }
        }
    }

    pub(crate) fn flush(&self) -> Result<(), String> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Command::Flush(tx))
            .map_err(|_| self.stopped_message.to_string())?;
        rx.recv_timeout(FLUSH_TIMEOUT)
            .unwrap_or_else(|_| Err(self.flush_timeout_message.to_string()))
    }

    /// Asks the worker to shut down and waits at most `timeout` for it to acknowledge
    /// and exit. Returns `false` when it is still wedged at the deadline (the caller
    /// logs and detaches it); `true` once the thread is joined.
    pub(crate) fn shutdown_bounded(&self, timeout: Duration, not_stopped_message: &str) -> bool {
        // WHY: one deadline covers both waits. A fresh deadline after a full ack timeout made a
        // wedged fsync cost twice the documented bound (P3-3).
        let started = Instant::now();
        let deadline = started + timeout;
        let (tx, rx) = mpsc::channel();
        let ack_result = if self.tx.send(Command::Shutdown(tx)).is_ok() {
            rx.recv_timeout(timeout).ok()
        } else {
            None
        };
        let acked = matches!(ack_result, Some(Ok(())));
        if let Some(Err(err)) = &ack_result {
            crate::io::diag::note(&format!("final persist failed during shutdown: {err}"));
        }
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
                return acked || ack_result.is_none();
            }
            if Instant::now() >= deadline {
                self.abandoned
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                // Record the real elapsed time so a slow-but-not-hung quit is visible too.
                crate::io::diag::note(&format!(
                    "{}{} (waited {:.1} s)",
                    not_stopped_message,
                    if acked {
                        ""
                    } else {
                        "; the writer never acknowledged"
                    },
                    started.elapsed().as_secs_f64()
                ));
                return false;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            std::thread::sleep(remaining.min(Duration::from_millis(10)));
        }
    }
}

impl Drop for DebouncedWriter {
    fn drop(&mut self) {
        let (tx, rx) = mpsc::channel();
        let ack_result = if self.tx.send(Command::Shutdown(tx)).is_ok() {
            rx.recv_timeout(FLUSH_TIMEOUT).ok()
        } else {
            None
        };
        if let Some(Err(err)) = &ack_result {
            crate::io::diag::note(&format!("final persist failed during shutdown: {err}"));
        }
        let handle = self.join.lock().ok().and_then(|mut join| join.take());
        if let Some(handle) = handle {
            // WHY: A wedged fsync must not hang process exit for longer than FLUSH_TIMEOUT.
            if ack_result.is_some() || handle.is_finished() {
                let _ = handle.join();
            } else {
                self.abandoned
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                crate::io::diag::note(self.detach_message);
            }
        }
    }
}

/// Owns the background writer thread. `SharedAppContext` drops it after an explicit flush on
/// shutdown; dropping the value also asks the worker to write one final snapshot.
pub struct ConfigPersister {
    writer: DebouncedWriter,
}

impl ConfigPersister {
    pub fn new(config: Arc<Mutex<Config>>, path: PathBuf) -> Result<Self, std::io::Error> {
        Ok(Self {
            writer: DebouncedWriter::spawn(
                "leanget-config-persist",
                DEBOUNCE,
                "config writer stopped",
                "timed out waiting for config write",
                "config writer did not acknowledge shutdown; detaching its thread",
                move || persist_latest(&config, &path),
            )?,
        })
    }

    /// Marks the in-memory config as needing a write. Never touches the filesystem.
    pub fn mark_dirty(&self) -> bool {
        let ok = self.writer.mark_dirty();
        if !ok {
            record_save_outcome(Err("config writer stopped".to_string()));
        }
        ok
    }

    /// Writes the current in-memory snapshot immediately and waits for the worker.
    pub fn flush(&self) -> Result<(), String> {
        self.writer.flush()
    }

    /// Bounded quit wait (mirrors the state writer): call while this process
    /// still owns the IPC pipe so a wedged config write cannot land after a
    /// successor instance started and wrote a newer config.toml.
    pub fn shutdown_bounded(&self, timeout: Duration) -> bool {
        self.writer.shutdown_bounded(
            timeout,
            &format!("config writer did not stop within {timeout:?}; detaching its thread"),
        )
    }
}

/// Hard cap on debounce postponement: continuous dirty marks must not
/// starve the write forever (a crash would lose everything since start).
pub(crate) const MAX_DEBOUNCE_DELAY: Duration = Duration::from_secs(5);
const RETRY_BACKOFF_START: Duration = Duration::from_secs(1);
const RETRY_BACKOFF_MAX: Duration = Duration::from_secs(30);

#[cfg(test)]
pub(crate) fn run_debounced_worker_with(
    rx: Receiver<Command>,
    debounce: Duration,
    mut persist: impl FnMut() -> Result<(), String>,
) {
    run_debounced_worker_gated(rx, debounce, None, &mut persist)
}

pub(crate) fn run_debounced_worker_gated(
    rx: Receiver<Command>,
    debounce: Duration,
    dirty_gate: Option<Arc<std::sync::atomic::AtomicBool>>,
    persist: &mut impl FnMut() -> Result<(), String>,
) {
    let mut dirty = false;
    let mut first_dirty: Option<Instant> = None;
    let mut next_write: Option<Instant> = None;
    let mut backoff = RETRY_BACKOFF_START;
    loop {
        let command = match next_write {
            Some(deadline) => {
                match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(command) => Some(command),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => {
                        if dirty {
                            let _ = persist();
                        }
                        return;
                    }
                }
            }
            None => match rx.recv() {
                Ok(command) => Some(command),
                Err(_) => return,
            },
        };
        match command {
            None => {
                // Debounce deadline or retry timer fired.
                let result = persist();
                if result.is_ok() {
                    dirty = false;
                    first_dirty = None;
                    next_write = None;
                    backoff = RETRY_BACKOFF_START;
                } else {
                    // Retry with backoff instead of waiting for the next
                    // command/shutdown: a transient AV lock heals itself.
                    next_write = Some(Instant::now() + backoff);
                    backoff = (backoff * 2).min(RETRY_BACKOFF_MAX);
                }
            }
            Some(Command::Dirty) => {
                if let Some(gate) = &dirty_gate {
                    gate.store(false, std::sync::atomic::Ordering::SeqCst);
                }
                dirty = true;
                let now = Instant::now();
                let first = *first_dirty.get_or_insert(now);
                let capped = (now + debounce).min(first + MAX_DEBOUNCE_DELAY);
                // A pending retry keeps its (earlier or equal) slot.
                next_write = Some(match next_write {
                    Some(existing) if existing <= capped => existing,
                    _ => capped,
                });
            }
            Some(Command::Flush(ack)) => {
                let result = persist();
                dirty = result.is_err();
                if dirty {
                    first_dirty.get_or_insert(Instant::now());
                    next_write = Some(Instant::now() + backoff);
                    backoff = (backoff * 2).min(RETRY_BACKOFF_MAX);
                } else {
                    first_dirty = None;
                    next_write = None;
                    backoff = RETRY_BACKOFF_START;
                }
                let _ = ack.send(result);
            }
            Some(Command::Shutdown(ack)) => {
                let result = if dirty { persist() } else { Ok(()) };
                let _ = ack.send(result);
                return;
            }
        }
    }
}

#[cfg(test)]
fn run_worker_with(rx: Receiver<Command>, persist: impl FnMut() -> Result<(), String>) {
    run_debounced_worker_with(rx, DEBOUNCE, persist);
}

fn persist_latest(config: &Mutex<Config>, path: &Path) -> Result<(), String> {
    let latest = config
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let result = latest.save_to(path).map_err(|err| err.to_string());
    record_save_outcome(result.clone());
    result
}

fn record_save_outcome(outcome: Result<(), String>) {
    let mut slot = LAST_CONFIG_ERROR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    match outcome {
        Ok(()) => *slot = None,
        Err(err) => {
            crate::io::diag::note(&format!("could not save config: {err}"));
            *slot = Some(err);
        }
    }
}

static LAST_CONFIG_ERROR: Mutex<Option<String>> = Mutex::new(None);

/// Most recent failed config write, used by the Settings panel.
pub fn last_config_error() -> Option<String> {
    LAST_CONFIG_ERROR
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "leanget_persist_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    #[test]
    fn debounce_coalesces_updates_and_flush_writes_the_latest_snapshot() {
        let dir = temp_dir("coalesce");
        let path = dir.join("config.toml");
        let config = Arc::new(Mutex::new(Config::default()));
        let writer = ConfigPersister::new(Arc::clone(&config), path.clone()).expect("worker");

        for bps in 10_241..=10_272 {
            config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .global_speed_limit_bps = bps;
            writer.mark_dirty();
        }
        writer.flush().expect("flush");
        assert_eq!(Config::load_from(&path).global_speed_limit_bps, 10_272);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn flush_reports_write_failures() {
        let dir = temp_dir("failure");
        let blocker = dir.join("blocker");
        fs::write(&blocker, b"x").expect("write blocker");
        let config = Arc::new(Mutex::new(Config::default()));
        let writer =
            ConfigPersister::new(Arc::clone(&config), blocker.join("config.toml")).expect("worker");
        writer.mark_dirty();
        assert!(writer.flush().is_err());
        let _ = fs::remove_dir_all(&dir);
    }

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
    fn bounded_shutdown_keeps_one_deadline_when_the_worker_is_wedged() {
        use std::sync::atomic::AtomicBool;

        let release = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&release);
        let writer = DebouncedWriter::spawn(
            "leanget-test-wedged-persist",
            Duration::from_millis(1),
            "stopped",
            "flush timed out",
            "detached",
            move || {
                while !flag.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Ok(())
            },
        )
        .expect("worker");
        writer.mark_dirty();
        // Give the worker time to enter the blocking persist call.
        std::thread::sleep(Duration::from_millis(40));

        let timeout = Duration::from_millis(300);
        let started = Instant::now();
        let joined = writer.shutdown_bounded(timeout, "test writer wedged");
        let elapsed = started.elapsed();

        assert!(!joined, "a wedged writer must not be reported as joined");
        assert!(
            elapsed < timeout + Duration::from_millis(200),
            "shutdown waited {elapsed:?}; the ack and join waits must share one deadline"
        );

        release.store(true, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(50));
        drop(writer);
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

    #[test]
    fn failed_write_retries_with_backoff_without_a_new_command() {
        let (tx, rx) = mpsc::channel();
        let attempts = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&attempts);
        let handle = std::thread::spawn(move || {
            run_debounced_worker_with(rx, Duration::from_millis(10), move || {
                let n = counter.fetch_add(1, Ordering::SeqCst) + 1;
                if n < 2 {
                    Err("transient lock".to_string())
                } else {
                    Ok(())
                }
            })
        });
        tx.send(Command::Dirty).expect("dirty");
        // First attempt after debounce fails; the retry (1 s backoff)
        // must happen on its own.
        let deadline = Instant::now() + Duration::from_secs(5);
        while attempts.load(Ordering::SeqCst) < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(attempts.load(Ordering::SeqCst) >= 2, "no autonomous retry");
        let (ack_tx, ack_rx) = mpsc::channel();
        tx.send(Command::Shutdown(ack_tx)).expect("shutdown");
        assert!(ack_rx.recv_timeout(FLUSH_TIMEOUT).expect("ack").is_ok());
        handle.join().expect("worker exit");
    }

    #[test]
    fn continuous_dirty_marks_cannot_starve_the_write_past_the_cap() {
        // Debounce 200 ms, dirty every 50 ms: without the max-delay cap
        // the write would never fire while marks keep coming. The cap is
        // 5 s, so assert the write lands while still marking (bounded).
        let (tx, rx) = mpsc::channel();
        let writes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&writes);
        let handle = std::thread::spawn(move || {
            run_debounced_worker_with(rx, Duration::from_millis(200), move || {
                counter.fetch_add(1, Ordering::SeqCst);
                Ok(())
            })
        });
        let started = Instant::now();
        while writes.load(Ordering::SeqCst) == 0 && started.elapsed() < Duration::from_secs(8) {
            tx.send(Command::Dirty).expect("dirty");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(
            writes.load(Ordering::SeqCst),
            1,
            "write starved by dirty flood"
        );
        assert!(started.elapsed() <= MAX_DEBOUNCE_DELAY + Duration::from_secs(2));
        let (ack_tx, ack_rx) = mpsc::channel();
        tx.send(Command::Shutdown(ack_tx)).expect("shutdown");
        let _ = ack_rx.recv_timeout(FLUSH_TIMEOUT);
        handle.join().expect("worker exit");
    }

    #[test]
    fn shutdown_ack_error_is_not_a_clean_shutdown() {
        let writer = DebouncedWriter::spawn(
            "leanget-test-persist",
            Duration::from_millis(10),
            "stopped",
            "flush timeout",
            "detached",
            || Err("disk full".to_string()),
        )
        .expect("spawn");
        assert!(writer.mark_dirty());
        assert!(
            !writer.shutdown_bounded(Duration::from_secs(5), "did not stop"),
            "an Err ack must not count as clean shutdown"
        );
    }
}

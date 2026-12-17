use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::sync::Notify;

#[derive(Debug)]
struct BucketState {
    tokens: f64,
    last_refill: Instant,
}

/// Global token-bucket rate limiter shared across all active download segments.
/// A `rate_bps` of `0` means unlimited.
#[derive(Debug)]
pub struct GlobalThrottle {
    rate_bps: AtomicU64,
    bucket: Mutex<BucketState>,
    notify: Notify,
}

impl GlobalThrottle {
    pub fn new(initial_limit_bps: u64) -> Self {
        Self {
            rate_bps: AtomicU64::new(initial_limit_bps),
            bucket: Mutex::new(BucketState {
                tokens: initial_limit_bps as f64 * 0.25,
                last_refill: Instant::now(),
            }),
            notify: Notify::new(),
        }
    }

    pub fn limit_bps(&self) -> u64 {
        self.rate_bps.load(Ordering::Relaxed)
    }

    /// Updates the global speed limit live and wakes any throttled tasks immediately.
    pub fn set_limit_bps(&self, bytes_per_sec: u64) {
        self.rate_bps.store(bytes_per_sec, Ordering::Relaxed);
        if let Ok(mut guard) = self.bucket.lock() {
            guard.last_refill = Instant::now();
            if bytes_per_sec == 0 {
                guard.tokens = 0.0;
            } else {
                guard.tokens = guard
                    .tokens
                    .min((bytes_per_sec as f64 * 0.25).max(16_384.0));
            }
        }
        self.notify.notify_waiters();
    }

    /// Like [`acquire`](Self::acquire) but gives up as soon as `cancelled` resolves, so a pause or
    /// removal is never delayed by a long throttle wait. Returns `true` when the permission was
    /// granted and `false` when `cancelled` won (no tokens are guaranteed to have been taken).
    pub async fn acquire_unless<F>(&self, bytes: usize, cancelled: F) -> bool
    where
        F: std::future::Future<Output = ()>,
    {
        // P-04: unlimited (the default) and zero-byte chunks grant immediately without
        // building the select!/future pair for every transport chunk. Callers re-check
        // their stop flag right after this returns, so a pending cancel is still honoured.
        if bytes == 0 || self.rate_bps.load(Ordering::Relaxed) == 0 {
            return true;
        }
        tokio::select! {
            biased;
            () = cancelled => false,
            () = self.acquire(bytes) => true,
        }
    }

    /// Acquires permission to transfer `bytes`, sleeping only when throttled.
    pub async fn acquire(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        let mut remaining = bytes as f64;

        loop {
            let rate = self.rate_bps.load(Ordering::Relaxed);
            if rate == 0 {
                return;
            }

            let wait_duration = {
                // Recover a poisoned guard instead of failing open (unlimited
                // speed): the bucket state is plain numbers, safe to reuse.
                let mut state = self
                    .bucket
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let now = Instant::now();
                let elapsed = now
                    .saturating_duration_since(state.last_refill)
                    .as_secs_f64();
                state.last_refill = now;

                // WHY: Cap burst capacity to 250ms (min 16 KiB) so rate changes feel instant
                // without starving small TCP reads.
                let max_burst = (rate as f64 * 0.25).max(16_384.0);
                state.tokens = (state.tokens + elapsed * rate as f64).min(max_burst);

                if state.tokens >= remaining {
                    state.tokens -= remaining;
                    return;
                }

                if state.tokens > 0.0 {
                    remaining -= state.tokens;
                    state.tokens = 0.0;
                }

                let secs = (remaining / rate as f64).clamp(0.002, 0.25);
                Duration::from_secs_f64(secs)
            };

            tokio::select! {
                _ = tokio::time::sleep(wait_duration) => {}
                _ = self.notify.notified() => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn unlimited_is_instant() {
        let throttle = GlobalThrottle::new(0);
        let start = Instant::now();
        throttle.acquire(10_000_000).await;
        assert!(start.elapsed() < Duration::from_millis(50));
    }

    #[tokio::test]
    async fn acquire_unless_returns_promptly_when_cancelled() {
        let throttle = GlobalThrottle::new(100); // 100 B/s: a 50 KB acquire would take minutes
        let start = Instant::now();
        let granted = throttle
            .acquire_unless(50_000, tokio::time::sleep(Duration::from_millis(50)))
            .await;
        assert!(!granted);
        assert!(start.elapsed() < Duration::from_secs(2));
    }

    #[tokio::test]
    async fn acquire_unless_grants_when_not_cancelled() {
        let throttle = GlobalThrottle::new(0);
        let granted = throttle
            .acquire_unless(1_000, std::future::pending::<()>())
            .await;
        assert!(granted);
    }

    #[tokio::test]
    async fn live_unthrottle_wakes_blocked_waiter() {
        let throttle = Arc::new(GlobalThrottle::new(1_000)); // 1 KB/s
        // Drain initial burst
        throttle.acquire(16_384).await;

        let t2 = Arc::clone(&throttle);
        let handle = tokio::spawn(async move {
            let started = Instant::now();
            t2.acquire(50_000).await;
            started.elapsed()
        });

        tokio::time::sleep(Duration::from_millis(25)).await;
        throttle.set_limit_bps(0);

        let elapsed = handle.await.expect("join");
        assert!(
            elapsed < Duration::from_millis(400),
            "unthrottle should wake waiter immediately, took {elapsed:?}"
        );
    }
}

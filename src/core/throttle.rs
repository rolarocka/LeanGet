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
                guard.tokens = guard.tokens.min((bytes_per_sec as f64 * 0.25).max(16_384.0));
            }
        }
        self.notify.notify_waiters();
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
                let Ok(mut state) = self.bucket.lock() else {
                    return;
                };
                let now = Instant::now();
                let elapsed = now.saturating_duration_since(state.last_refill).as_secs_f64();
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

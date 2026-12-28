use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use crate::core::model::{DownloadId, DownloadStatus, EngineSnapshot};
use crate::io::win32_window;

use super::{ActiveControl, DownloadEngine, EngineState, SNAPSHOT_INTERVAL_MS};

/// Time constant of the ETA speed average: long enough to ride out throughput bursts.
pub(super) const ETA_SPEED_TAU_SECS: f64 = 8.0;

/// One step of a time-based exponential moving average, independent of the sampling interval.
/// The first non-zero sample seeds the average.
pub(super) fn ema_step(prev: f64, sample: f64, dt_secs: f64, tau_secs: f64) -> f64 {
    if prev <= 0.0 {
        return sample.max(0.0);
    }
    let alpha = 1.0 - (-dt_secs.max(0.0) / tau_secs).exp();
    prev + (sample - prev) * alpha
}

/// The ETA stays hidden until this many seconds of speed samples exist.
pub(super) const ETA_WARMUP_SECS: f64 = 3.0;
/// How slowly the shown ETA is pulled towards a new estimate.
pub(super) const ETA_SMOOTH_TAU_SECS: f64 = 10.0;

/// Advances the shown remaining time: it counts down by `dt_secs` on its own and is only nudged
/// towards `estimate`, so throughput noise cannot make the display jump. `None` input seeds from
/// the estimate; a missing estimate just keeps counting down.
pub(super) fn eta_countdown_step(
    shown: Option<f64>,
    estimate: Option<f64>,
    dt_secs: f64,
) -> Option<f64> {
    let dt = dt_secs.max(0.0);
    let projected = shown.map(|s| (s - dt).max(0.0));
    match (projected, estimate) {
        (None, estimate) => estimate,
        (Some(p), None) => Some(p),
        (Some(p), Some(e)) => Some(p + (e - p) * (1.0 - (-dt / ETA_SMOOTH_TAU_SECS).exp())),
    }
}

/// Remaining whole seconds to display for one active download, updating its countdown state.
pub(super) fn stable_eta_secs(
    ctrl: &mut ActiveControl,
    total: u64,
    downloaded: u64,
    eta_speed_bps: u64,
    now: Instant,
) -> Option<u64> {
    let dt = ctrl
        .eta_shown_at
        .map_or(0.0, |at| now.saturating_duration_since(at).as_secs_f64());
    ctrl.eta_shown_at = Some(now);
    if downloaded >= total {
        ctrl.eta_shown = None;
        return Some(0);
    }
    if ctrl.eta_warm_secs < ETA_WARMUP_SECS {
        return None;
    }
    let estimate = (eta_speed_bps > 0).then(|| (total - downloaded) as f64 / eta_speed_bps as f64);
    ctrl.eta_shown = eta_countdown_step(ctrl.eta_shown, estimate, dt);
    if estimate.is_none() && ctrl.eta_shown.is_some_and(|secs| secs <= 0.0) {
        ctrl.eta_shown = None;
    }
    // Bytes remain, so the display never rounds down to "ETA 0s":
    // ceil, with a floor of one second.
    ctrl.eta_shown.map(|secs| (secs.ceil() as u64).max(1))
}

impl DownloadEngine {
    pub(super) fn ensure_ticker(self: &Arc<Self>) {
        if self
            .ticker_running
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            let engine = Arc::clone(self);
            self.runtime.spawn(async move {
                let mut interval =
                    tokio::time::interval(Duration::from_millis(SNAPSHOT_INTERVAL_MS));
                // After a stall (blocked disk, sleep/resume) `Burst` would fire every missed tick
                // back-to-back, cloning the whole item list dozens of times in a row. Delay keeps
                // the 20 Hz cadence without the catch-up storm.
                interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    interval.tick().await;
                    let still_active = engine.sample_active_progress();
                    engine.publish_snapshot();
                    if !still_active {
                        engine.ticker_running.store(false, Ordering::Release);
                        // Re-check once after clearing flag to avoid missing a concurrent start.
                        let has_active = engine
                            .state
                            .lock()
                            .map(|g| !g.active.is_empty())
                            .unwrap_or(false);
                        if !has_active
                            || engine
                                .ticker_running
                                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                                .is_err()
                        {
                            break;
                        }
                    }
                }
            });
        }
    }

    pub(super) fn sample_active_progress(&self) -> bool {
        let Ok(mut guard) = self.state.lock() else {
            return false;
        };
        if guard.active.is_empty() {
            return false;
        }
        let now = Instant::now();
        // Index the active updates once, then apply them in a single pass over the rows instead
        // of an O(active × items) `find` per active download every 50 ms. The scratch map is
        // taken out of the state (the state lock above already excludes other samplers) and
        // stored back cleared below, so its allocation survives across ticks.
        let mut updates = std::mem::take(&mut guard.sample_updates);
        for (id, ctrl) in &mut guard.active {
            let current = ctrl.live_bytes.load(Ordering::Relaxed);
            let elapsed = now
                .saturating_duration_since(ctrl.last_sample_at)
                .as_secs_f64();
            if elapsed >= 0.04 {
                let delta = current.saturating_sub(ctrl.last_sample_bytes);
                let instant_bps = delta as f64 / elapsed;
                ctrl.smoothed_speed = if ctrl.smoothed_speed == 0.0 {
                    instant_bps
                } else {
                    ctrl.smoothed_speed * 0.7 + instant_bps * 0.3
                };
                ctrl.eta_speed = ema_step(ctrl.eta_speed, instant_bps, elapsed, ETA_SPEED_TAU_SECS);
                ctrl.eta_warm_secs += elapsed;
                ctrl.last_sample_bytes = current;
                ctrl.last_sample_at = now;
            }
            updates.insert(
                *id,
                (
                    current,
                    ctrl.smoothed_speed.max(0.0) as u64,
                    ctrl.eta_speed.max(0.0) as u64,
                ),
            );
        }

        let state = &mut *guard;
        // Destructure so the active controls can be consulted while a row is
        // mutably borrowed: items/active/stats/scratch are disjoint fields.
        let EngineState {
            items: items_arc,
            active,
            stats,
            sample_updates: scratch,
            ..
        } = state;
        // P-09: when every active row is Finalizing (skipped below), nothing would change:
        // skip the copy-on-write spine clone entirely and just return the scratch map.
        let any_mutable = items_arc.iter().any(|row| {
            updates.contains_key(&row.id) && !matches!(row.status, DownloadStatus::Finalizing)
        });
        if !any_mutable {
            updates.clear();
            *scratch = updates;
            return true;
        }
        let mut total_sample_speed = 0u64;
        let items = Arc::make_mut(items_arc);
        for row in items.iter_mut() {
            // Active rows usually sit near the front; stop once every active id was applied
            // instead of walking the whole history (P-09).
            if updates.is_empty() {
                break;
            }
            let Some((downloaded, speed_bps, eta_bps)) = updates.remove(&row.id) else {
                continue;
            };
            // Nothing is transferred any more; a decaying speed average must not show up.
            // This gate stays before `Arc::make_mut(row)`, exactly as before: a
            // Finalizing row keeps its downloaded/speed/segment_progress untouched
            // and adds nothing to `total_sample_speed`.
            if matches!(row.status, DownloadStatus::Finalizing) {
                continue;
            }
            // Only the actively-updated row is cloned in full; every other
            // row keeps its shared allocation (LG-005).
            let item = Arc::make_mut(row);
            total_sample_speed = total_sample_speed.saturating_add(speed_bps);
            item.downloaded_bytes = downloaded;
            item.speed_bps = speed_bps;
            // Reuse the row's own segment_progress buffer (clear+extend) instead
            // of collecting a fresh Vec<f32> per active row per tick: the old
            // collect allocated once per active row per tick and the assignment
            // dropped the row's previous buffer. Same fraction values (zero
            // length counts as complete; a poisoned/missing counter list now
            // clears, matching the previous empty-vec assignment).
            item.segment_progress.clear();
            if let Some(ctrl) = active.get(&item.id)
                && let Ok(segs) = ctrl.segment_counters.lock()
            {
                item.segment_progress.extend(segs.iter().map(|(c, len)| {
                    let total = len.load(Ordering::Relaxed);
                    if total == 0 {
                        1.0
                    } else {
                        (c.load(Ordering::Relaxed) as f64 / total as f64).clamp(0.0, 1.0) as f32
                    }
                }));
            }
            item.eta_secs = match (item.total_bytes, active.get_mut(&item.id)) {
                (Some(total), Some(ctrl)) => stable_eta_secs(ctrl, total, downloaded, eta_bps, now),
                _ => None,
            };
        }
        stats.peak_speed_bps = stats.peak_speed_bps.max(total_sample_speed);
        // Entries for active ids without a row were never removed above; clear
        // (keeping the capacity) so no stale update can land on a later tick.
        updates.clear();
        *scratch = updates;
        true
    }

    pub(in crate::core) fn publish_snapshot(&self) {
        if self.publish_hold.load(Ordering::SeqCst) > 0 {
            return;
        }
        let Ok(guard) = self.state.lock() else {
            return;
        };
        let snap = build_snapshot(&guard, self.throttle.limit_bps());
        self.snapshot_tx.send_replace(snap);
    }
}

pub(super) fn build_snapshot(state: &EngineState, speed_limit_bps: u64) -> EngineSnapshot {
    let mut total_speed_bps = 0u64;
    let mut active_count = 0usize;
    // Bounded by the concurrency clamp 1..=6 (config `max_concurrent_downloads`
    // and engine entry clamps), so `state.active` holds at most 6 entries;
    // capacity 8 covers that with headroom and never scans the full item list.
    let mut active_speeds: Vec<(DownloadId, u64)> = Vec::with_capacity(state.active.len().min(8));
    let mut active_eta_max: Option<u64> = None;
    let mut active_eta_unknown = false;
    let mut sum_downloaded = 0u64;
    let mut sum_total = 0u64;
    let mut any_paused = false;
    let mut any_running = false;
    let mut has_error = false;
    let mut has_completed = false;
    let mut has_queued = false;

    for item in state.items.iter() {
        if item.status.is_active() {
            active_count += 1;
            any_running = true;
            active_speeds.push((item.id, item.speed_bps));
            total_speed_bps = total_speed_bps.saturating_add(item.speed_bps);
            // Aggregate ETA is only honest when every transferring row has
            // one. A Finalizing row's stored 0 must not turn a mixed
            // "one finishing, one unknown" state into "ETA 0s", and a
            // probing/warming-up row makes the total unknown, not the max
            // of the rows that happen to have an estimate.
            if matches!(
                item.status,
                DownloadStatus::Probing | DownloadStatus::Downloading
            ) {
                match item.eta_secs {
                    Some(eta) => {
                        active_eta_max = Some(active_eta_max.map_or(eta, |m| m.max(eta)));
                    }
                    None => active_eta_unknown = true,
                }
            }
            if let Some(total) = item.total_bytes {
                sum_total = sum_total.saturating_add(total);
                sum_downloaded = sum_downloaded.saturating_add(item.downloaded_bytes.min(total));
            }
        } else if matches!(item.status, DownloadStatus::Paused) {
            any_paused = true;
        } else if matches!(item.status, DownloadStatus::Failed { .. }) {
            has_error = true;
        } else if matches!(item.status, DownloadStatus::Completed) {
            has_completed = true;
        } else if matches!(item.status, DownloadStatus::Queued) {
            has_queued = true;
        }
    }

    let schedule_waiting = has_queued
        && state.schedule.enabled
        && state.schedule.queue_only_in_window
        && !state
            .schedule
            .is_active_at_hour(win32_window::current_local_hour());

    let aggregate_progress = if sum_total > 0 {
        Some((sum_downloaded as f64 / sum_total as f64).clamp(0.0, 1.0) as f32)
    } else {
        None
    };

    EngineSnapshot {
        items: Arc::clone(&state.items),
        total_speed_bps,
        active_count,
        active_speeds,
        active_eta_max: if active_eta_unknown {
            None
        } else {
            active_eta_max
        },
        running_tasks: state.active.len(),
        aggregate_progress,
        speed_limit_bps,
        all_paused: !any_running && any_paused,
        has_error,
        has_completed,
        has_queued,
        schedule_waiting,
        schedule_start_hour: state.schedule.start_hour,
        ids_revision: state.ids_revision,
        content_revision: state.content_revision,
        stats: state.stats,
    }
}

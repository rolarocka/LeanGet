use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use url::Url;

use crate::core::http::{ProbeResult, header_value_is_valid, strip_url_userinfo};
use crate::core::model::{DownloadId, DownloadStatus};
use crate::core::part_file::{load_part_meta, save_part_meta};

use super::{DownloadEngine, EngineError};

impl DownloadEngine {
    /// Bounded wait for in-flight relinks: a relink rewrites the row URL
    /// and the `.meta` URL in two steps, and a state snapshot taken between
    /// them would persist a mismatched pair (next start discards the part).
    pub fn wait_for_relink_idle(&self, limit: Duration) -> bool {
        let deadline = Instant::now() + limit;
        loop {
            let idle = self
                .state
                .lock()
                .map(|guard| guard.relinking.is_empty())
                .unwrap_or(true);
            if idle {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Replaces the URL (and optionally cookies) on an inactive, non-completed download and
    /// re-queues it to resume against existing `.part`/`.meta` data.
    pub fn replace_url_and_cookies(
        self: &Arc<Self>,
        id: DownloadId,
        new_url: String,
        new_cookies: Option<String>,
    ) -> Result<(), EngineError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(EngineError::ShuttingDown);
        }
        if self.power_firing.load(Ordering::SeqCst) {
            return Err(EngineError::PowerActionFiring);
        }
        if new_cookies
            .as_deref()
            .is_some_and(|cookies| !cookies.trim().is_empty() && !header_value_is_valid(cookies))
        {
            return Err(EngineError::InvalidCookies);
        }
        let mut parsed =
            Url::parse(new_url.trim()).map_err(|e| EngineError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::UnsupportedScheme);
        }
        // LG-019: the new URL's userinfo becomes the memory-only Authorization header.
        let next_auth_header = strip_url_userinfo(&mut parsed);
        // AIO P3-7: keep the stored form fragment-free, like ingestion.
        parsed.set_fragment(None);
        let next_url = parsed.to_string();
        let next_origin = parsed.origin();

        let (
            meta_path,
            previous_url,
            previous_cookies,
            previous_had_cookies,
            previous_auth_header,
            previous_had_url_auth,
        ) = {
            let mut guard = self.state.lock().map_err(|_| EngineError::NotFound(id))?;
            if guard.active.contains_key(&id) {
                return Err(EngineError::InvalidUrl(
                    "pause the download before updating its URL".to_string(),
                ));
            }
            if guard.relinking.contains(&id) {
                return Err(EngineError::InvalidUrl(
                    "the URL of this download is already being updated".to_string(),
                ));
            }
            let Some(item) = guard.item_mut(id) else {
                return Err(EngineError::NotFound(id));
            };
            if item.status.is_terminal() {
                return Err(EngineError::InvalidUrl(
                    "completed downloads cannot change URL".to_string(),
                ));
            }
            let previous_url = item.url.clone();
            let previous_cookies = item.cookies.clone();
            let previous_had_cookies = item.had_cookies;
            let previous_auth_header = item.url_auth_header.clone();
            let previous_had_url_auth = item.had_url_auth;
            let origin_changed = Url::parse(&item.url)
                .map(|old| old.origin() != next_origin)
                .unwrap_or(true);
            item.url = next_url.clone();
            // Cookies were collected for the old origin. Never carry them across an origin
            // change; a caller that has fresh cookies for the new origin may supply them below.
            if origin_changed {
                item.cookies = None;
            }
            if let Some(c) =
                new_cookies.filter(|s| !s.trim().is_empty() && header_value_is_valid(s))
            {
                item.cookies = Some(c);
            }
            // Not startable until the resume metadata carries the new URL as well; a task
            // started in between would treat the partial data as foreign and delete it.
            item.status = DownloadStatus::Paused;
            item.speed_bps = 0;
            item.eta_secs = None;
            item.had_cookies = item.cookies.is_some();
            item.url_auth_header = next_auth_header.clone();
            item.had_url_auth = next_auth_header.is_some();
            let meta_path = item.meta_path.clone();
            // LG-R16-P2-1: the URL rewrite above (under this same lock)
            // moves this row between canonical URLs, either of which a
            // batch-local `BatchIntake` map may key on. `ids_revision` is
            // that map's staleness watermark, so every URL-changing write
            // here must bump it in the same guard scope or a batch add of
            // the new URL could trust a stale miss and create a duplicate.
            guard.ids_revision = guard.ids_revision.wrapping_add(1);
            guard.bump_content_revision();
            guard.relinking.insert(id);
            (
                meta_path,
                previous_url,
                previous_cookies,
                previous_had_cookies,
                previous_auth_header,
                previous_had_url_auth,
            )
        };

        let meta_saved = if let Some(mut meta) = load_part_meta(&meta_path) {
            meta.url = next_url.clone();
            #[cfg(test)]
            {
                !self.fail_meta_save.swap(false, Ordering::SeqCst)
                    && save_part_meta(&meta_path, &meta)
            }
            #[cfg(not(test))]
            {
                save_part_meta(&meta_path, &meta)
            }
        } else {
            true
        };

        if !meta_saved {
            // The `.meta` still names the old URL. Restoring the row (instead of queueing it)
            // keeps the next start from deleting the valid partial data.
            if let Ok(mut guard) = self.state.lock() {
                guard.relinking.remove(&id);
                let mut restored = false;
                if let Some(item) = guard.item_mut(id) {
                    item.url = previous_url;
                    item.cookies = previous_cookies;
                    item.had_cookies = previous_had_cookies;
                    item.url_auth_header = previous_auth_header;
                    item.had_url_auth = previous_had_url_auth;
                    item.status = DownloadStatus::Paused;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    restored = true;
                }
                // LG-R16-P2-1: this rollback is the second URL-changing
                // write on the row (see the initial-write bump above).
                if restored {
                    guard.ids_revision = guard.ids_revision.wrapping_add(1);
                }
                guard.bump_content_revision();
            }
            self.publish_snapshot();
            return Err(EngineError::Io(std::io::Error::other(format!(
                "could not persist resume metadata for download {id:?}"
            ))));
        }

        let mut orphaned_meta = false;
        let mut gate_err: Option<EngineError> = None;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) {
                gate_err = Some(EngineError::ShuttingDown);
            } else if self.power_firing.load(Ordering::SeqCst) {
                gate_err = Some(EngineError::PowerActionFiring);
            } else {
                // Cleared only on the success path here; the gate-error
                // rollback below clears it after restoring, so start_now
                // cannot race the rollback with the new URL.
                guard.relinking.remove(&id);
                let mut bump = false;
                let found = guard.item_mut(id);
                if let Some(item) = found {
                    if matches!(item.status, DownloadStatus::Paused) {
                        item.status = DownloadStatus::Queued;
                        bump = true;
                    }
                } else {
                    orphaned_meta = true;
                }
                if bump {
                    guard.bump_content_revision();
                }
            }
        }
        if let Some(err) = gate_err {
            // The meta already carries the new URL; an `Err` return must
            // mean "nothing changed", so write the previous URL back
            // (outside the state lock, like the forward save above) —
            // UNLESS the final flush already persisted the new pair, in
            // which case rolling the meta back alone would create the
            // mismatch the next start discards the part for.
            if !self.final_flush_done.load(Ordering::SeqCst) {
                if let Some(mut meta) = load_part_meta(&meta_path) {
                    meta.url = previous_url.clone();
                    if !save_part_meta(&meta_path, &meta) {
                        crate::io::diag::note(&format!(
                            "relink rollback could not restore resume metadata for download {id:?}; the .meta still names the new URL and the partial data may be discarded on the next start"
                        ));
                    }
                }
                if let Ok(mut guard) = self.state.lock() {
                    let mut restored = false;
                    if let Some(item) = guard.item_mut(id) {
                        item.url = previous_url;
                        item.cookies = previous_cookies;
                        item.had_cookies = previous_had_cookies;
                        item.url_auth_header = previous_auth_header;
                        item.had_url_auth = previous_had_url_auth;
                        item.status = DownloadStatus::Paused;
                        item.speed_bps = 0;
                        item.eta_secs = None;
                        restored = true;
                    }
                    // LG-R16-P2-1: gate-error rollback of the URL rewrite —
                    // same bump as the other two URL-changing writes. (The
                    // success-path status-only transition Paused -> Queued
                    // elsewhere in this fn needs none: both statuses are
                    // unfinished, so no canonical-URL membership changes.)
                    if restored {
                        guard.ids_revision = guard.ids_revision.wrapping_add(1);
                    }
                    guard.bump_content_revision();
                }
            }
            if let Ok(mut guard) = self.state.lock() {
                guard.relinking.remove(&id);
            }
            self.request_persist_state();
            self.publish_snapshot();
            return Err(err);
        }
        if orphaned_meta {
            // A `cancel_remove` raced with the meta rewrite. Do not leave the freshly updated
            // `.leanget.meta` behind for a row that no longer exists. WHY: `remove_file` is disk
            // I/O; the callers are GPUI handlers, so run it on the blocking pool and never make
            // them wait (tracked deletion job, same pattern as `cancel_remove`).
            let identity = crate::io::atomic_fs::path_identity_no_reparse(&meta_path);
            self.spawn_tracked_deletions_identified_forced(vec![(meta_path, identity)]);
        }

        self.request_persist_state();
        self.publish_snapshot();
        self.schedule_queue();
        Ok(())
    }

    /// Replaces the URL on an inactive, non-completed download (e.g. an expired signed link) and
    /// queues it to resume against any existing `.part`/`.meta` data.
    pub fn update_url(
        self: &Arc<Self>,
        id: DownloadId,
        new_url: String,
    ) -> Result<(), EngineError> {
        self.replace_url_and_cookies(id, new_url, None)
    }

    /// Validates that a probed relink target supports byte-range resumption and matches the
    /// expected file size before resuming against existing partial data.
    pub(in crate::core) fn validate_relink_probe(
        probe: &ProbeResult,
        expected_total_bytes: Option<u64>,
    ) -> Result<(), EngineError> {
        if !probe.supports_ranges {
            return Err(EngineError::InvalidUrl(
                "relink target does not support range requests".to_string(),
            ));
        }
        if let Some(expected) = expected_total_bytes
            && probe.total_bytes != Some(expected)
        {
            return Err(EngineError::InvalidUrl(format!(
                "relink target size mismatch (expected {expected} bytes, got {:?})",
                probe.total_bytes
            )));
        }
        Ok(())
    }
}

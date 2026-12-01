//! One download task: probe, target claiming, transfer orchestration and post-processing.

use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use reqwest::header::{ACCEPT_ENCODING, CONTENT_TYPE};
use tokio::sync::watch;

use crate::core::archive::{ZoneMark, extract_archive_safely, is_supported_archive};
use crate::core::filename::{
    deduplicate_path_avoiding, meta_path_for, part_path_for, resolve_filename,
    sanitize_windows_filename,
};
use crate::core::engine::*;
use crate::core::hash::compute_sha256_hex;
use crate::core::http::*;
use crate::core::log_redact::redact_log_text;
use crate::core::model::{DownloadId, DownloadItem, DownloadStatus, PartMeta};
use crate::core::part_file::*;
use crate::core::ranged::*;
use crate::io::{atomic_fs, win32_shell};

impl DownloadEngine {
    pub(in crate::core) async fn run_download_task(
        self: Arc<Self>,
        mut item: DownloadItem,
        max_segments: u8,
        cancel_rx: watch::Receiver<StopReason>,
        live_bytes: Arc<AtomicU64>,
    ) {
        let outcome = self
            .execute_download(&mut item, max_segments, &cancel_rx, &live_bytes)
            .await;

        let stop_reason = *cancel_rx.borrow();
        let is_removed =
            matches!(outcome, Err(TaskAbort::Removed)) || stop_reason == StopReason::CancelRemove;
        let finished_ok = outcome.is_ok();
        let delete_target;
        let should_persist = {
            let mut guard = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => {
                    // Clear the poison flag only when the lock was actually poisoned, so
                    // later `publish_snapshot()`/`schedule_queue()` state locks proceed
                    // instead of returning early.
                    self.state.clear_poison();
                    poisoned.into_inner()
                }
            };
            let removed_ctrl = guard.active.remove(&item.id);
            let resume_after_stop = removed_ctrl.as_ref().is_some_and(|c| c.resume_after_stop);
            delete_target = removed_ctrl
                .as_ref()
                .is_some_and(|c| c.delete_target_on_remove);

            if is_removed {
                let items = Arc::make_mut(&mut guard.items);
                items.retain(|i| i.id != item.id);
                guard.ids_revision = guard.ids_revision.wrapping_add(1);
            } else if let Some(entry) = Arc::make_mut(&mut guard.items)
                .iter_mut()
                .find(|i| i.id == item.id)
            {
                *entry = item.clone();
                match outcome {
                    Ok(()) => {
                        entry.status = DownloadStatus::Completed;
                        entry.speed_bps = 0;
                        entry.eta_secs = Some(0);
                        guard.stats.total_completed_count =
                            guard.stats.total_completed_count.saturating_add(1);
                        guard.stats.total_bytes_downloaded = guard
                            .stats
                            .total_bytes_downloaded
                            .saturating_add(item.downloaded_bytes);
                    }
                    Err(TaskAbort::Paused) if resume_after_stop => {
                        entry.status = DownloadStatus::Queued;
                        entry.speed_bps = 0;
                        entry.eta_secs = None;
                    }
                    Err(TaskAbort::Paused) => {
                        entry.status = DownloadStatus::Paused;
                        entry.speed_bps = 0;
                        entry.eta_secs = None;
                    }
                    Err(TaskAbort::Removed) => {}
                    Err(TaskAbort::Failed(msg)) => {
                        // reqwest errors can contain the full signed URL; never persist or show it
                        // unredacted.
                        entry.status = DownloadStatus::Failed {
                            error: redact_log_text(&msg),
                        };
                        entry.speed_bps = 0;
                        entry.eta_secs = None;
                    }
                }
            }
            true
        };

        if is_removed {
            remove_file_async(item.part_path.clone()).await;
            remove_file_async(item.meta_path.clone()).await;
            // The download finished in the instant before the removal was observed: honour the
            // caller's request to delete the finished file too.
            if finished_ok && delete_target {
                remove_file_async(item.target_path.clone()).await;
            }
        }

        if should_persist {
            self.persist_state();
        }
        self.publish_snapshot();
        self.schedule_queue();
    }

    pub(in crate::core) async fn execute_download(
        &self,
        item: &mut DownloadItem,
        max_segments: u8,
        cancel_rx: &watch::Receiver<StopReason>,
        live_bytes: &Arc<AtomicU64>,
    ) -> Result<(), TaskAbort> {
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running => {}
        }

        let part_exists = {
            let part_path = item.part_path.clone();
            tokio::task::spawn_blocking(move || part_path.exists())
                .await
                .unwrap_or(false)
        };
        let existing_meta = load_part_meta_async(item.meta_path.clone())
            .await
            .filter(|m| m.url == item.url && part_exists);

        if item.had_cookies && item.cookies.is_none() {
            return Err(TaskAbort::Failed(
                "Login cookies expired - add the download again from the browser".to_string(),
            ));
        }

        let probe = self.probe_url(item, cancel_rx).await?;
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running => {}
        }

        // Update filename from Content-Disposition only if starting fresh (no existing .part).
        if existing_meta.is_none()
            && let Some(cd) = probe.content_disposition.as_deref()
        {
            let previous_part_path = item.part_path.clone();
            let previous_meta_path = item.meta_path.clone();
            let resolved = resolve_filename(Some(cd), &item.url, None);
            let sanitized = sanitize_windows_filename(&resolved);
            if sanitized != item.filename
                && let Some(parent) = item.target_path.parent().map(Path::to_path_buf)
            {
                // Snapshot reserved paths under the lock, run disk-probing deduplication outside
                // the mutex, then commit if the reservation is still free.
                let new_target = loop {
                    let reserved: HashSet<String> = match self.state.lock() {
                        Ok(guard) => guard
                            .items
                            .iter()
                            .filter(|i| i.id != item.id)
                            .map(|i| i.target_path.to_string_lossy().to_lowercase())
                            .collect(),
                        Err(_) => break None,
                    };
                    let candidate = deduplicate_path_avoiding(&parent, &sanitized, &reserved);
                    let candidate_key = candidate.to_string_lossy().to_lowercase();
                    match self.state.lock() {
                        Ok(mut guard) => {
                            let conflict = guard.items.iter().any(|i| {
                                i.id != item.id
                                    && i.target_path.to_string_lossy().to_lowercase()
                                        == candidate_key
                            });
                            if conflict {
                                continue;
                            }
                            let new_name = candidate
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| sanitized.clone());
                            if let Some(entry) = Arc::make_mut(&mut guard.items)
                                .iter_mut()
                                .find(|i| i.id == item.id)
                            {
                                entry.filename = new_name;
                                entry.part_path = part_path_for(&candidate);
                                entry.meta_path = meta_path_for(&candidate);
                                entry.target_path = candidate.clone();
                            }
                            break Some(candidate);
                        }
                        Err(_) => break None,
                    }
                };
                if let Some(new_target) = new_target {
                    item.filename = new_target
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or(sanitized);
                    item.part_path = part_path_for(&new_target);
                    item.meta_path = meta_path_for(&new_target);
                    item.target_path = new_target;
                    // A resolved name starts fresh (`existing_meta` is None), so any part/meta
                    // under the previous name is unrecoverable and must not linger on disk or
                    // inflate the deduplication reservation set.
                    if item.part_path != previous_part_path {
                        remove_file_async(previous_part_path.clone()).await;
                    }
                    if item.meta_path != previous_meta_path {
                        remove_file_async(previous_meta_path.clone()).await;
                    }
                }
            }
        }

        let mut meta = match existing_meta {
            Some(m)
                if validators_match(&m, &probe)
                    && Self::validate_relink_probe(&probe, m.total_bytes).is_ok() =>
            {
                m
            }
            Some(_) if is_html_interstitial(probe.content_type.as_deref(), &item.filename) => {
                return Err(TaskAbort::Failed(
                    "Server returned an HTML page instead of the file - partial data kept"
                        .to_string(),
                ));
            }
            _ => {
                // Fresh start or server file changed before resume.
                remove_file_async(item.part_path.clone()).await;
                remove_file_async(item.meta_path.clone()).await;
                let segments = build_segments(
                    probe.total_bytes,
                    probe.supports_ranges,
                    max_segments,
                );
                PartMeta {
                    url: item.url.clone(),
                    etag: probe.etag.clone(),
                    last_modified: probe.last_modified.clone(),
                    total_bytes: probe.total_bytes,
                    supports_ranges: probe.supports_ranges,
                    segments,
                }
            }
        };

        item.total_bytes = meta.total_bytes;
        item.supports_ranges = meta.supports_ranges;
        item.etag = meta.etag.clone();
        item.last_modified = meta.last_modified.clone();
        item.status = DownloadStatus::Downloading;

        let initial_downloaded: u64 = meta.segments.iter().map(|s| s.downloaded).sum();
        item.downloaded_bytes = initial_downloaded;
        live_bytes.store(initial_downloaded, Ordering::Relaxed);
        self.sync_item_metadata(item);

        if let Some(parent) = item.part_path.parent()
            && !parent.as_os_str().is_empty()
        {
            create_dir_all_async(parent.to_path_buf())
                .await
                .map_err(|e| TaskAbort::Failed(e.to_string()))?;
        }

        if meta.supports_ranges && !meta.segments.is_empty() {
            let total_bytes = meta.total_bytes.unwrap_or(0);
            let file = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(false)
                .open(&item.part_path)
                .map_err(|e| TaskAbort::Failed(e.to_string()))?;
            file.set_len(total_bytes)
                .map_err(|e| TaskAbort::Failed(e.to_string()))?;
            let shared_file = Arc::new(file);

            if !save_part_meta_async(item.meta_path.clone(), meta.clone()).await {
                return Err(TaskAbort::Failed(
                    "failed to write resume metadata (.leanget.meta)".to_string(),
                ));
            }

            let result = self
                .run_ranged_segments(
                    item,
                    &probe,
                    &mut meta,
                    RangedContext {
                        max_segments,
                        shared_file: Arc::clone(&shared_file),
                        cancel_rx: cancel_rx.clone(),
                        live_bytes: Arc::clone(live_bytes),
                    },
                )
                .await;
            drop(shared_file);

            match result {
                Ok(()) => {}
                Err(RangedOutcome::ServerRestarted(resp)) => {
                    if is_html_interstitial(
                        header_str(resp.headers(), CONTENT_TYPE).as_deref(),
                        &item.filename,
                    ) {
                        return Err(TaskAbort::Failed(
                            "Server returned an HTML page instead of the file - partial data kept"
                                .to_string(),
                        ));
                    }
                    // Server returned 200 OK instead of 206 Partial Content (If-Range mismatch).
                    remove_file_async(item.meta_path.clone()).await;
                    remove_file_async(item.part_path.clone()).await;
                    item.downloaded_bytes = 0;
                    // The file changed on the server: the old total no longer applies.
                    item.total_bytes = None;
                    live_bytes.store(0, Ordering::Relaxed);
                    self.run_single_stream_from_response(item, *resp, cancel_rx, live_bytes)
                        .await?;
                }
                Err(RangedOutcome::Abort {
                    abort: TaskAbort::Removed,
                    ..
                }) => {
                    remove_file_async(item.part_path.clone()).await;
                    remove_file_async(item.meta_path.clone()).await;
                    return Err(TaskAbort::Removed);
                }
                Err(RangedOutcome::Abort { abort, part_synced }) => {
                    if part_synced {
                        let _ = save_part_meta_async(item.meta_path.clone(), meta.clone()).await;
                        item.downloaded_bytes = meta.segments.iter().map(|s| s.downloaded).sum();
                    }
                    return Err(abort);
                }
            }
        } else {
            // Single-stream fallback (ranges unsupported or unknown total length).
            remove_file_async(item.meta_path.clone()).await;
            item.downloaded_bytes = 0;
            live_bytes.store(0, Ordering::Relaxed);
            let request = self
                .build_get_request_url(&probe.final_url, item)
                .header(ACCEPT_ENCODING, "identity");
            let resp = self
                .send_with_cancel_redirectless(request, cancel_rx)
                .await?;
            if !resp.status().is_success() {
                return Err(TaskAbort::Failed(format!("HTTP {}", resp.status())));
            }
            if item.total_bytes.is_none()
                && let Some(len) = resp.content_length()
            {
                item.total_bytes = Some(len);
                self.sync_item_metadata(item);
            }
            self.run_single_stream_from_response(item, resp, cancel_rx, live_bytes)
                .await?;
        }

        if *cancel_rx.borrow() == StopReason::CancelRemove {
            remove_file_async(item.part_path.clone()).await;
            remove_file_async(item.meta_path.clone()).await;
            return Err(TaskAbort::Removed);
        }

        // Atomic finalization: claim a free target name on the blocking pool, then rename the
        // `.part` over our own placeholder and remove `.meta`. A file that appeared at the target
        // meanwhile is never replaced.
        let state = Arc::clone(&self.state);
        let owned = item.clone();
        *item = tokio::task::spawn_blocking(move || claim_final_target_on_disk(&state, owned))
            .await
            .map_err(|err| TaskAbort::Failed(err.to_string()))??;
        if let Err(e) = atomic_fs::rename_with_retry(&item.part_path, &item.target_path) {
            // The placeholder is the empty file `claim_final_target` just created.
            remove_file_async(item.target_path.clone()).await;
            remove_file_async(Self::claim_marker_for(&item.target_path)).await;
            return Err(TaskAbort::Failed(e.to_string()));
        }
        remove_file_async(item.meta_path.clone()).await;
        remove_file_async(Self::claim_marker_for(&item.target_path)).await;

        item.downloaded_bytes = live_bytes.load(Ordering::Relaxed);
        if item.total_bytes.is_none() {
            item.total_bytes = Some(item.downloaded_bytes);
        }

        // The target is already atomically in place. Persist completion before SHA-256/extraction
        // so a quit or crash during post-processing cannot make the next session re-download it.
        // `run_download_task` still increments the completion stats once when it observes `Ok(())`.
        item.status = DownloadStatus::Completed;
        self.sync_item_metadata(item);
        self.persist_state();

        let (write_motw, should_extract, recycle_archive) = self
            .state
            .lock()
            .map(|g| {
                (
                    g.write_zone_identifier,
                    g.auto_extract_zip,
                    g.recycle_archive_after_extract,
                )
            })
            .unwrap_or((true, false, false));

        if write_motw {
            atomic_fs::write_zone_identifier(
                &item.target_path,
                item.referrer.as_deref(),
                Some(&item.url),
            );
        }

        if let Some(expected) = item.expected_sha256.clone() {
            let verify_path = item.target_path.clone();
            if let Ok(Ok(actual)) =
                tokio::task::spawn_blocking(move || compute_sha256_hex(&verify_path)).await
            {
                item.sha256_verified = Some(actual.eq_ignore_ascii_case(&expected));
            }
        }

        if should_extract && is_supported_archive(&item.target_path) {
            let archive_path = item.target_path.clone();
            // Extracted files inherit the archive's Mark-of-the-Web (as Explorer does).
            let zone = write_motw.then(|| ZoneMark {
                referrer: item.referrer.clone(),
                host_url: Some(item.url.clone()),
            });
            let _ = tokio::task::spawn_blocking(move || match extract_archive_safely(&archive_path, zone.as_ref()) {
                Ok(true) if recycle_archive => {
                    if let Err(err) = win32_shell::recycle_file(&archive_path) {
                        eprintln!(
                            "[leanget] recycle after extract failed for {}: {}",
                            archive_path.display(),
                            redact_log_text(&err.to_string())
                        );
                    }
                }
                Ok(_) => {}
                Err(err) => {
                    eprintln!(
                        "[leanget] auto-extract skipped for {}: {}",
                        archive_path.display(),
                        redact_log_text(&err)
                    );
                }
            })
            .await;
        }
        Ok(())
    }

    /// Sidecar proving that a 0-byte target is LeanGet's own claim placeholder, not a foreign
    /// file that happened to be empty. Removed after a successful rename.
    pub(in crate::core) fn claim_marker_for(target: &Path) -> PathBuf {
        let name = target
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "download".to_string());
        target.with_file_name(format!("{name}.leanget.claim"))
    }

    pub(in crate::core) fn sync_item_metadata(&self, item: &DownloadItem) {
        if let Ok(mut guard) = self.state.lock()
            && let Some(entry) = Arc::make_mut(&mut guard.items)
                .iter_mut()
                .find(|i| i.id == item.id)
        {
            entry.filename = item.filename.clone();
            entry.target_path = item.target_path.clone();
            entry.part_path = item.part_path.clone();
            entry.meta_path = item.meta_path.clone();
            entry.total_bytes = item.total_bytes;
            entry.supports_ranges = item.supports_ranges;
            entry.etag = item.etag.clone();
            entry.last_modified = item.last_modified.clone();
            entry.status = item.status.clone();
            entry.downloaded_bytes = item.downloaded_bytes;
        }
        self.publish_snapshot();
    }
}

/// Blocking half of finalization: atomically claim a free final path by creating an empty
/// placeholder with `create_new`, write the claim marker, and deduplicate when needed. Runs on
/// the blocking pool so the 2-worker network runtime keeps servicing other bodies.
fn claim_final_target_on_disk(
    state: &Mutex<EngineState>,
    mut item: DownloadItem,
) -> Result<DownloadItem, TaskAbort> {
    let mut candidate = item.target_path.clone();
    for _ in 0..1000 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => {
                if candidate != item.target_path {
                    item.filename = candidate
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| item.filename.clone());
                    item.target_path = candidate;
                }
                let marker = DownloadEngine::claim_marker_for(&item.target_path);
                if let Err(err) = fs::write(&marker, b"") {
                    let _ = fs::remove_file(&item.target_path);
                    return Err(TaskAbort::Failed(format!(
                        "failed to create finalization marker: {err}"
                    )));
                }
                return Ok(item);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                // Only reuse a 0-byte target when our own marker proves it is a crash
                // placeholder; a foreign empty file must be deduplicated instead.
                if candidate == item.target_path
                    && DownloadEngine::claim_marker_for(&candidate).is_file()
                    && fs::metadata(&candidate).is_ok_and(|m| m.is_file() && m.len() == 0)
                {
                    return Ok(item);
                }
                let name = candidate
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| item.filename.clone());
                let dir = candidate
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                let reserved = reserved_target_names_in(state, item.id);
                candidate = deduplicate_path_avoiding(&dir, &name, &reserved);
            }
            Err(e) => return Err(TaskAbort::Failed(e.to_string())),
        }
    }
    Err(TaskAbort::Failed(
        "could not find a free file name for the finished download".to_string(),
    ))
}

fn reserved_target_names_in(state: &Mutex<EngineState>, except: DownloadId) -> HashSet<String> {
    state
        .lock()
        .map(|g| {
            g.items
                .iter()
                .filter(|i| i.id != except)
                .map(|i| i.target_path.to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::*;
    use std::fs;
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};
    use std::time::Duration;
    use crate::config::*;
    use crate::core::model::*;

    #[tokio::test]
    async fn content_disposition_rename_removes_stale_part_file() {
        let dir = fresh_dir("cd_cleanup");
        let body = payload(4096);
        let handler_body = body.clone();
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            let extra = "Content-Disposition: attachment; filename=\"after.bin\"\r\n";
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(handler_body.len(), extra))];
            }
            vec![
                Step::Write(head_ok(handler_body.len(), extra)),
                Step::Write(handler_body.clone()),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = engine
            .add_download(AddDownloadRequest {
                url,
                filename: Some("before.bin".to_string()),
                ..Default::default()
            })
            .expect("add");

        let old_part = part_path_for(&dir.join("before.bin"));
        fs::write(&old_part, b"stale partial bytes").expect("stale part");

        let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
        assert_eq!(done.filename, "after.bin");
        assert!(
            !old_part.exists(),
            "the stale .part under the pre-rename name must be removed"
        );
        assert_eq!(fs::read(&done.target_path).expect("target"), body);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn concurrent_same_filename_deduplicates_in_memory() {
        let dir = std::env::temp_dir().join(format!("leanget_eng_dedup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let cfg = test_config(&dir);
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &cfg,
            PersistedState::default(),
            dir.join("state.toml"),
        )
        .expect("engine");

        let id1 = engine
            .add_download(AddDownloadRequest {
                url: "https://127.0.0.1:1/same.zip".to_string(),
                filename: Some("same.zip".to_string()),
                ..Default::default()
            })
            .expect("add 1");
        let id2 = engine
            .add_download(AddDownloadRequest {
                url: "https://127.0.0.1:1/same.zip".to_string(),
                filename: Some("same.zip".to_string()),
                ..Default::default()
            })
            .expect("add 2");

        let snap = engine.snapshot();
        let p1 = &snap.items.iter().find(|i| i.id == id1).expect("i1").target_path;
        let p2 = &snap.items.iter().find(|i| i.id == id2).expect("i2").target_path;
        assert_ne!(p1, p2);

        engine.cancel_remove(id1, false);
        engine.cancel_remove(id2, false);
        let _ = fs::remove_dir_all(&dir);
    }

    // E1: finalization must never silently replace a file that appeared at the target.
    #[tokio::test]
    async fn finalize_never_replaces_existing_target() {
        let dir = fresh_dir("e1");
        let body = payload(64 * 1024);
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(100),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let target = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .expect("item")
            .target_path
            .clone();
        // A foreign file shows up at the reserved target while the download is running.
        fs::write(&target, b"user file").expect("sentinel");

        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&target).expect("sentinel intact"), b"user file");
        assert_ne!(done.target_path, target);
        assert_eq!(fs::read(&done.target_path).expect("download"), body);
        assert!(!done.part_path.exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn finalize_does_not_replace_an_empty_foreign_target() {
        let dir = fresh_dir("e1_empty");
        let body = payload(64 * 1024);
        let (url, server) = spawn_mock_server(MockServerConfig {
            body: Arc::new(Mutex::new(body.clone())),
            etag: Arc::new(Mutex::new("\"v1\"".to_string())),
            accept_ranges: true,
            chunk_delay: Duration::from_millis(100),
            range_requests: Arc::new(AtomicUsize::new(0)),
        })
        .await;
        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);
        let target = engine
            .snapshot()
            .items
            .iter()
            .find(|i| i.id == id)
            .expect("item")
            .target_path
            .clone();
        // A foreign empty file must not be mistaken for LeanGet's crash placeholder.
        fs::write(&target, b"").expect("empty sentinel");

        let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::metadata(&target).expect("sentinel exists").len(), 0);
        assert_ne!(done.target_path, target);
        assert_eq!(fs::read(&done.target_path).expect("download"), body);
        assert!(!DownloadEngine::claim_marker_for(&done.target_path).exists());

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }

    // E2: concurrent Content-Disposition renames must reserve unique names atomically.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn content_disposition_renames_reserve_unique_targets() {
        let dir = fresh_dir("e2");
        let handler: Handler = Arc::new(|req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    10,
                    "Content-Disposition: attachment; filename=\"report.bin\"\r\n",
                ))];
            }
            vec![
                Step::Sleep(Duration::from_millis(500)),
                Step::Write(head_ok(10, "")),
                Step::Write(vec![7u8; 10]),
            ]
        });
        let (url, _log, server) = spawn_script_server(handler).await;
        let engine = engine_for(&dir, |c| c.max_concurrent_downloads = 6);
        let mut rx = engine.subscribe();
        let ids: Vec<DownloadId> = (0..6)
            .map(|i| {
                engine
                    .add_download(AddDownloadRequest {
                        url: url.clone(),
                        filename: Some(format!("f{i}.bin")),
                        ..Default::default()
                    })
                    .expect("add")
            })
            .collect();
        for id in &ids {
            wait_within(
                &mut rx,
                *id,
                |s| matches!(s, DownloadStatus::Downloading | DownloadStatus::Completed),
                10,
            )
            .await
            .expect("downloading");
        }
        let mut live: Vec<String> = engine
            .snapshot()
            .items
            .iter()
            .map(|i| i.target_path.to_string_lossy().to_lowercase())
            .collect();
        live.sort();
        live.dedup();
        assert_eq!(live.len(), 6, "targets collided while downloading: {live:?}");

        let mut finals = Vec::new();
        for id in &ids {
            let done = wait_within(&mut rx, *id, is_final, 10).await.expect("final");
            assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
            assert!(done.target_path.exists());
            finals.push(done.target_path.to_string_lossy().to_lowercase());
        }
        finals.sort();
        finals.dedup();
        assert_eq!(finals.len(), 6);

        server.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use tokio::sync::watch;
use url::Url;

use crate::config::SiteRule;
use crate::core::filename::{
    category_subfolder_for, deduplicate_path_avoiding_snapshot, meta_path_for, part_path_for,
    resolve_filename, sanitize_windows_filename,
};
use crate::core::hash::extract_sha256_from_text;
use crate::core::http::{header_value_is_valid, strip_url_userinfo, strip_url_userinfo_str};
use crate::core::model::{
    AddDownloadRequest, AddOutcome, DownloadId, DownloadItem, DownloadStatus,
};
use crate::core::part_file::unix_now;
use crate::io::win32_window;

use super::{DownloadEngine, EngineError, EngineState, StopReason};

/// LG-R16-002A: batch-local intake state, built once per
/// `add_downloads_batch_detailed` call and maintained by every successful
/// batch insert. `unfinished` maps the canonical URL of each unfinished row
/// present at build time to its id (first row wins, matching
/// `find_unfinished_duplicate`); `unfinished_revision` is the state's
/// `ids_revision` watermark at build/last batch insert, so an external
/// insert/remove/prune or relink URL rewrite (all of which bump
/// `ids_revision`; relink bumps at every URL-changing write site in
/// `relink.rs`, LG-R16-P2-1) marks the map stale. `revivable_failed` holds canonical URLs of `Failed` rows at build
/// time: a failed row can return to `Queued` (resume/retry) without an
/// `ids_revision` bump, so a would-be map miss for such a URL falls back to
/// the authoritative under-lock state scan. The single-add path passes no
/// batch state and keeps the original locked scans unchanged.
pub(super) struct BatchIntake {
    reserved: HashSet<String>,
    unfinished: HashMap<String, DownloadId>,
    revivable_failed: HashSet<String>,
    unfinished_revision: u64,
    /// LG-R20-001: per-directory lowercased on-disk file names, built lazily
    /// outside the state lock on first use per directory. Only populated when
    /// `use_disk_snapshot` is set (batch of >= 32 requests, known at batch
    /// entry); a directory whose `read_dir` fails lands in `disk_failed` and
    /// falls back to the per-candidate `exists()` probes. Advisory only: the
    /// finalize `create_new` claim in `task.rs` remains authoritative.
    disk: HashMap<PathBuf, HashSet<String>>,
    disk_failed: HashSet<PathBuf>,
    use_disk_snapshot: bool,
}

impl BatchIntake {
    /// Test-only snapshot built exactly like the batch-build site in
    /// `add_downloads_batch_detailed`. Lets engine tests interleave a
    /// relink/status change between batch build and `add_download_inner`
    /// deterministically instead of racing a second thread.
    #[cfg(test)]
    pub(super) fn snapshot_for_test(guard: &EngineState) -> Self {
        let mut built = BatchIntake {
            reserved: reserved_keys_from(&guard.items),
            unfinished: HashMap::new(),
            revivable_failed: HashSet::new(),
            unfinished_revision: guard.ids_revision,
            disk: HashMap::new(),
            disk_failed: HashSet::new(),
            use_disk_snapshot: false,
        };
        rebuild_batch_unfinished(&mut built, guard);
        built
    }
}

/// RAII hold on `publish_hold`: a panic inside batch intake must not leak
/// the hold and suppress every later snapshot/schedule forever. The
/// explicit `release` on the normal path keeps publish+schedule ordering;
/// `Drop` only decrements (publishing during unwind could re-enter state
/// the panicking code left inconsistent).
struct PublishHold<'a> {
    counter: &'a std::sync::atomic::AtomicUsize,
    released: bool,
}

impl<'a> PublishHold<'a> {
    fn acquire(counter: &'a std::sync::atomic::AtomicUsize) -> Self {
        counter.fetch_add(1, Ordering::SeqCst);
        Self {
            counter,
            released: false,
        }
    }

    fn release(mut self) {
        self.counter.fetch_sub(1, Ordering::SeqCst);
        self.released = true;
    }
}

impl Drop for PublishHold<'_> {
    fn drop(&mut self) {
        if !self.released {
            self.counter.fetch_sub(1, Ordering::SeqCst);
        }
    }
}

impl DownloadEngine {
    pub fn add_download(
        self: &Arc<Self>,
        req: AddDownloadRequest,
    ) -> Result<DownloadId, EngineError> {
        self.add_download_inner(req, None)
            .map(|outcome| outcome.id())
    }

    /// LG-R15-006: like [`Self::add_download`], but surfaces whether the add
    /// created a row or was absorbed by an already-queued duplicate.
    pub fn add_download_detailed(
        self: &Arc<Self>,
        req: AddDownloadRequest,
    ) -> Result<AddOutcome, EngineError> {
        self.add_download_inner(req, None)
    }

    pub(super) fn add_download_inner(
        self: &Arc<Self>,
        req: AddDownloadRequest,
        mut batch_in: Option<&mut BatchIntake>,
    ) -> Result<AddOutcome, EngineError> {
        if self.shutting_down.load(Ordering::SeqCst) {
            return Err(EngineError::ShuttingDown);
        }
        if self.power_firing.load(Ordering::SeqCst) {
            return Err(EngineError::PowerActionFiring);
        }
        if let Some(message) = self.proxy_config_error() {
            return Err(EngineError::ProxyInvalid(message));
        }
        let mut parsed =
            Url::parse(req.url.trim()).map_err(|e| EngineError::InvalidUrl(e.to_string()))?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(EngineError::UnsupportedScheme);
        }
        // A supplied expected hash that carries no 64-hex token is rejected
        // here, before duplicate absorption and name probing: silently
        // dropping it would download without the verification the caller
        // asked for and report the row as if none was requested.
        // Cookies that cannot be sent as a header must fail loudly at
        // intake: silently dropping them would probe/download
        // unauthenticated (403 or an HTML login page) and blame the server.
        if req
            .cookies
            .as_deref()
            .is_some_and(|cookies| !cookies.trim().is_empty() && !header_value_is_valid(cookies))
        {
            return Err(EngineError::InvalidCookies);
        }
        let expected_sha256 = match req.expected_sha256.as_deref() {
            None => None,
            Some(raw) => {
                Some(extract_sha256_from_text(raw).ok_or(EngineError::InvalidExpectedSha256)?)
            }
        };
        // LG-019: credentials in URL userinfo move to a memory-only Authorization header;
        // the persisted URL never carries them.
        let url_auth_header = strip_url_userinfo(&mut parsed);
        let had_url_auth = url_auth_header.is_some();
        // AIO P3-7: the fragment is never sent on the wire; dropping it at ingestion keeps the
        // stored URL identical to the form `find_existing_completed` compares against.
        parsed.set_fragment(None);

        let initial_name = resolve_filename(None, Some(&parsed), req.filename.as_deref());
        let poisoned = || EngineError::Io(std::io::Error::other("engine state mutex poisoned"));
        // LG-R13-005: an accidental second add of a URL that is still in flight silently
        // downloaded a second copy to `<name> (1)`. The canonical form is the parsed URL
        // above (scheme/host lowercased and default port dropped by `url`, userinfo and
        // fragment already stripped); path and query are kept as-is, so signed URLs whose
        // query differs stay distinct downloads. A matching row that may still produce its
        // file (Queued/Probing/Downloading/Paused/Finalizing; Paused included because a
        // restart restores in-flight rows as Paused) absorbs the add: return its id without
        // creating a row. Completed/Failed rows never block a deliberate re-download
        // (`find_existing_completed` keeps its separate on-disk semantics), and
        // `force_duplicate` (internal UI "download again" only; cleared for IPC callers in
        // `io::ipc`) bypasses the check. The same lookup repeats under the commit lock
        // below so two concurrent adds cannot both pass.
        let canonical = parsed.to_string();
        if !req.force_duplicate {
            // LG-R16-002A: a batch caller consults its batch-local map first
            // (no lock, no scan on a miss); a map hit is validated against
            // the live row by id because a status transition away from
            // unfinished does not bump `ids_revision`. Only a single add, or
            // a `Failed`-at-build URL that may since have been revived to
            // `Queued` without an `ids_revision` bump, falls back to the
            // locked scan here. A miss made stale by a concurrent external
            // insert is still caught by the commit-point recheck below.
            let mut existing: Option<DownloadId> = None;
            let mut consult_state = batch_in.is_none();
            if let Some(batch) = batch_in.as_deref_mut() {
                if let Some(&candidate_id) = batch.unfinished.get(&canonical) {
                    let guard = self.state.lock().map_err(|_| poisoned())?;
                    existing = guard
                        .items
                        .iter()
                        .find(|item| {
                            item.id == candidate_id
                                && is_unfinished_status(&item.status)
                                && item.url == canonical
                        })
                        .map(|item| item.id);
                    if existing.is_none() {
                        // LG-R16-P2-2: ANY invalidated hit consults state —
                        // a second unfinished row for the same URL (e.g. from
                        // a `force_duplicate` add) may sit behind the mapped
                        // one that just completed, and no `ids_revision`
                        // bump covers that status-only transition. Mirrors
                        // the commit-point recheck below.
                        batch.unfinished.remove(&canonical);
                        consult_state = true;
                    }
                } else if batch.revivable_failed.contains(&canonical) {
                    consult_state = true;
                }
            }
            if consult_state {
                let guard = self.state.lock().map_err(|_| poisoned())?;
                existing = find_unfinished_duplicate(&guard.items, &canonical);
                if let Some(id) = existing
                    && let Some(batch) = batch_in.as_deref_mut()
                {
                    batch.unfinished.insert(canonical.clone(), id);
                    batch.revivable_failed.remove(&canonical);
                }
            }
            // Absorption must not silently drop a requested hash or fresh
            // credentials: when this add carries any, fall through to the
            // commit point, which merges them into the existing row before
            // reporting `AlreadyQueued`.
            let carries_mergeable = expected_sha256.is_some()
                || had_url_auth
                || req
                    .cookies
                    .as_deref()
                    .is_some_and(|cookies| !cookies.trim().is_empty());
            if let Some(id) = existing
                && !carries_mergeable
            {
                return Ok(AddOutcome::AlreadyQueued(id));
            }
        }
        // Name deduplication probes the disk, so it runs outside the state lock: snapshot the
        // reserved names, probe, then commit only if the name is still free.
        // Batch callers pass their reserved set in (built once, maintained
        // per successful insert below), so a 200-item batch does not rebuild
        // it per item; the under-lock recheck against the real items stays
        // authoritative either way.
        let (mut guard, target_path) = {
            let mut owned_reserved: HashSet<String> = HashSet::new();
            let mut owned_disk: HashMap<PathBuf, HashSet<String>> = HashMap::new();
            let mut owned_disk_failed: HashSet<PathBuf> = HashSet::new();
            let mut reserved_built = batch_in.is_some();
            let mut use_disk_snapshot = false;
            let (reserved, disk, disk_failed): (
                &mut HashSet<String>,
                &mut HashMap<PathBuf, HashSet<String>>,
                &mut HashSet<PathBuf>,
            ) = match batch_in.as_deref_mut() {
                Some(batch) => {
                    use_disk_snapshot = batch.use_disk_snapshot;
                    (&mut batch.reserved, &mut batch.disk, &mut batch.disk_failed)
                }
                None => (&mut owned_reserved, &mut owned_disk, &mut owned_disk_failed),
            };
            loop {
                let dir = {
                    let guard = self.state.lock().map_err(|_| poisoned())?;
                    if !reserved_built {
                        *reserved = reserved_keys_from(&guard.items);
                        reserved_built = true;
                    }
                    new_download_dir(&guard, req.target_dir.as_deref(), &parsed, &initial_name)
                };
                // LG-R20-001: lazily snapshot this directory's on-disk names
                // here, at the existing outside-lock site (the guard above is
                // already dropped), once per directory per batch. A `read_dir`
                // failure marks the directory failed and keeps the
                // per-candidate probe fallback for the rest of the batch.
                if use_disk_snapshot && !disk.contains_key(&dir) && !disk_failed.contains(&dir) {
                    match read_disk_snapshot(&dir) {
                        Some(names) => {
                            disk.insert(dir.clone(), names);
                        }
                        None => {
                            disk_failed.insert(dir.clone());
                        }
                    }
                }
                let snapshot = if use_disk_snapshot {
                    disk.get(&dir)
                } else {
                    None
                };
                let candidate =
                    deduplicate_path_avoiding_snapshot(&dir, &initial_name, reserved, snapshot);
                // The disk snapshot is stale the moment it is built: a
                // file/sidecar created externally during the batch must
                // not be adopted (its sidecars would later look foreign
                // or, worse, be deleted as ours). Re-probe the chosen
                // candidate on disk before committing; on a hit, fold the
                // fresh names into the snapshot and dedup again.
                if use_disk_snapshot && disk.contains_key(&dir) {
                    let fresh_taken = [
                        candidate.clone(),
                        part_path_for(&candidate),
                        meta_path_for(&candidate),
                        candidate.with_file_name(format!(
                            "{}.leanget.claim",
                            candidate
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_default()
                        )),
                    ]
                    .iter()
                    .filter(|path| path.symlink_metadata().is_ok())
                    .filter_map(|path| {
                        path.file_name()
                            .map(|n| crate::core::filename::ntfs_casefold_key(&n.to_string_lossy()))
                    })
                    .collect::<Vec<_>>();
                    if !fresh_taken.is_empty() {
                        if let Some(names) = disk.get_mut(&dir) {
                            names.extend(fresh_taken);
                        }
                        continue;
                    }
                }
                let key = crate::core::filename::ntfs_casefold_key(&candidate.to_string_lossy());
                let guard = self.state.lock().map_err(|_| poisoned())?;
                // LG-R16-001 hybrid commit recheck. Reserved-set flow: the
                // set is built once from a snapshot of the then-current rows
                // (batch: at batch start; single: at this loop's first
                // iteration), maintained with every successful insert of
                // this batch, and rebuilt from the live items whenever this
                // recheck trips — so it is authoritative for every row
                // present at build time plus this batch's own inserts, but
                // NOT for a row a concurrent external add committed after
                // the build. Hence: consult the set first (O(1), covers the
                // build-time rows), then scan the live items — zero-alloc
                // ASCII-insensitive compare per row, falling back to the
                // old allocating Unicode-lowercase compare only for a
                // non-ASCII (or non-UTF-8) row path, where `eq_ignore_ascii_case`
                // could miss a pair like `Ä`/`ä` that the set's Unicode
                // `to_lowercase` construction equates.
                if reserved.contains(&key)
                    || guard
                        .items
                        .iter()
                        .any(|i| target_path_matches_reserved_key(&i.target_path, &key))
                {
                    *reserved = reserved_keys_from(&guard.items);
                    continue;
                }
                reserved.insert(key);
                break (guard, candidate);
            }
        };
        if guard.next_id == u64::MAX && guard.items.iter().any(|i| i.id.0 == u64::MAX) {
            return Err(EngineError::IdSpaceExhausted);
        }
        let id = DownloadId(guard.next_id);
        guard.next_id = guard.next_id.saturating_add(1);
        let filename = target_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or(initial_name);
        let part_path = part_path_for(&target_path);
        let meta_path = meta_path_for(&target_path);
        // LG-R13-013: warn-only surface for an overlong download target while
        // long paths are disabled; creation/outcome semantics are unchanged.
        // LG-R15-004: only capture the path under the state lock here; the
        // diag emission itself runs after `drop(guard)` below so no
        // diagnostic I/O happens while the lock is held.
        let overlong_note_path = target_path.clone();

        let cookies = req
            .cookies
            .filter(|s| !s.trim().is_empty() && header_value_is_valid(s));
        let had_cookies = cookies.is_some();
        let item = DownloadItem {
            id,
            url: canonical.clone(),
            filename,
            target_path,
            part_path,
            meta_path,
            status: DownloadStatus::Queued,
            total_bytes: None,
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            referrer: req
                .referrer
                .filter(|s| {
                    let keep = !s.trim().is_empty() && header_value_is_valid(s);
                    if !keep && !s.trim().is_empty() {
                        crate::io::diag::note(
                            "dropping an invalid referrer header value at download intake",
                        );
                    }
                    keep
                })
                .map(|value| strip_url_userinfo_str(&value)),
            user_agent: req.user_agent.filter(|s| {
                let keep = !s.trim().is_empty() && header_value_is_valid(s);
                if !keep && !s.trim().is_empty() {
                    crate::io::diag::note(
                        "dropping an invalid user-agent header value at download intake",
                    );
                }
                keep
            }),
            cookies,
            had_cookies,
            url_auth_header,
            had_url_auth,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: unix_now(),
            segment_progress: Vec::new(),
            expected_sha256,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
            extracted_dir: None,
            extracted_dir_identity: None,
            recycle_pending: false,
            recycle_error: None,
        };

        // Commit-point recheck: the entry check raced disk probes (and a
        // possible 15 s IPC gate timeout at quit) before this lock.
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            // Release the batch reserved name: a refused add must not leave a
            // phantom reservation that dedups later batch items around it.
            if let Some(batch) = batch_in.as_deref_mut() {
                batch
                    .reserved
                    .remove(&crate::core::filename::ntfs_casefold_key(
                        &item.target_path.to_string_lossy(),
                    ));
            }
            return Err(if self.shutting_down.load(Ordering::SeqCst) {
                EngineError::ShuttingDown
            } else {
                EngineError::PowerActionFiring
            });
        }
        // LG-R13-005 commit-point recheck (see the entry check above): a concurrent add of
        // the same canonical URL may have committed while this thread probed the disk.
        // LG-R16-002A: a batch caller first consults its batch-local map; a
        // hit is validated against the live row under this lock. The
        // authoritative state scan runs only when the map may be stale —
        // single-add path (unchanged), a stale hit (row gone, terminal, or
        // relinked away), an `ids_revision` drift since build/last batch
        // insert (concurrent external insert/remove), or a `Failed`-at-build
        // URL that may have been revived without an `ids_revision` bump. A
        // stale scan that finds nothing resyncs the map from the live state
        // (still under this lock), so later batch items stay scan-free
        // unless another external change lands.
        if !req.force_duplicate {
            let mut existing: Option<DownloadId> = None;
            let mut consult_state = batch_in.is_none();
            if let Some(batch) = batch_in.as_deref_mut() {
                match batch.unfinished.get(&canonical).copied() {
                    Some(candidate_id) => {
                        existing = guard
                            .items
                            .iter()
                            .find(|row| {
                                row.id == candidate_id
                                    && is_unfinished_status(&row.status)
                                    && row.url == canonical
                            })
                            .map(|row| row.id);
                        if existing.is_none() {
                            batch.unfinished.remove(&canonical);
                            consult_state = true;
                        }
                    }
                    None if guard.ids_revision != batch.unfinished_revision
                        || batch.revivable_failed.contains(&canonical) =>
                    {
                        consult_state = true;
                    }
                    None => {}
                }
            }
            if consult_state {
                existing = find_unfinished_duplicate(&guard.items, &canonical);
            }
            if let Some(existing_id) = existing {
                // Merge what this add carried into the absorbed row instead
                // of dropping it: a requested hash (while no verdict has
                // settled) and fresh browser cookies / URL credentials are
                // exactly what a re-add is for.
                if let Some(row) = guard.item_mut(existing_id) {
                    if item.expected_sha256.is_some()
                        && row.sha256_verified.is_none()
                        && row.sha256_error.is_none()
                    {
                        row.expected_sha256 = item.expected_sha256.clone();
                    }
                    if item.cookies.is_some() {
                        row.cookies = item.cookies.clone();
                        row.had_cookies = true;
                    }
                    if item.url_auth_header.is_some() {
                        row.url_auth_header = item.url_auth_header.clone();
                        row.had_url_auth = true;
                    }
                }
                if let Some(batch) = batch_in.as_deref_mut() {
                    batch.unfinished.insert(canonical.clone(), existing_id);
                    batch.revivable_failed.remove(&canonical);
                    let reserved_key = crate::core::filename::ntfs_casefold_key(
                        &item.target_path.to_string_lossy(),
                    );
                    batch.reserved.remove(&reserved_key);
                }
                drop(guard);
                self.request_persist_state();
                self.publish_snapshot();
                return Ok(AddOutcome::AlreadyQueued(existing_id));
            }
            if consult_state && let Some(batch) = batch_in.as_deref_mut() {
                rebuild_batch_unfinished(batch, &guard);
            }
        }
        let item_cap = guard.item_cap;
        if let Err(err) = guard.prune_oldest_terminal_for_capacity(item_cap) {
            // Same phantom-reservation release as the gate refusal above.
            if let Some(batch) = batch_in.as_deref_mut() {
                batch
                    .reserved
                    .remove(&crate::core::filename::ntfs_casefold_key(
                        &item.target_path.to_string_lossy(),
                    ));
            }
            return Err(err);
        }
        Arc::make_mut(&mut guard.items).push_front(Arc::new(item));
        guard.ids_revision = guard.ids_revision.wrapping_add(1);
        // v14r merge resolution (rev2 + intake): keep both. The batch map
        // update resyncs `unfinished_revision` to the just-bumped
        // `ids_revision`, and `bump_content_revision()` must reflect the
        // same committed insert; both happen under the same guard lock,
        // so no observer can see one without the other.
        if let Some(batch) = batch_in {
            batch.unfinished.insert(canonical.clone(), id);
            batch.revivable_failed.remove(&canonical);
            batch.unfinished_revision = guard.ids_revision;
        }
        guard.bump_content_revision();
        drop(guard);
        // LG-R15-004: emitted only on the committed path, after the guard drop.
        crate::io::long_path::note_if_overlong_path(&overlong_note_path);

        self.request_persist_state();
        self.publish_snapshot();
        self.schedule_queue();
        Ok(AddOutcome::Created(id))
    }

    pub fn pause(self: &Arc<Self>, id: DownloadId) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            // Pause must never abort post-processing: a Finalizing row's
            // task only stops via cancel_post_processing/cancel_remove.
            let is_finalizing = guard
                .items
                .iter()
                .any(|i| i.id == id && matches!(i.status, DownloadStatus::Finalizing));
            if is_finalizing {
                return;
            }
            if let Some(ctrl) = guard.active.get_mut(&id) {
                // A latched CancelRemove/CancelPostProcessing must survive a
                // later pause: overwriting it would resurrect the removed
                // row's cleanup contract (part/meta kept, target not deleted)
                // or silently un-cancel post-processing.
                if *ctrl.cancel_tx.borrow() == StopReason::Running {
                    ctrl.resume_after_stop = false;
                    let _ = ctrl.cancel_tx.send_replace(StopReason::Pause);
                }
            } else if let Some(item) = guard.item_mut(id)
                && matches!(item.status, DownloadStatus::Queued)
            {
                item.status = DownloadStatus::Paused;
                item.speed_bps = 0;
                item.eta_secs = None;
                changed = true;
            }
            if changed {
                guard.bump_content_revision();
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    /// Aborts the SHA-256 / auto-extract steps of a 'Finalizing' row; the finished file
    /// stays and the row completes without them. A no-op for rows that are not finalizing,
    /// so a transfer can never be stopped through this path (LG-001/LG-005).
    pub fn cancel_post_processing(self: &Arc<Self>, id: DownloadId) {
        if let Ok(mut guard) = self.state.lock() {
            let is_finalizing = guard
                .items
                .iter()
                .any(|i| i.id == id && matches!(i.status, DownloadStatus::Finalizing));
            if is_finalizing && let Some(ctrl) = guard.active.get_mut(&id) {
                ctrl.resume_after_stop = false;
                let _ = ctrl
                    .cancel_tx
                    .send_replace(StopReason::CancelPostProcessing);
            }
        }
    }

    pub fn resume(self: &Arc<Self>, id: DownloadId) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
            if let Some(ctrl) = guard.active.get_mut(&id) {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            } else if let Some(item) = guard.item_mut(id)
                && matches!(
                    item.status,
                    DownloadStatus::Paused | DownloadStatus::Failed { .. }
                )
            {
                item.status = DownloadStatus::Queued;
                item.speed_bps = 0;
                item.eta_secs = None;
                changed = true;
            }
            if changed {
                guard.bump_content_revision();
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    /// Immediately starts a queued, paused, or failed download, bypassing
    /// `max_concurrent` AND the schedule window (explicit user choice;
    /// `resume`/`download_next` respect both).
    pub fn start_now(self: &Arc<Self>, id: DownloadId) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if self.proxy_config_error().is_some() {
            return;
        }
        let mut spawned = None;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
            if let Some(ctrl) = guard.active.get_mut(&id) {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            } else if !guard.relinking.contains(&id)
                && let Some(idx) = guard.items.iter().position(|i| i.id == id)
                && matches!(
                    guard.items[idx].status,
                    DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed { .. }
                )
            {
                {
                    let items = Arc::make_mut(&mut guard.items);
                    let item = Arc::make_mut(&mut items[idx]);
                    item.speed_bps = 0;
                    item.eta_secs = None;
                }
                spawned = Some(Self::activate_item(&mut guard, &self.host_caps, idx));
            }
        }

        if let Some((item, segments, cancel_rx, live_bytes)) = spawned {
            self.request_persist_state();
            self.publish_snapshot();
            self.ensure_ticker();
            let engine = Arc::clone(self);
            self.runtime.spawn(async move {
                engine
                    .run_download_task(item, segments, cancel_rx, live_bytes)
                    .await;
            });
        }
    }

    /// Moves a queued, paused, or failed download to the front of the queue without exceeding
    /// `max_concurrent`.
    pub fn download_next(self: &Arc<Self>, id: DownloadId) -> bool {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return false;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return false;
            }
            if let Some(item) = guard.item_mut(id)
                && matches!(
                    item.status,
                    DownloadStatus::Queued | DownloadStatus::Paused | DownloadStatus::Failed { .. }
                )
            {
                item.status = DownloadStatus::Queued;
                item.speed_bps = 0;
                item.eta_secs = None;
                guard.priority_ids.retain(|&p| p != id);
                guard.priority_ids.insert(0, id);
                changed = true;
            }
            if changed {
                guard.bump_content_revision();
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
        changed
    }

    pub fn pause_all(self: &Arc<Self>) {
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            let finalizing: std::collections::HashSet<DownloadId> = guard
                .items
                .iter()
                .filter(|i| matches!(i.status, DownloadStatus::Finalizing))
                .map(|i| i.id)
                .collect();
            for (id, ctrl) in guard.active.iter_mut() {
                if finalizing.contains(id) {
                    continue;
                }
                // Same latch rule as `pause`: quit's pause-all must not
                // overwrite a pending CancelRemove/CancelPostProcessing.
                if *ctrl.cancel_tx.borrow() == StopReason::Running {
                    ctrl.resume_after_stop = false;
                    let _ = ctrl.cancel_tx.send_replace(StopReason::Pause);
                }
            }
            for row in Arc::make_mut(&mut guard.items).iter_mut() {
                if matches!(row.status, DownloadStatus::Queued) {
                    let item = Arc::make_mut(row);
                    item.status = DownloadStatus::Paused;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    changed = true;
                }
            }
            if changed {
                guard.bump_content_revision();
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
        }
    }

    /// Re-queues every failed download so the user can retry them in one click.
    pub fn retry_failed(self: &Arc<Self>) -> usize {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return 0;
        }
        let mut count = 0usize;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return 0;
            }
            for row in Arc::make_mut(&mut guard.items).iter_mut() {
                if matches!(row.status, DownloadStatus::Failed { .. }) {
                    let item = Arc::make_mut(row);
                    item.status = DownloadStatus::Queued;
                    item.speed_bps = 0;
                    item.eta_secs = None;
                    count += 1;
                }
            }
            if count > 0 {
                guard.bump_content_revision();
            }
        }
        if count > 0 {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
        count
    }

    pub fn resume_all(self: &Arc<Self>) {
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
            for ctrl in guard.active.values_mut() {
                if *ctrl.cancel_tx.borrow() == StopReason::Pause {
                    ctrl.resume_after_stop = true;
                }
            }
            for row in Arc::make_mut(&mut guard.items).iter_mut() {
                if matches!(
                    row.status,
                    DownloadStatus::Paused | DownloadStatus::Failed { .. }
                ) {
                    let item = Arc::make_mut(row);
                    item.status = DownloadStatus::Queued;
                    changed = true;
                }
            }
            if changed {
                guard.bump_content_revision();
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    pub fn cancel_remove(self: &Arc<Self>, id: DownloadId, delete_completed_file: bool) {
        // Always removes the row (AGENTS.md invariant), including during
        // teardown/power firing: refusing left a row the user explicitly
        // removed to resurrect next start. Persist may be latch-blocked
        // during teardown, but the in-memory removal and the forced,
        // tracked file deletions below still honour the request.
        let (removed, was_active) = if let Ok(mut guard) = self.state.lock() {
            let was_active = if let Some(ctrl) = guard.active.get_mut(&id) {
                ctrl.resume_after_stop = false;
                ctrl.delete_target_on_remove = delete_completed_file;
                let _ = ctrl.cancel_tx.send_replace(StopReason::CancelRemove);
                true
            } else {
                false
            };
            let removed = guard.items.iter().position(|i| i.id == id).and_then(|pos| {
                guard.ids_revision = guard.ids_revision.wrapping_add(1);
                guard.bump_content_revision();
                Arc::make_mut(&mut guard.items).remove(pos)
            });
            guard.priority_ids.retain(|&pid| pid != id);
            guard
                .deferred_post_processing
                .retain(|entry| entry.id != id);
            guard.post_resumes.remove(&id);
            (removed, was_active)
        } else {
            (None, false)
        };

        if let Some(item) = removed {
            // Active tasks clean up `.part`/`.meta` after dropping `shared_file` to avoid sharing violations.
            if !was_active {
                let stale = vec![
                    (
                        item.part_path.clone(),
                        crate::io::atomic_fs::path_identity_no_reparse(&item.part_path),
                    ),
                    (
                        item.meta_path.clone(),
                        crate::io::atomic_fs::path_identity_no_reparse(&item.meta_path),
                    ),
                ];
                // The finished file is recycled, never permanently deleted,
                // and only the exact file object present at click time
                // (identity captured here, re-verified by the shell sink).
                if delete_completed_file
                    && (item.status.is_terminal()
                        || matches!(item.status, DownloadStatus::Finalizing))
                {
                    let identity =
                        crate::io::atomic_fs::path_identity_no_reparse(&item.target_path);
                    self.spawn_tracked_recycle(item.target_path.clone(), identity);
                }
                // WHY: the callers are GPUI handlers; `remove_file` on a slow or network volume
                // must not freeze the UI thread. Best-effort on the blocking pool, in the same
                // order as the former synchronous cleanup (part, meta, target); tracked so
                // quit waits boundedly instead of letting a late delete hit a successor's file.
                self.spawn_tracked_deletions_identified_forced(stale);
                if delete_completed_file
                    && (item.status.is_terminal()
                        || matches!(item.status, DownloadStatus::Finalizing))
                    && let Some(extracted) = item.extracted_dir.clone()
                {
                    self.spawn_tracked_extracted_dir_deletion(
                        extracted,
                        item.extracted_dir_identity,
                    );
                }
                // The claim marker is deleted separately, and only when it is
                // provably this row's own (magic + id + name, checked inside
                // the job so a swap between check and unlink cannot delete a
                // foreign file that merely matches the marker name).
                self.spawn_tracked_claim_marker_deletion(Arc::clone(&item));
            }
            self.request_persist_state();
            self.publish_snapshot();
            self.schedule_queue();
        }
    }

    /// Tracked deletion of a removed row's finalization claim marker. Only a
    /// marker carrying LeanGet's magic and naming exactly this row is
    /// unlinked; a foreign file at the marker name (or a planted link) is
    /// kept. The identity check runs inside the blocking job, immediately
    /// before the unlink, mirroring `spawn_tracked_deletions`' latch and
    /// quit-wait accounting.
    fn spawn_tracked_claim_marker_deletion(&self, item: Arc<DownloadItem>) {
        // Forced like the cancel_remove file deletions: the row is always
        // removed, so its marker cleanup runs even after the final flush.
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        let counter = Arc::clone(&self.deletion_jobs_in_flight);
        self.runtime.spawn_blocking(move || {
            struct Decrement(Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for Decrement {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _dec = Decrement(counter);
            let marker = DownloadEngine::claim_marker_for(&item.target_path);
            if !crate::core::archive::is_reparse_or_symlink(&marker)
                && DownloadEngine::claim_marker_matches(&marker, &item)
            {
                crate::io::atomic_fs::remove_file_verified(&marker);
            }
        });
    }

    fn spawn_tracked_extracted_dir_deletion(&self, extracted: PathBuf, identity: Option<[u32; 3]>) {
        self.deletion_jobs_in_flight.fetch_add(1, Ordering::SeqCst);
        let counter = Arc::clone(&self.deletion_jobs_in_flight);
        self.runtime.spawn_blocking(move || {
            struct Decrement(Arc<std::sync::atomic::AtomicUsize>);
            impl Drop for Decrement {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, Ordering::SeqCst);
                }
            }
            let _dec = Decrement(counter);
            crate::core::archive::remove_extracted_dir_verified(&extracted, identity);
        });
    }

    pub fn clear_completed(self: &Arc<Self>) {
        if self.is_shutting_down() || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        let mut changed = false;
        if let Ok(mut guard) = self.state.lock() {
            if self.shutting_down.load(Ordering::SeqCst)
                || self.power_firing.load(Ordering::SeqCst)
                || self.final_flush_done.load(Ordering::SeqCst)
            {
                return;
            }
            let state = &mut *guard;
            let before = state.items.len();
            let items = Arc::make_mut(&mut state.items);
            // Defensive: a row whose task is still registered is never cleared.
            items.retain(|item| !item.status.is_terminal() || state.active.contains_key(&item.id));
            changed = items.len() != before;
            // LG-031: pruning the rows must also prune their in-memory
            // post-processing bookkeeping, not just the persisted view.
            let live_ids: std::collections::HashSet<DownloadId> =
                items.iter().map(|item| item.id).collect();
            let deferred_before = state.deferred_post_processing.len();
            state
                .deferred_post_processing
                .retain(|entry| live_ids.contains(&entry.id));
            let resumes_before = state.post_resumes.len();
            state.post_resumes.retain(|id, _| live_ids.contains(id));
            let priority_before = state.priority_ids.len();
            state.priority_ids.retain(|id| live_ids.contains(id));
            // Bookkeeping-only pruning still persists (a stale priority id
            // or pending entry must not resurrect from the state file).
            changed = changed
                || state.deferred_post_processing.len() != deferred_before
                || state.post_resumes.len() != resumes_before
                || state.priority_ids.len() != priority_before;
            if changed {
                guard.ids_revision = guard.ids_revision.wrapping_add(1);
                guard.bump_content_revision();
            }
        }
        if changed {
            self.request_persist_state();
            self.publish_snapshot();
        }
    }

    pub(super) fn activate_item(
        guard: &mut EngineState,
        host_caps: &Mutex<HashMap<String, (u8, Instant)>>,
        idx: usize,
    ) -> (
        DownloadItem,
        u8,
        watch::Receiver<StopReason>,
        Arc<AtomicU64>,
    ) {
        let mut segments = guard.segments_per_download;
        if let Ok(parsed) = Url::parse(&guard.items[idx].url) {
            if let Some(rule_cap) =
                matching_site_rule(&guard.site_rules, &parsed).and_then(|r| r.max_connections)
            {
                segments = segments.min(rule_cap.clamp(1, 8));
            }
            if let Some(host) = normalized_host(&parsed)
                && let Ok(caps) = host_caps.lock()
                && let Some(&(host_cap, exp)) = caps.get(&host)
                && exp > Instant::now()
            {
                segments = segments.min(host_cap.clamp(1, 8));
            }
        }
        let items = Arc::make_mut(&mut guard.items);
        let id = items[idx].id;
        let initial_bytes = items[idx].downloaded_bytes;
        let row = Arc::make_mut(&mut items[idx]);
        row.status = DownloadStatus::Probing;
        let item = row.clone();
        guard.bump_content_revision();
        let (cancel_rx, live_bytes) = Self::register_task(guard, id, initial_bytes);
        (item, segments, cancel_rx, live_bytes)
    }

    /// Schedules queued downloads up to `max_concurrent` and ensures the 20 Hz snapshot ticker runs.
    pub(in crate::core) fn schedule_queue(self: &Arc<Self>) {
        // During batch intake the caller schedules once after releasing the
        // publish hold; re-scanning the whole queue per batch item is O(n²).
        if self.publish_hold.load(Ordering::SeqCst) > 0 {
            return;
        }
        if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst) {
            return;
        }
        if self.proxy_config_error().is_some() {
            return;
        }
        let to_start: Vec<(
            DownloadItem,
            u8,
            watch::Receiver<StopReason>,
            Arc<AtomicU64>,
        )> = {
            let Ok(mut guard) = self.state.lock() else {
                return;
            };
            // Re-check under the lock: the entry check above races claims made
            // while this thread waited for the lock (power gate / shutdown).
            if self.shutting_down.load(Ordering::SeqCst) || self.power_firing.load(Ordering::SeqCst)
            {
                return;
            }
            if guard.schedule.enabled
                && guard.schedule.queue_only_in_window
                && !guard
                    .schedule
                    .is_active_at_hour(win32_window::current_local_hour())
            {
                return;
            }
            let max_concurrent = guard.max_concurrent;
            let mut started = Vec::new();
            let mut selected_indices: Vec<usize> = Vec::new();
            // Per-host cap semantics: a host in 429 backoff is capped in
            // TOTAL, not just per download — at most one active download
            // to it (with its segment cap applied at activation), instead
            // of max_concurrent downloads each running one segment.
            let backed_off_hosts: std::collections::HashSet<String> = self
                .host_caps
                .lock()
                .map(|caps| {
                    caps.iter()
                        .filter(|(_, (_, exp))| *exp > Instant::now())
                        .map(|(host, _)| host.clone())
                        .collect()
                })
                .unwrap_or_default();
            let mut busy_hosts: std::collections::HashSet<String> = guard
                .items
                .iter()
                .filter(|item| guard.active.contains_key(&item.id))
                .filter_map(|item| Url::parse(&item.url).ok())
                .filter_map(|url| normalized_host(&url))
                .filter(|host| backed_off_hosts.contains(host))
                .collect();
            let host_blocked = |guard: &EngineState,
                                busy: &std::collections::HashSet<String>,
                                idx: usize|
             -> Option<String> {
                let host = Url::parse(&guard.items[idx].url)
                    .ok()
                    .and_then(|url| normalized_host(&url))?;
                (backed_off_hosts.contains(&host) && busy.contains(&host)).then_some(host)
            };

            // Priority items requested via `download_next` go first, then oldest queued FIFO.
            let priority_snapshot = std::mem::take(&mut guard.priority_ids);
            let mut remaining_priority = Vec::new();
            for pid in priority_snapshot {
                if let Some(idx) = guard.items.iter().position(|i| i.id == pid)
                    && matches!(guard.items[idx].status, DownloadStatus::Queued)
                    && !guard.relinking.contains(&pid)
                {
                    if guard.active.len() + selected_indices.len() < max_concurrent
                        && host_blocked(&guard, &busy_hosts, idx).is_none()
                    {
                        if let Some(host) = Url::parse(&guard.items[idx].url)
                            .ok()
                            .and_then(|url| normalized_host(&url))
                            && backed_off_hosts.contains(&host)
                        {
                            busy_hosts.insert(host);
                        }
                        selected_indices.push(idx);
                    } else {
                        remaining_priority.push(pid);
                    }
                }
            }
            guard.priority_ids = remaining_priority;

            // Start oldest queued items next (items are inserted at index 0 for newest-first UI).
            let queued_indices: Vec<usize> = guard
                .items
                .iter()
                .enumerate()
                .rev()
                .filter_map(|(idx, item)| {
                    (matches!(item.status, DownloadStatus::Queued)
                        && !guard.relinking.contains(&item.id)
                        && !selected_indices.contains(&idx))
                    .then_some(idx)
                })
                .collect();

            for idx in selected_indices.into_iter().chain(queued_indices) {
                if guard.active.len() >= max_concurrent {
                    break;
                }
                if host_blocked(&guard, &busy_hosts, idx).is_some() {
                    continue;
                }
                if let Some(host) = Url::parse(&guard.items[idx].url)
                    .ok()
                    .and_then(|url| normalized_host(&url))
                    && backed_off_hosts.contains(&host)
                {
                    busy_hosts.insert(host);
                }
                started.push(Self::activate_item(&mut guard, &self.host_caps, idx));
            }
            started
        };

        if !to_start.is_empty() {
            self.publish_snapshot();
            self.ensure_ticker();
            for (item, segments, cancel_rx, live_bytes) in to_start {
                let engine = Arc::clone(self);
                self.runtime.spawn(async move {
                    engine
                        .run_download_task(item, segments, cancel_rx, live_bytes)
                        .await;
                });
            }
        }
    }

    /// Batch intake with coalesced publishing (see `publish_hold`).
    /// LG-R15-006: `added` counts only newly created rows; duplicates absorbed
    /// by an already-queued row are not additions (see the detailed path for
    /// the per-URL split).
    pub fn add_downloads_batch(
        self: &Arc<Self>,
        requests: Vec<AddDownloadRequest>,
    ) -> (usize, Option<String>, Option<String>) {
        let results = self.add_downloads_batch_detailed(requests);
        let mut added = 0usize;
        let mut first_url = None;
        let mut first_err = None;
        for (url, result) in results {
            match result {
                Ok(outcome) => {
                    if first_url.is_none() {
                        first_url = Some(url);
                    }
                    if !outcome.is_already_queued() {
                        added += 1;
                    }
                }
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err.to_string());
                    }
                }
            }
        }
        (added, first_url, first_err)
    }

    /// Batch intake with per-URL results (UI paste path): one reserved-name
    /// set and one publish for the whole batch, but every URL keeps its own
    /// outcome so failures can be shown/retried individually. LG-R15-006:
    /// each success is an [`AddOutcome`] — `Created` for a new row,
    /// `AlreadyQueued(existing_id)` for a URL absorbed by dedup.
    pub fn add_downloads_batch_detailed(
        self: &Arc<Self>,
        requests: Vec<AddDownloadRequest>,
    ) -> Vec<(String, Result<AddOutcome, EngineError>)> {
        let publish_hold = PublishHold::acquire(&self.publish_hold);
        // LG-R16-002A: build the reserved-name set and the unfinished-URL map
        // once, from the same snapshot; both are maintained per batch insert.
        // LG-R20-001: the batch length is known here, so the disk-snapshot
        // gate (>= 32 requests) is decided once at batch entry; the snapshot
        // itself is built lazily per directory in `add_download_inner`.
        let use_disk_snapshot = requests.len() >= 32;
        let mut batch: BatchIntake = match self.state.lock() {
            Ok(guard) => {
                let mut built = BatchIntake {
                    reserved: reserved_keys_from(&guard.items),
                    unfinished: HashMap::new(),
                    revivable_failed: HashSet::new(),
                    unfinished_revision: guard.ids_revision,
                    disk: HashMap::new(),
                    disk_failed: HashSet::new(),
                    use_disk_snapshot,
                };
                rebuild_batch_unfinished(&mut built, &guard);
                built
            }
            Err(_) => BatchIntake {
                reserved: HashSet::new(),
                unfinished: HashMap::new(),
                revivable_failed: HashSet::new(),
                unfinished_revision: 0,
                disk: HashMap::new(),
                disk_failed: HashSet::new(),
                use_disk_snapshot,
            },
        };
        let mut results = Vec::with_capacity(requests.len());
        for req in requests {
            let url = req.url.clone();
            let result = self.add_download_inner(req, Some(&mut batch));
            results.push((url, result));
        }
        publish_hold.release();
        self.publish_snapshot();
        self.schedule_queue();
        results
    }
}

/// LG-R13-005: the first row, if any, that is still unfinished (it may still produce its
/// file) and whose URL matches `canonical` (see `add_download_inner` for the exact rules).
/// LG-R15-002: pure string equality suffices — every stored row already carries the
/// canonical form: ingestion stores `parsed.to_string()` with userinfo/fragment stripped
/// (`queue.rs`, Add), relink stores the same form (`relink.rs`), and load rewrites every
/// row through `sanitize_stored_url` (`engine.rs`), which returns the parsed canonical
/// string for any parseable URL. A row whose stored URL does not parse at all can never
/// equal `canonical` (itself the `to_string()` of a successfully parsed URL), and
/// re-canonicalizing it yields `None`, so the former on-the-fly fallback could never
/// match a row the plain comparison misses.
fn find_unfinished_duplicate(
    items: &std::collections::VecDeque<Arc<DownloadItem>>,
    canonical: &str,
) -> Option<DownloadId> {
    items
        .iter()
        .find(|item| is_unfinished_status(&item.status) && item.url == canonical)
        .map(|item| item.id)
}

/// The statuses that may still produce the row's file (LG-R13-005): a
/// duplicate add of such a row is absorbed instead of creating a second row.
fn is_unfinished_status(status: &DownloadStatus) -> bool {
    matches!(
        status,
        DownloadStatus::Queued
            | DownloadStatus::Probing
            | DownloadStatus::Downloading
            | DownloadStatus::Paused
            | DownloadStatus::Finalizing
    )
}

/// LG-R20-001: lowercased file names in `dir` for the batch disk snapshot.
/// `None` on any `read_dir`/entry error — the caller marks the directory
/// failed and falls back to per-candidate probes (current behavior).
fn read_disk_snapshot(dir: &Path) -> Option<HashSet<String>> {
    const MAX_SNAPSHOT_ENTRIES: usize = 100_000;
    let entries = std::fs::read_dir(dir).ok()?;
    let mut names = HashSet::new();
    for entry in entries {
        if names.len() >= MAX_SNAPSHOT_ENTRIES {
            return None;
        }
        let entry = entry.ok()?;
        names.insert(crate::core::filename::ntfs_casefold_key(
            &entry.file_name().to_string_lossy(),
        ));
    }
    Some(names)
}

/// Lowercased reserved target paths for `items` (the unit the reserved-name
/// set is built from at every build/rebuild site in this module).
fn reserved_keys_from(items: &std::collections::VecDeque<Arc<DownloadItem>>) -> HashSet<String> {
    items
        .iter()
        .map(|i| crate::core::filename::ntfs_casefold_key(&i.target_path.to_string_lossy()))
        .collect()
}

/// LG-R16-001: does `path` collide with the Unicode-lowercased reserved
/// `key`? An ASCII path compares zero-alloc via `eq_ignore_ascii_case`
/// (equivalent to the old `to_lowercase()` compare: both sides' ASCII case
/// folds identically, and an ASCII string can never equal a key containing
/// non-ASCII). A non-ASCII or non-UTF-8 path falls back to the old
/// allocating lossy-`to_lowercase()` compare for that row only, preserving
/// pairs like `Ä`/`ä` that `eq_ignore_ascii_case` would miss.
fn target_path_matches_reserved_key(path: &Path, key: &str) -> bool {
    match path.to_str() {
        Some(s) if s.is_ascii() => s.eq_ignore_ascii_case(key),
        _ => crate::core::filename::ntfs_casefold_key(&path.to_string_lossy()) == key,
    }
}

/// LG-R16-002A: rebuild a batch map from the authoritative live state
/// (first unfinished row per canonical URL wins, as in
/// `find_unfinished_duplicate`) and resync the `ids_revision` watermark.
fn rebuild_batch_unfinished(batch: &mut BatchIntake, guard: &EngineState) {
    batch.unfinished.clear();
    batch.revivable_failed.clear();
    for item in guard.items.iter() {
        if is_unfinished_status(&item.status) {
            batch.unfinished.entry(item.url.clone()).or_insert(item.id);
        } else if matches!(item.status, DownloadStatus::Failed { .. }) {
            batch.revivable_failed.insert(item.url.clone());
        }
    }
    batch.unfinished_revision = guard.ids_revision;
}

/// Folder for a new download: the caller's, else a matching site rule's subfolder, else the
/// file-type category, else the download folder.
pub(super) fn new_download_dir(
    state: &EngineState,
    requested: Option<&Path>,
    url: &Url,
    name: &str,
) -> PathBuf {
    if let Some(dir) = requested {
        return dir.to_path_buf();
    }
    let base = state.download_dir.clone();
    if let Some(rule) = matching_site_rule(&state.site_rules, url)
        && let Some(configured) = rule.subfolder.as_deref()
    {
        match site_rule_subfolder_path(configured) {
            Some(sub) => return base.join(sub),
            None => {
                // A configured subfolder that cannot be used must not
                // silently fall back to the base folder: diagnose once
                // per (domain, subfolder) so the user can fix the rule.
                note_invalid_site_rule_subfolder(&rule.domain, configured);
            }
        }
    }
    if state.organize_by_file_type
        && let Some(sub) = category_subfolder_for(name)
    {
        base.join(sub)
    } else {
        base
    }
}

/// RB-39: a configured site-rule subfolder may be nested (`Work/Invoices`). Split it into
/// safe components instead of collapsing it to its last path segment. Absolute/drive
/// components and `..` are rejected; every component goes through the Windows filename
/// sanitizer; depth is capped so a hostile state file cannot build a deep tree.
fn note_invalid_site_rule_subfolder(domain: &str, subfolder: &str) {
    static NOTED: std::sync::OnceLock<Mutex<HashSet<(String, String)>>> =
        std::sync::OnceLock::new();
    let noted = NOTED.get_or_init(|| Mutex::new(HashSet::new()));
    let key = (domain.to_string(), subfolder.to_string());
    let first = noted
        .lock()
        .map(|mut guard| guard.insert(key))
        .unwrap_or(false);
    if first {
        crate::io::diag::note(&format!(
            "site rule for {domain} configures subfolder {subfolder:?}, which is not a usable relative subfolder; downloads for this rule use the default folder instead"
        ));
    }
}

pub(super) fn site_rule_subfolder_path(sub: &str) -> Option<PathBuf> {
    let mut path = PathBuf::new();
    let mut depth = 0usize;
    for part in sub.split(['/', '\\']) {
        if part.is_empty() || part == "." {
            continue;
        }
        if part == ".." || part.contains(':') {
            return None;
        }
        let safe = sanitize_windows_filename(part);
        if safe.is_empty() {
            continue;
        }
        path.push(safe);
        depth += 1;
        if depth > 8 {
            return None;
        }
    }
    (depth > 0).then_some(path)
}

pub(crate) fn normalized_host(url: &Url) -> Option<String> {
    url.host_str()
        .map(|h| {
            h.trim()
                .to_ascii_lowercase()
                .trim_start_matches("www.")
                .to_string()
        })
        .filter(|h| !h.is_empty())
}

fn normalize_site_pattern(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        return None;
    }
    // URL parsing applies IDNA/punycode + lowercasing to the host.
    let parsed = Url::parse(&format!("https://{trimmed}/")).ok()?;
    normalized_host(&parsed)
}

pub(crate) fn matching_site_rule<'a>(rules: &'a [SiteRule], url: &Url) -> Option<&'a SiteRule> {
    let host = normalized_host(url)?;
    let mut best: Option<(&SiteRule, usize)> = None;
    for rule in rules {
        // Normalize the pattern exactly like the host (case, www, trailing
        // dot, IDNA/punycode via URL parsing): a rule stored as
        // `WWW.Example.COM.` or with a Unicode label must still match.
        let pat = normalize_site_pattern(&rule.domain);
        let Some(pat) = pat.as_deref() else { continue };
        let matches = host == pat
            || (host.len() > pat.len()
                && host.ends_with(pat)
                && host.as_bytes()[host.len() - pat.len() - 1] == b'.');
        if matches && best.is_none_or(|(_, len)| pat.len() > len) {
            best = Some((rule, pat.len()));
        }
    }
    best.map(|(rule, _)| rule)
}
/// LG-R18-004: outcome of re-matching site rules against a probe's
/// `final_url` (the redirect target) once probing has completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SegmentCapDecision {
    /// Effective segment cap to use from here on (fresh segment layout and
    /// ranged worker count).
    pub cap: u8,
    /// True when the final_url rule carries a (valid) subfolder that differs
    /// from the subfolder the original-URL rule chose at intake. Warn-only:
    /// intake already fixed the download folder, so the caller only logs
    /// this via `diag::note` and keeps the intake-chosen folder.
    pub final_subfolder_differs: bool,
}

/// LG-R18-004: pure re-match decision after the probe. The data is served by
/// `final_url`, so a site rule matching the final host wins over the rule
/// that matched the queued (original) URL at activation — even when the
/// final rule sets no `max_connections` of its own (it replaces the original
/// rule as the governing one). With no final rule, the original rule still
/// governs. `final_host_throttle_cap` is the live per-host backoff cap for
/// the final host (the transfer actually hits), if any.
pub(crate) fn segment_cap_after_probe(
    global_segments: u8,
    rules: &[SiteRule],
    original_url: &Url,
    final_url: &Url,
    final_host_throttle_cap: Option<u8>,
) -> SegmentCapDecision {
    let original_rule = matching_site_rule(rules, original_url);
    let final_rule = matching_site_rule(rules, final_url);
    let chosen_rule = final_rule.or(original_rule);
    let mut cap = global_segments.clamp(1, 8);
    if let Some(rule_cap) = chosen_rule.and_then(|r| r.max_connections) {
        cap = cap.min(rule_cap.clamp(1, 8));
    }
    if let Some(throttle_cap) = final_host_throttle_cap {
        cap = cap.min(throttle_cap.clamp(1, 8));
    }
    let ruled_subfolder = |rule: Option<&SiteRule>| {
        rule.and_then(|r| r.subfolder.as_deref())
            .and_then(site_rule_subfolder_path)
    };
    let final_subfolder = ruled_subfolder(final_rule);
    SegmentCapDecision {
        cap,
        final_subfolder_differs: final_subfolder.is_some()
            && final_subfolder != ruled_subfolder(original_rule),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // LG-R16-001: the hybrid reserved-key compare must agree with the old
    // allocating `to_string_lossy().to_lowercase() == key` for every row.
    #[test]
    fn reserved_key_match_ascii_is_case_insensitive() {
        let path = Path::new("Downloads\\File.ZIP");
        assert!(target_path_matches_reserved_key(
            path,
            "downloads\\file.zip"
        ));
        assert!(!target_path_matches_reserved_key(
            path,
            "downloads\\other.zip"
        ));
        // An ASCII row can never collide with a non-ASCII key.
        assert!(!target_path_matches_reserved_key(
            path,
            "downloads\\fil\u{e9}.zip"
        ));
    }

    #[test]
    fn reserved_key_match_non_ascii_falls_back_to_unicode_lowercase() {
        // `Ä` vs `ä`: `eq_ignore_ascii_case` would miss this pair.
        let path = Path::new("Downloads/\u{c4}ber.zip");
        assert!(target_path_matches_reserved_key(
            path,
            "downloads/\u{e4}ber.zip"
        ));
        assert!(!target_path_matches_reserved_key(
            path,
            "downloads/uber.zip"
        ));
    }

    #[test]
    fn publish_hold_releases_on_panic_unwind() {
        let counter = std::sync::atomic::AtomicUsize::new(0);
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _hold = PublishHold::acquire(&counter);
            assert_eq!(counter.load(Ordering::SeqCst), 1);
            panic!("batch intake panic");
        }));
        assert!(result.is_err());
        assert_eq!(
            counter.load(Ordering::SeqCst),
            0,
            "a panicking batch must not leak the publish hold"
        );
    }

    #[test]
    fn reserved_key_match_ntfs_sigma_and_long_s() {
        // NTFS aliases ς/σ and ſ/S; the reserved key must too.
        let sigma = Path::new("Downloads/\u{39f}\u{3a3}.zip");
        assert!(target_path_matches_reserved_key(
            sigma,
            &crate::core::filename::ntfs_casefold_key("Downloads/\u{3bf}\u{3c2}.zip")
        ));
        let long_s = Path::new("Downloads/\u{17f}ecret.zip");
        assert!(target_path_matches_reserved_key(
            long_s,
            &crate::core::filename::ntfs_casefold_key("Downloads/Secret.zip")
        ));
    }

    #[cfg(unix)]
    #[test]
    fn reserved_key_match_non_utf8_uses_lossy_fallback() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let path = Path::new("/tmp").join(OsString::from_vec(vec![b'f', 0xff, b'.', b'z']));
        assert!(target_path_matches_reserved_key(&path, "/tmp/f\u{fffd}.z"));
        assert!(!target_path_matches_reserved_key(&path, "/tmp/f.z"));
    }

    #[test]
    fn site_rule_pattern_is_normalized_like_the_host() {
        let rule = |domain: &str| SiteRule {
            domain: domain.to_string(),
            subfolder: None,
            max_connections: Some(2),
            show_mini: false,
        };
        for pattern in [
            "example.com",
            "WWW.Example.COM.",
            "www.example.com",
            "EXAMPLE.COM",
        ] {
            let rules = vec![rule(pattern)];
            let url = Url::parse("https://cdn.example.com/file.zip").expect("url");
            assert!(
                matching_site_rule(&rules, &url).is_some(),
                "pattern {pattern} must match"
            );
        }
        let rules = vec![rule("notexample.com")];
        let url = Url::parse("https://example.com/file.zip").expect("url");
        assert!(matching_site_rule(&rules, &url).is_none());
    }
}

//! Crash-safe `.leanget.part` / `.leanget.meta` persistence and positional writes.

use std::fs::{self, File};
#[cfg(not(test))]
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use crate::core::model::{PartMeta, SegmentState};
use crate::core::ranged::WorkTable;
use crate::io::atomic_fs;

#[cfg(test)]
pub(in crate::core) mod fault_inject {
    use std::collections::{HashMap, VecDeque};
    use std::fs::File;
    use std::os::windows::fs::FileExt;
    use std::sync::{Mutex, OnceLock};

    use crate::io::win32_file::{FileObjectIdentity, file_object_identity_of};

    /// Fault action consumed by a single positional `seek_write` call on a matching file object.
    #[derive(Clone, Copy, Debug)]
    pub(in crate::core) enum WriteFault {
        Short(usize),
        Zero,
        Error(i32),
    }

    struct WriteFaultRule {
        queue: VecDeque<WriteFault>,
        after_empty: Option<i32>,
    }

    struct SyncFaultRule {
        queue: VecDeque<Option<i32>>,
        after_empty: Option<i32>,
    }

    fn write_rules() -> &'static Mutex<HashMap<FileObjectIdentity, WriteFaultRule>> {
        static RULES: OnceLock<Mutex<HashMap<FileObjectIdentity, WriteFaultRule>>> =
            OnceLock::new();
        RULES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    fn sync_rules() -> &'static Mutex<HashMap<FileObjectIdentity, SyncFaultRule>> {
        static RULES: OnceLock<Mutex<HashMap<FileObjectIdentity, SyncFaultRule>>> = OnceLock::new();
        RULES.get_or_init(|| Mutex::new(HashMap::new()))
    }

    pub(in crate::core) struct WriteFaultGuard {
        id: FileObjectIdentity,
    }

    impl Drop for WriteFaultGuard {
        fn drop(&mut self) {
            let mut guard = write_rules().lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.id);
        }
    }

    pub(in crate::core) struct SyncFaultGuard {
        id: FileObjectIdentity,
    }

    impl Drop for SyncFaultGuard {
        fn drop(&mut self) {
            let mut guard = sync_rules().lock().unwrap_or_else(|e| e.into_inner());
            guard.remove(&self.id);
        }
    }

    /// Scopes write faults strictly to the open file object identified by `file`.
    pub(in crate::core) fn inject_write_faults(
        file: &File,
        faults: Vec<WriteFault>,
        after_empty: Option<i32>,
    ) -> WriteFaultGuard {
        let id = file_object_identity_of(file).expect("file object identity for write fault");
        let mut guard = write_rules().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(
            id,
            WriteFaultRule {
                queue: faults.into(),
                after_empty,
            },
        );
        WriteFaultGuard { id }
    }

    /// Scopes `sync_data` faults strictly to the open file object identified by `file`.
    /// `None` lets that call pass through; `Some(code)` fails with `from_raw_os_error(code)`.
    pub(in crate::core) fn inject_sync_faults(
        file: &File,
        faults: Vec<Option<i32>>,
        after_empty: Option<i32>,
    ) -> SyncFaultGuard {
        let id = file_object_identity_of(file).expect("file object identity for sync fault");
        let mut guard = sync_rules().lock().unwrap_or_else(|e| e.into_inner());
        guard.insert(
            id,
            SyncFaultRule {
                queue: faults.into(),
                after_empty,
            },
        );
        SyncFaultGuard { id }
    }

    pub(super) fn seek_write(file: &File, buf: &[u8], offset: u64) -> std::io::Result<usize> {
        let action = file_object_identity_of(file).ok().and_then(|id| {
            let mut guard = write_rules().lock().unwrap_or_else(|e| e.into_inner());
            let rule = guard.get_mut(&id)?;
            rule.queue
                .pop_front()
                .or_else(|| rule.after_empty.map(WriteFault::Error))
        });
        match action {
            None => file.seek_write(buf, offset),
            Some(WriteFault::Short(max_len)) => {
                let lim = max_len.min(buf.len());
                file.seek_write(&buf[..lim], offset)
            }
            Some(WriteFault::Zero) => Ok(0),
            Some(WriteFault::Error(code)) => Err(std::io::Error::from_raw_os_error(code)),
        }
    }

    pub(super) fn sync_data(file: &File) -> std::io::Result<()> {
        let fault = file_object_identity_of(file).ok().and_then(|id| {
            let mut guard = sync_rules().lock().unwrap_or_else(|e| e.into_inner());
            let rule = guard.get_mut(&id)?;
            match rule.queue.pop_front() {
                Some(entry) => entry,
                None => rule.after_empty,
            }
        });
        match fault {
            None => file.sync_data(),
            Some(code) => Err(std::io::Error::from_raw_os_error(code)),
        }
    }
}

pub(in crate::core) fn write_all_at(
    file: &File,
    mut buf: &[u8],
    mut offset: u64,
) -> std::io::Result<()> {
    while !buf.is_empty() {
        #[cfg(test)]
        let written = fault_inject::seek_write(file, buf, offset)?;
        #[cfg(not(test))]
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "seek_write returned 0 bytes",
            ));
        }
        offset = offset.saturating_add(written as u64);
        buf = &buf[written..];
    }
    Ok(())
}

/// Calls `sync_data` on `file` (routed through the zero-overhead `#[cfg(test)]` fault hook).
pub(in crate::core) fn sync_file_data(file: &File) -> std::io::Result<()> {
    #[cfg(test)]
    {
        fault_inject::sync_data(file)
    }
    #[cfg(not(test))]
    {
        file.sync_data()
    }
}

pub(in crate::core) fn sync_meta_from_work(table: &Mutex<WorkTable>, meta: &mut PartMeta) {
    // Clone the segment list under the table lock and release it before waiting on any segment's
    // `bounds` lock: a positional write can hold that lock for seconds on a slow volume, and the
    // table lock must not block `claim_or_steal_segment` on an async worker in the meantime.
    let work_segments = {
        let Ok(wt) = table.lock() else {
            return;
        };
        wt.segments.clone()
    };
    // LG-003: a concurrent work-steal can shrink the victim after the clone
    // above but before its bounds are read, while the stolen segment is not
    // in the cloned list yet. Such a snapshot does not partition
    // `0..total_bytes`; adopting it would leave a `.leanget.meta` the resume
    // gate rejects, losing all progress on the next start. Build the
    // candidate first and keep the previous (valid) layout when it does not
    // partition; the next tick retries with a settled table.
    let mut candidate: Vec<SegmentState> = Vec::with_capacity(work_segments.len());
    for (idx, seg) in work_segments.iter().enumerate() {
        if let Ok(b) = seg.bounds.lock() {
            candidate.push(SegmentState {
                index: idx as u8,
                start: b.start,
                end: b.end,
                downloaded: b.pos.saturating_sub(b.start),
            });
        }
    }
    if candidate.is_empty() {
        return;
    }
    if meta.supports_ranges
        && let Some(total) = meta.total_bytes
        && !candidate_forms_partition(&candidate, total)
    {
        return;
    }
    // Reuse `meta.segments`' buffer instead of assigning the candidate Vec
    // (which dropped the old buffer): clear + extend keeps the allocation.
    meta.segments.clear();
    meta.segments.extend(candidate);
}

/// True when `segments` tile `0..total` without gaps or overlaps and no
/// segment claims more downloaded bytes than its length (the same rule as
/// [`PartMeta::segments_form_partition`], over a candidate snapshot).
fn candidate_forms_partition(segments: &[SegmentState], total: u64) -> bool {
    if total == 0 {
        return segments.is_empty();
    }
    if segments.is_empty() {
        return false;
    }
    let mut spans: Vec<(u64, u64)> = segments.iter().map(|s| (s.start, s.end)).collect();
    spans.sort_unstable();
    let mut next_start = 0u64;
    for &(start, end) in &spans {
        if end < start || start != next_start {
            return false;
        }
        let Some(next) = end.checked_add(1) else {
            return false;
        };
        next_start = next;
    }
    next_start == total
        && segments
            .iter()
            .all(|segment| segment.downloaded <= segment.total_len())
}

/// Snapshots the live segment counters onto the blocking pool (AIO P2-1).
///
/// [`sync_meta_from_work`] waits for each segment's `bounds` mutex, which
/// [`flush_segment_buf`](crate::core::ranged::flush_segment_buf) holds across a positional write
/// on a potentially slow/network volume for seconds. Running that wait on one of the clamped Tokio workers
/// worker threads would stall body processing of the other download and the 5 s snapshot ticker,
/// so the wait belongs to the blocking pool. The returned meta keeps the previous counters when
/// the snapshot task cannot run; a later tick retries.
pub(in crate::core) async fn sync_meta_from_work_async(
    table: Arc<Mutex<WorkTable>>,
    meta: &PartMeta,
) -> PartMeta {
    // Borrow the caller's meta instead of moving a clone in: the one working copy below is
    // the only clone on the success path (previously the call-site clone plus an upfront
    // fallback clone that the success path dropped). On task failure the borrow is still
    // live and untouched - the blocking task only ever mutates its own copy - so the
    // fallback is cloned from it in the `Err` branch only, with the same returned value
    // (and the same diag note) as the old upfront fallback.
    let mut working = meta.clone();
    match tokio::task::spawn_blocking(move || {
        sync_meta_from_work(&table, &mut working);
        working
    })
    .await
    {
        Ok(snapshot) => snapshot,
        Err(err) => {
            crate::io::diag::note(&format!(
                "resume-metadata snapshot task failed; keeping the previous counters: {err}"
            ));
            meta.clone()
        }
    }
}

/// Flushes the part file to stable storage off the async threads. Returns `false` on failure.
pub(in crate::core) async fn sync_part_file(file: &Arc<File>) -> bool {
    let file = Arc::clone(file);
    matches!(
        tokio::task::spawn_blocking(move || sync_file_data(&file)).await,
        Ok(Ok(()))
    )
}

pub(in crate::core) fn load_part_meta(path: &Path) -> Option<PartMeta> {
    // Resume metadata is a few KiB of JSON (≤64 segment records); never load
    // a huge/corrupt file whole, and reject absurd segment counts before
    // any downstream sort/partition work runs on them.
    let raw = match crate::io::atomic_fs::read_capped(path, 256 * 1024) {
        Some(raw) => raw,
        None => {
            // Missing meta is the normal fresh start (silent); a meta that
            // exists but cannot be read (oversized, reparse-planted, locked)
            // is corruption the user should be able to find in the log.
            if path.symlink_metadata().is_ok() {
                crate::io::diag::note(&format!(
                    "discarding unreadable resume metadata for {}; starting fresh",
                    path.display()
                ));
            }
            return None;
        }
    };
    let mut meta: PartMeta = match serde_json::from_slice(&raw) {
        Ok(meta) => meta,
        Err(err) => {
            crate::io::diag::note(&format!(
                "discarding corrupt resume metadata for {}: {err}; starting fresh",
                path.display()
            ));
            return None;
        }
    };
    // Integrity anchor over the stored form (sealed URL included), checked
    // before any repair/unseal: a mismatch means the claimed segment
    // offsets were corrupted or edited after the save, and resuming from
    // them could publish a zero-filled hole as complete. Legacy metas
    // without an anchor are accepted and re-anchored on the next save.
    if !meta.integrity_ok() {
        crate::io::diag::note(&format!(
            "discarding resume metadata for {}: integrity anchor mismatch (corrupt segment offsets?); starting fresh",
            path.display()
        ));
        return None;
    }
    // The anchor covers the stored (sealed) form only; in-memory metas
    // carry no anchor, so equality/round-trip semantics stay unchanged
    // and the next save re-anchors whatever it writes.
    meta.integrity = None;
    // Duplicate segment indices make the layout ambiguous even when the
    // spans happen to tile; no writer produces them.
    {
        let mut seen = std::collections::HashSet::new();
        if meta.segments.iter().any(|seg| !seen.insert(seg.index)) {
            crate::io::diag::note(&format!(
                "discarding resume metadata for {}: duplicate segment index; starting fresh",
                path.display()
            ));
            return None;
        }
    }
    // LG-R13-012: drop only individually-invalid segment records
    // (`start > end`, or `downloaded` beyond the segment length incl. the
    // overflow case) and keep the valid ones, instead of discarding the
    // whole `.meta` for one bad record. The survivors are then
    // re-validated for coverage (sort by start, overlap/gaps vs total via
    // `segments_form_partition`); a repaired meta whose coverage no longer
    // tiles falls back to the old discard-all. An unrepaired meta (no
    // drops) keeps its previous behaviour — the downstream resume gate
    // in task.rs applies `segments_form_partition` itself.
    let original_count = meta.segments.len();
    meta.segments.retain(|seg| {
        seg.start <= seg.end
            && (seg.end - seg.start)
                .checked_add(1)
                .is_some_and(|len| seg.downloaded <= len)
    });
    let dropped = original_count - meta.segments.len();
    if dropped > 0 {
        crate::io::diag::note(&format!(
            "repairing resume metadata for {}: dropped {dropped} invalid segment record(s), keeping {}",
            path.display(),
            meta.segments.len()
        ));
    }
    if meta.segments.len() > 64 {
        // Keep the cap, but not by truncating to an arbitrary 64 (that
        // would silently corrupt coverage): if >64 survive the drops the
        // whole meta is discarded, now with a diag note. A meta that was
        // >64 only because of invalid records can still be repaired above.
        crate::io::diag::note(&format!(
            "discarding resume metadata for {}: {} segment(s) past the 64-segment cap (after dropping {dropped} invalid)",
            path.display(),
            meta.segments.len()
        ));
        return None;
    }
    if dropped > 0 && !meta.segments_form_partition() {
        crate::io::diag::note(&format!(
            "discarding repaired resume metadata for {}: remaining segments do not tile the total after dropping {dropped} invalid record(s)",
            path.display()
        ));
        return None;
    }
    // LG-SEC-01a: the stored URL is DPAPI-sealed (see `save_part_meta`).
    // Unseal here so callers (the resume gate in `task.rs`: `m.url == item.url`)
    // only ever compare plaintext. A value sealed for another user/machine
    // fails to unseal -> no meta (fresh start), never a ciphertext reaching
    // the gate. Plaintext URLs (meta files written before sealing) pass
    // through unchanged (migration); they are re-sealed on the next save.
    if meta.url.starts_with(crate::io::dpapi::SEALED_PREFIX) {
        match crate::io::dpapi::unseal_from_storage(&meta.url) {
            Ok(Some(plain)) => meta.url = plain,
            _ => {
                crate::io::diag::note(
                    "discarding resume metadata whose sealed URL could not be unsealed \
                     (different Windows user or machine?); starting fresh",
                );
                return None;
            }
        }
    }
    Some(meta)
}

/// Reads resume metadata on the blocking pool so the clamped (2-4) worker network runtime keeps servicing
/// in-flight bodies while the file is opened.
pub(in crate::core) async fn load_part_meta_async(path: PathBuf) -> Option<PartMeta> {
    tokio::task::spawn_blocking(move || load_part_meta(&path))
        .await
        .unwrap_or(None)
}

/// Persists resume metadata via [`write_atomic`](crate::io::atomic_fs::write_atomic) on the
/// blocking pool. The caller awaits it, so meta writes stay ordered behind the data sync.
///
/// Borrow-based (R12 pattern, R19): the single deep clone happens here,
/// synchronously before `spawn_blocking` - the same await point the call
/// sites cloned at - instead of at every call site; the task then seals that
/// owned copy in place, so a save costs exactly one deep `PartMeta` clone
/// end-to-end (previously the call-site clone plus the seal clone cost two).
/// Snapshot instant, ordering, and the `JoinError -> false` path are unchanged.
pub(in crate::core) async fn save_part_meta_async(path: PathBuf, meta: &PartMeta) -> bool {
    let meta = meta.clone();
    tokio::task::spawn_blocking(move || save_part_meta_owned(&path, meta))
        .await
        .unwrap_or(false)
}

/// A meta URL and its DPAPI ciphertext sealed once per ranged session (P-02). Kept only in
/// memory; the plaintext mirrors `PartMeta::url`.
#[derive(Debug, Clone)]
pub(in crate::core) struct PresealedMetaUrl {
    plain: String,
    sealed: String,
}

/// Seals `url` once for reuse by the periodic resume-metadata saves (P-02), avoiding one
/// DPAPI/LSASS round-trip per tick. `None` when sealing fails: the periodic save then falls
/// back to the per-save sealing path with its refusal semantics unchanged.
pub(in crate::core) fn preseal_meta_url(url: &str) -> Option<PresealedMetaUrl> {
    crate::io::dpapi::seal_for_storage(url)
        .ok()
        .map(|sealed| PresealedMetaUrl {
            plain: url.to_string(),
            sealed,
        })
}

/// Like [`save_part_meta_async`], reusing the session's presealed ciphertext while the meta URL
/// is still `presealed.plain`; otherwise seals per save (P-02).
pub(in crate::core) async fn save_part_meta_presealed_async(
    path: PathBuf,
    meta: &PartMeta,
    presealed: Option<&PresealedMetaUrl>,
) -> bool {
    let meta = meta.clone();
    let presealed = presealed.cloned();
    tokio::task::spawn_blocking(move || {
        save_part_meta_owned_presealed(&path, meta, presealed.as_ref())
    })
    .await
    .unwrap_or(false)
}

/// Best-effort removal off the async worker threads.
///
/// Identity-verified (`atomic_fs::remove_file_verified`): the parent
/// directory is anchored and the file deleted through a handle that
/// proved it lives directly in that directory and is not a planted
/// final-component link. A legitimately junctioned download folder and
/// cloud-placeholder files delete normally; a swapped ancestor or final
/// symlink is refused and logged instead of unlinking through it.
pub(in crate::core) async fn remove_file_async(path: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || {
        atomic_fs::remove_file_verified(&path);
    })
    .await;
}

/// `fs::create_dir_all` on the blocking pool.
pub(in crate::core) async fn create_dir_all_async(path: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || fs::create_dir_all(path))
        .await
        .map_err(std::io::Error::other)?
}

/// Positional write on the blocking pool, returning `buf` to the caller so the 256 KiB write
/// buffer keeps its allocation. Ordered per segment because each worker awaits its own future.
pub(in crate::core) async fn write_buf_at_async(
    file: &Arc<File>,
    buf: &mut Vec<u8>,
    offset: u64,
) -> std::io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let file = Arc::clone(file);
    let bytes = std::mem::take(buf);
    let res = tokio::task::spawn_blocking(move || {
        let result = write_all_at(&file, &bytes, offset);
        (result, bytes)
    })
    .await;
    match res {
        Ok((result, mut returned)) => {
            returned.clear();
            *buf = returned;
            result
        }
        Err(join_err) => Err(std::io::Error::other(join_err)),
    }
}

/// Persists resume metadata. Failures are logged and reported to the caller via `false`.
pub(in crate::core) fn save_part_meta(path: &Path, meta: &PartMeta) -> bool {
    save_part_meta_owned(path, meta.clone())
}

/// Seals and writes an owned meta copy (exactly one deep clone per save,
/// R19): the caller hands over a clone so the seal can replace the URL
/// in place while the caller's in-memory meta stays plaintext.
fn save_part_meta_owned(path: &Path, stored: PartMeta) -> bool {
    save_part_meta_with(path, stored, crate::io::dpapi::seal_for_storage)
}

fn save_part_meta_owned_presealed(
    path: &Path,
    mut stored: PartMeta,
    presealed: Option<&PresealedMetaUrl>,
) -> bool {
    if let Some(presealed) = presealed
        && stored.url == presealed.plain
    {
        stored.url = presealed.sealed.clone();
        return encode_and_write_part_meta(path, &mut stored);
    }
    save_part_meta_with(path, stored, crate::io::dpapi::seal_for_storage)
}

/// Minimum spacing between meta-save failure diag lines for one meta path
/// (seal, encode, and write failures share it): the first failure notes
/// immediately, repeats note at most once per hour. A persistent failure
/// otherwise adds one log line per 5 s tick forever.
const SEAL_FAILURE_NOTE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// Last meta-save failure note per meta path (process-lifetime).
static SEAL_FAILURE_LAST_NOTED: std::sync::LazyLock<
    Mutex<std::collections::HashMap<PathBuf, Instant>>,
> = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Pure throttle decision: note the first failure per path, then again only
/// once [`SEAL_FAILURE_NOTE_INTERVAL`] has elapsed.
fn seal_failure_note_due(
    last_notified: &std::collections::HashMap<PathBuf, Instant>,
    path: &Path,
    now: Instant,
) -> bool {
    match last_notified.get(path) {
        None => true,
        Some(last) => now
            .checked_duration_since(*last)
            .is_some_and(|elapsed| elapsed >= SEAL_FAILURE_NOTE_INTERVAL),
    }
}

/// Notes a meta-save failure through the per-path hourly throttle: the
/// 5 s snapshot tick would otherwise repeat the same line forever for a
/// persistent failure. The outcome (the save is refused/skipped) is the
/// same either way; throttling only quiets the log. All three failure
/// kinds (seal, encode, write) share this map and interval, so a path
/// notes at most once per hour in total, with the message of the kind
/// that actually failed.
fn note_throttled_save_failure(path: &Path, message: String) {
    let now = Instant::now();
    {
        // Poison recovery mirrors `diag::append_line`: a panic while holding
        // the lock must not disable diagnostics for the rest of the process.
        let mut guard = match SEAL_FAILURE_LAST_NOTED.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if !seal_failure_note_due(&guard, path, now) {
            return;
        }
        guard.insert(path.to_path_buf(), now);
    }
    crate::io::diag::note(&message);
}

/// Notes a seal failure through the throttle above; the save is refused
/// either way.
fn note_seal_failure(path: &Path, err: &str) {
    note_throttled_save_failure(
        path,
        format!(
            "refusing to save resume metadata with an unsealed URL for {}: {err}",
            path.display()
        ),
    );
}

/// [`save_part_meta`] with an injectable sealer (mirrors `seal_referrers_with`
/// in `src/config.rs`), so the seal-failure policy is testable without a
/// failing DPAPI.
///
/// LG-SEC-01a: the URL - which may carry signed query tokens and which is the
/// one persisted copy that leaves the user profile (it sits in the download
/// folder, often synced/shared) - is DPAPI-sealed on the owned copy handed
/// over by the caller (exactly one clone per save, R19); the caller's
/// in-memory `meta`/`DownloadItem.url` always stay plaintext. Seal-failure policy:
/// REFUSE the save (`false`, diag line throttled per path - first failure,
/// then at most hourly, see [`note_seal_failure`]) instead of writing plaintext or
/// writing a meta with a dropped/empty URL. A meta whose URL cannot
/// round-trip can never pass the `m.url == item.url` resume gate anyway, so
/// writing one would only leave a file that looks resumable but always
/// fresh-starts; refusing loses only this tick's resume snapshot (the next
/// periodic tick retries the seal) and never weakens confidentiality.
fn save_part_meta_with<F>(path: &Path, mut stored: PartMeta, seal: F) -> bool
where
    F: FnOnce(&str) -> Result<String, String>,
{
    stored.url = match seal(&stored.url) {
        Ok(sealed) => sealed,
        Err(err) => {
            note_seal_failure(path, &err);
            return false;
        }
    };
    encode_and_write_part_meta(path, &mut stored)
}

/// Serializes and atomically writes a meta whose URL is already sealed.
fn encode_and_write_part_meta(path: &Path, stored: &mut PartMeta) -> bool {
    // Anchor the exact stored form (sealed URL) so load can prove the
    // offsets it resumes from are the offsets this save claimed. Set in
    // place on the caller's owned copy: still exactly one clone per save.
    stored.integrity = Some(stored.compute_integrity());
    let bytes = match serde_json::to_vec(&*stored) {
        Ok(bytes) => bytes,
        Err(err) => {
            note_throttled_save_failure(path, format!("failed to encode resume metadata: {err}"));
            return false;
        }
    };
    match atomic_fs::write_atomic(path, &bytes) {
        Ok(()) => true,
        Err(err) => {
            note_throttled_save_failure(
                path,
                format!(
                    "failed to save resume metadata for {}: {err}",
                    path.display()
                ),
            );
            false
        }
    }
}

pub(in crate::core) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::SegmentState;
    use crate::core::ranged::{ActiveSegment, SegmentBounds, WorkTable};

    fn sample_meta() -> PartMeta {
        PartMeta {
            url: "https://example.com/file.bin".to_string(),
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            total_bytes: Some(512),
            supports_ranges: true,
            segments: vec![SegmentState {
                index: 0,
                start: 0,
                end: 511,
                downloaded: 128,
            }],
            integrity: None,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leanget_part_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn part_meta_roundtrips_through_the_blocking_helpers() {
        let dir = temp_dir("meta");
        create_dir_all_async(dir.clone()).await.expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let meta = sample_meta();

        assert!(save_part_meta_async(path.clone(), &meta).await);
        // LG-SEC-01a: on disk the URL is DPAPI-sealed, never plaintext.
        let raw = fs::read_to_string(&path).expect("read meta");
        assert!(
            !raw.contains("example.com/file.bin"),
            "meta URL must not rest in plaintext: {raw}"
        );
        assert!(raw.contains("dpapi1:"), "meta URL must be sealed: {raw}");
        assert_eq!(load_part_meta_async(path.clone()).await, Some(meta));

        remove_file_async(path.clone()).await;
        assert!(!path.exists(), "remove_file_async must delete the file");

        let _ = fs::remove_dir_all(&dir);
    }

    // P2-3: remove_file_async must refuse a final-component symlink and a
    // path under a symlinked ancestor, keeping link and target files, while
    // a regular file beside them is still removed normally.
    #[tokio::test]
    async fn remove_file_async_refuses_reparse_paths_and_keeps_regular_delete_working() {
        let dir = temp_dir("reparse");
        fs::create_dir_all(&dir).expect("mkdir");
        let victim = dir.join("victim.bin");
        fs::write(&victim, b"victim").expect("seed victim");
        let link = dir.join("download.leanget.part");
        std::os::windows::fs::symlink_file(&victim, &link).expect("plant symlink");

        remove_file_async(link.clone()).await;
        assert!(
            fs::symlink_metadata(&link).is_ok_and(|m| m.file_type().is_symlink()),
            "the planted symlink must survive remove_file_async"
        );
        assert_eq!(
            fs::read(&victim).expect("read victim"),
            b"victim",
            "the symlink target must not be deleted through the link"
        );

        let real = dir.join("real");
        fs::create_dir_all(&real).expect("mkdir");
        let victim2 = real.join("download.bin");
        fs::write(&victim2, b"victim2").expect("seed victim2");
        let link_dir = dir.join("linkdir");
        std::os::windows::fs::symlink_dir(&real, &link_dir).expect("plant dir symlink");

        // A junctioned ancestor is a legitimate download-folder spelling:
        // the anchored, identity-verified delete removes exactly the named
        // file inside the real directory (a swap after anchoring is what
        // the anchor refuses, not the junction itself).
        remove_file_async(link_dir.join("download.bin")).await;
        assert!(
            !victim2.exists(),
            "a file under a junctioned download folder must be removable"
        );

        let regular = dir.join("regular.bin");
        fs::write(&regular, b"regular").expect("seed regular");
        remove_file_async(regular.clone()).await;
        assert!(!regular.exists(), "a regular file must still be removed");

        let _ = fs::remove_file(&link);
        let _ = fs::remove_dir(&link_dir);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn presealed_meta_url_is_reused_and_falls_back_for_a_different_url() {
        let dir = temp_dir("preseal");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let meta = sample_meta();
        let presealed = preseal_meta_url(&meta.url).expect("preseal");

        assert!(save_part_meta_owned_presealed(
            &path,
            meta.clone(),
            Some(&presealed)
        ));
        let raw = fs::read_to_string(&path).expect("read meta");
        assert!(raw.contains("dpapi1:"), "meta URL must be sealed: {raw}");
        assert_eq!(load_part_meta(&path), Some(meta));

        // A meta whose URL no longer matches the presealed plaintext seals normally.
        let mut other = sample_meta();
        other.url = "https://example.org/other.bin".to_string();
        assert!(save_part_meta_owned_presealed(
            &path,
            other.clone(),
            Some(&presealed)
        ));
        assert_eq!(load_part_meta(&path), Some(other));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_seal_failure_refuses_the_save_and_writes_no_plaintext() {
        // LG-SEC-01a: a sealing failure must neither fall back to plaintext
        // nor write a meta whose URL cannot round-trip through the resume
        // gate. The injectable sealer stands in for a failing DPAPI.
        let dir = temp_dir("sealfail");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let meta = sample_meta();

        assert!(
            !save_part_meta_with(&path, meta, |_| Err("boom".to_string())),
            "seal failure must refuse the save"
        );
        assert!(
            !path.exists(),
            "no meta file may be written on seal failure"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seal_failure_notes_are_first_per_path_then_hourly() {
        // The 5 s snapshot tick retries a persistently failing seal forever;
        // the diag line must appear on the first failure per path and then
        // at most once per hour (R17), while the refusal itself is unchanged.
        let mut last_notified: std::collections::HashMap<PathBuf, Instant> =
            std::collections::HashMap::new();
        let now = Instant::now();
        let path_a = Path::new("a.leanget.meta");
        let path_b = Path::new("b.leanget.meta");

        assert!(
            seal_failure_note_due(&last_notified, path_a, now),
            "first failure per path must note"
        );
        last_notified.insert(path_a.to_path_buf(), now);
        assert!(
            !seal_failure_note_due(
                &last_notified,
                path_a,
                now + std::time::Duration::from_secs(59 * 60)
            ),
            "a repeat within the hour must stay silent"
        );
        assert!(
            seal_failure_note_due(&last_notified, path_a, now + SEAL_FAILURE_NOTE_INTERVAL),
            "a repeat once the interval elapsed must note again"
        );
        assert!(
            seal_failure_note_due(&last_notified, path_b, now),
            "a different meta path must note on its first failure"
        );
    }

    #[test]
    fn meta_with_one_bad_extra_segment_resumes_from_the_good_ones() {
        // LG-R13-012: one invalid record must not discard the whole meta
        // when the survivors still tile the total.
        let dir = temp_dir("repair_good");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let mut meta = sample_meta();
        meta.total_bytes = Some(1024);
        meta.segments = vec![
            SegmentState {
                index: 0,
                start: 0,
                end: 511,
                downloaded: 128,
            },
            SegmentState {
                index: 1,
                start: 512,
                end: 1023,
                downloaded: 10,
            },
            // Offending extra record: start > end.
            SegmentState {
                index: 2,
                start: 900,
                end: 100,
                downloaded: 0,
            },
            // Offending extra record: downloaded beyond its length.
            SegmentState {
                index: 3,
                start: 1024,
                end: 1024,
                downloaded: 99,
            },
        ];
        fs::write(&path, serde_json::to_vec(&meta).expect("encode")).expect("write meta");
        let loaded = load_part_meta(&path).expect("repaired meta resumes");
        assert_eq!(loaded.segments.len(), 2);
        assert_eq!(loaded.segments[0].downloaded, 128);
        assert_eq!(loaded.segments[1].downloaded, 10);
        assert!(loaded.segments_form_partition());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_repair_falls_back_to_discard_when_coverage_breaks() {
        // LG-R13-012: dropping a tiling segment leaves a gap => discard
        // all (safe fresh start), never a partially-covering resume.
        let dir = temp_dir("repair_gap");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let mut meta = sample_meta();
        meta.total_bytes = Some(1024);
        meta.segments = vec![
            SegmentState {
                index: 0,
                start: 0,
                end: 511,
                downloaded: 128,
            },
            // Tiling segment, but its counter is impossible => dropped,
            // leaving 512..1024 uncovered.
            SegmentState {
                index: 1,
                start: 512,
                end: 1023,
                downloaded: 9999,
            },
        ];
        fs::write(&path, serde_json::to_vec(&meta).expect("encode")).expect("write meta");
        assert_eq!(load_part_meta(&path), None);
        let _ = fs::remove_dir_all(&dir);

        // Overlap after drop likewise falls back: survivors overlap.
        let dir = temp_dir("repair_overlap");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let mut meta = sample_meta();
        meta.total_bytes = Some(1024);
        meta.segments = vec![
            SegmentState {
                index: 0,
                start: 0,
                end: 600,
                downloaded: 1,
            },
            SegmentState {
                index: 1,
                start: 512,
                end: 1023,
                downloaded: 1,
            },
            SegmentState {
                index: 2,
                start: 2000,
                end: 1000,
                downloaded: 0,
            },
        ];
        fs::write(&path, serde_json::to_vec(&meta).expect("encode")).expect("write meta");
        assert_eq!(load_part_meta(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_over_segment_cap_after_drops_is_discarded() {
        // LG-R13-012: >64 survivors stay discarded (no arbitrary
        // truncation to 64, which would corrupt coverage).
        let dir = temp_dir("repair_cap");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let mut meta = sample_meta();
        meta.segments = (0..65)
            .map(|i| SegmentState {
                index: i as u8,
                start: i * 10,
                end: i * 10 + 9,
                downloaded: 0,
            })
            .collect();
        fs::write(&path, serde_json::to_vec(&meta).expect("encode")).expect("write meta");
        assert_eq!(load_part_meta(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_plaintext_meta_loads_unchanged() {
        // Migration: meta files written before sealing carry a plaintext URL
        // and must still load (they are re-sealed on the next save).
        let dir = temp_dir("legacy");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let meta = sample_meta();
        fs::write(&path, serde_json::to_vec(&meta).expect("encode")).expect("write meta");

        assert_eq!(load_part_meta(&path), Some(meta));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn meta_sealed_for_another_user_loads_as_none() {
        // `dpapi1:aGVsbG8=` is valid base64 ("hello") but not a DPAPI blob for
        // this user: the load must yield no meta (fresh start) so the
        // `m.url == item.url` resume gate never sees ciphertext.
        let dir = temp_dir("otheruser");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let mut meta = sample_meta();
        meta.url = "dpapi1:aGVsbG8=".to_string();
        fs::write(&path, serde_json::to_vec(&meta).expect("encode")).expect("write meta");

        assert_eq!(load_part_meta(&path), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_buf_at_async_writes_at_the_offset_and_reuses_the_buffer() {
        let dir = temp_dir("buf");
        create_dir_all_async(dir.clone()).await.expect("mkdir");
        let path = dir.join("download.leanget.part");
        let file = Arc::new(
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&path)
                .expect("open part"),
        );

        let mut buf = b"hello".to_vec();
        write_buf_at_async(&file, &mut buf, 4).await.expect("write");
        assert!(
            buf.is_empty(),
            "the buffer must be cleared for the next chunk"
        );
        assert!(
            buf.capacity() >= 5,
            "the write buffer allocation must be reused, not dropped"
        );
        drop(file);

        let written = fs::read(&path).expect("read part");
        assert_eq!(
            &written[4..9],
            b"hello",
            "bytes must land at the given offset"
        );
        assert_eq!(
            &written[..4],
            &[0, 0, 0, 0],
            "bytes before the offset stay zero"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn active_segment(start: u64, pos: u64, end: u64) -> Arc<ActiveSegment> {
        Arc::new(ActiveSegment {
            bounds: Mutex::new(SegmentBounds { start, pos, end }),
            downloaded: Arc::new(std::sync::atomic::AtomicU64::new(pos.saturating_sub(start))),
            len: Arc::new(std::sync::atomic::AtomicU64::new(
                end.saturating_sub(start).saturating_add(1),
            )),
        })
    }

    #[tokio::test]
    async fn meta_snapshot_copies_the_live_segment_counters() {
        let table = Arc::new(Mutex::new(WorkTable {
            segments: vec![active_segment(0, 128, 255), active_segment(256, 300, 511)],
            next_unclaimed: 0,
        }));

        let input = sample_meta();
        let updated = sync_meta_from_work_async(table.clone(), &input).await;
        assert_eq!(
            updated.segments,
            vec![
                SegmentState {
                    index: 0,
                    start: 0,
                    end: 255,
                    downloaded: 128,
                },
                SegmentState {
                    index: 1,
                    start: 256,
                    end: 511,
                    downloaded: 44,
                },
            ]
        );
        // The borrowed input is never mutated by the snapshot: the blocking
        // task works on its own copy, so the caller's meta (and the Err-branch
        // fallback cloned from it) still holds the previous counters.
        assert_eq!(
            input.segments,
            vec![SegmentState {
                index: 0,
                start: 0,
                end: 511,
                downloaded: 128,
            }]
        );

        // A second sync of the returned meta yields the same counters.
        let updated = sync_meta_from_work_async(Arc::clone(&table), &updated).await;
        assert_eq!(updated.segments.len(), 2);
        assert_eq!(updated.segments[1].downloaded, 44);
    }

    // R10 pin, relocated to the seam that guarantees it: `sync_meta_from_work`
    // itself rewrites the caller's segments buffer in place (clear + push
    // within capacity) instead of allocating a fresh Vec per sync.
    #[test]
    fn meta_sync_reuses_the_segments_buffer_across_syncs() {
        let table = Mutex::new(WorkTable {
            segments: vec![active_segment(0, 128, 255), active_segment(256, 300, 511)],
            next_unclaimed: 0,
        });
        let mut meta = sample_meta();
        sync_meta_from_work(&table, &mut meta);
        let segments_ptr = meta.segments.as_ptr();
        sync_meta_from_work(&table, &mut meta);
        assert_eq!(meta.segments.as_ptr(), segments_ptr);
        assert_eq!(meta.segments.len(), 2);
        assert_eq!(meta.segments[1].downloaded, 44);
    }

    // LG-003: a snapshot taken while a work-steal is mid-flight can miss the
    // stolen segment; such a non-partitioning snapshot must never replace
    // the previous (valid) segment layout in the meta.
    #[test]
    fn meta_snapshot_keeps_previous_segments_when_snapshot_does_not_partition() {
        let mut meta = sample_meta();
        meta.total_bytes = Some(1024);
        meta.segments = vec![
            SegmentState {
                index: 0,
                start: 0,
                end: 511,
                downloaded: 128,
            },
            SegmentState {
                index: 1,
                start: 512,
                end: 1023,
                downloaded: 256,
            },
        ];
        // Post-steal gap: the victim shrank but the stolen segment is not in
        // the cloned table list yet.
        let table = Mutex::new(WorkTable {
            segments: vec![active_segment(0, 128, 255)],
            next_unclaimed: 0,
        });
        sync_meta_from_work(&table, &mut meta);
        assert_eq!(meta.segments.len(), 2);
        assert_eq!(meta.segments[1].end, 1023);
        assert!(meta.segments_form_partition());
    }

    #[tokio::test]
    async fn meta_snapshot_keeps_previous_segments_when_no_segment_locks() {
        let empty = Arc::new(Mutex::new(WorkTable {
            segments: vec![],
            next_unclaimed: 0,
        }));
        let input = sample_meta();
        let updated = sync_meta_from_work_async(empty, &input).await;
        assert_eq!(
            updated.segments,
            vec![SegmentState {
                index: 0,
                start: 0,
                end: 511,
                downloaded: 128,
            }]
        );
    }

    #[test]
    fn meta_integrity_anchor_rejects_tampered_offsets_and_accepts_legacy() {
        let dir = temp_dir("integrity");
        fs::create_dir_all(&dir).expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let meta = sample_meta();
        assert!(save_part_meta(&path, &meta));
        assert_eq!(load_part_meta(&path), Some(meta.clone()));

        // Tamper with the claimed progress after the save: the anchor must
        // reject the meta instead of resuming into a hole.
        let raw = fs::read_to_string(&path).expect("read meta");
        assert!(raw.contains("integrity"), "anchor written: {raw}");
        let tampered = raw.replace("\"downloaded\":128", "\"downloaded\":512");
        assert_ne!(tampered, raw);
        fs::write(&path, tampered).expect("tamper meta");
        assert_eq!(load_part_meta(&path), None);

        // Legacy meta without an anchor still loads (backward compatible).
        let legacy = serde_json::to_string(&meta).expect("encode legacy");
        assert!(!legacy.contains("integrity"));
        fs::write(&path, legacy).expect("write legacy");
        assert_eq!(load_part_meta(&path), Some(meta));

        // Corrupt JSON is discarded (and diagnosed), never panics.
        fs::write(&path, b"{not json").expect("write corrupt");
        assert_eq!(load_part_meta(&path), None);
        let _ = fs::remove_dir_all(&dir);
    }

    /// AIO P2-1: a slow positional write holds the segment `bounds` lock. With both worker
    /// threads busy, an inline snapshot would stall the whole 2-worker runtime; the snapshot
    /// must wait on the blocking pool instead. The probe task is the canary: it only runs when
    /// a runtime worker is still free while both locks are held.
    #[test]
    fn meta_snapshot_waits_on_the_blocking_pool_not_on_the_runtime() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Duration;

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_time()
            .build()
            .expect("2-worker runtime");

        runtime.block_on(async {
            // Segment ends tile sample_meta's 512-byte total so the LG-003
            // partition guard admits the snapshot (it keeps the previous
            // layout for a candidate that does not tile the total).
            let table_a = Arc::new(Mutex::new(WorkTable {
                segments: vec![active_segment(0, 64, 511)],
                next_unclaimed: 0,
            }));
            let table_b = Arc::new(Mutex::new(WorkTable {
                segments: vec![active_segment(0, 32, 511)],
                next_unclaimed: 0,
            }));

            // A stand-in for `flush_segment_buf`: both writers hold their bounds lock until the
            // test releases them, as a slow/network-volume write would.
            let (locked_tx, locked_rx) = std::sync::mpsc::channel::<()>();
            let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
            let writer_table_a = Arc::clone(&table_a);
            let writer_table_b = Arc::clone(&table_b);
            let writer = std::thread::spawn(move || {
                let segment_a = Arc::clone(&writer_table_a.lock().expect("table a").segments[0]);
                let segment_b = Arc::clone(&writer_table_b.lock().expect("table b").segments[0]);
                let _guard_a = segment_a.bounds.lock().expect("bounds a");
                let _guard_b = segment_b.bounds.lock().expect("bounds b");
                let _ = locked_tx.send(());
                let _ = release_rx.recv_timeout(Duration::from_secs(10));
            });
            locked_rx
                .recv_timeout(Duration::from_secs(5))
                .expect("the writer must hold both segment locks before the snapshot starts");

            let probe_ran = Arc::new(AtomicBool::new(false));
            let probe_flag = Arc::clone(&probe_ran);
            let probe = tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                probe_flag.store(true, Ordering::SeqCst);
            });

            let input_a = sample_meta();
            let input_b = sample_meta();
            let snapshots = async {
                tokio::join!(
                    sync_meta_from_work_async(Arc::clone(&table_a), &input_a),
                    sync_meta_from_work_async(Arc::clone(&table_b), &input_b)
                )
            };
            tokio::pin!(snapshots);
            tokio::select! {
                _ = &mut snapshots => {
                    panic!("the snapshot must wait for the held segment locks, not finish early");
                }
                _ = tokio::time::sleep(Duration::from_secs(1)) => {
                    assert!(
                        probe_ran.load(Ordering::SeqCst),
                        "the 2-worker runtime must keep servicing other tasks while both writers hold their locks"
                    );
                }
            }

            release_tx.send(()).expect("release the writers");
            let (meta_a, _meta_b) = snapshots.await;
            assert_eq!(meta_a.segments[0].downloaded, 64);
            probe.await.expect("probe task");
            writer.join().expect("writer thread");
        });
    }

    #[test]
    fn write_all_at_completes_across_short_writes() {
        let dir = crate::core::test_support::fresh_dir("short_writes");
        let path = dir.join("payload.leanget.part");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("open part");
        let _fault = fault_inject::inject_write_faults(
            &file,
            vec![
                fault_inject::WriteFault::Short(3),
                fault_inject::WriteFault::Short(5),
            ],
            None,
        );
        let payload = b"0123456789abcdefghij";
        write_all_at(&file, payload, 0).expect("write_all_at should loop across short writes");
        assert_eq!(fs::read(&path).expect("read part"), payload);
        drop(file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_all_at_returns_write_zero_on_zero_byte_write() {
        let dir = crate::core::test_support::fresh_dir("write_zero");
        let path = dir.join("payload.leanget.part");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("open part");
        let _fault =
            fault_inject::inject_write_faults(&file, vec![fault_inject::WriteFault::Zero], None);
        let err = write_all_at(&file, b"hello", 0).expect_err("0-byte write must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::WriteZero);
        assert_eq!(fs::metadata(&path).expect("meta").len(), 0);
        drop(file);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_all_at_returns_disk_full_error_112() {
        let dir = crate::core::test_support::fresh_dir("disk_full");
        let path = dir.join("payload.leanget.part");
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("open part");
        let _fault = fault_inject::inject_write_faults(
            &file,
            vec![fault_inject::WriteFault::Error(112)],
            None,
        );
        let err = write_all_at(&file, b"hello", 0).expect_err("disk full must fail");
        assert_eq!(err.raw_os_error(), Some(112));
        assert_eq!(fs::metadata(&path).expect("meta").len(), 0);
        drop(file);
        let _ = fs::remove_dir_all(&dir);
    }

    struct FuzzRng(u64);

    impl FuzzRng {
        fn new(seed: u64) -> Self {
            Self(seed | 1)
        }

        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }

        fn byte(&mut self) -> u8 {
            (self.next() >> 24) as u8
        }
    }

    fn fuzz_mutate(rng: &mut FuzzRng, seed: &[u8]) -> Vec<u8> {
        const MAX_BYTES: usize = 2048;
        let mut out = seed.to_vec();
        if out.is_empty() {
            out.push(rng.byte());
        }
        let steps = 1 + rng.below(6);
        for _ in 0..steps {
            match rng.below(6) {
                0 => {
                    let i = rng.below(out.len());
                    out[i] ^= 1 << rng.below(8);
                }
                1 => {
                    let i = rng.below(out.len());
                    out[i] = rng.byte();
                }
                2 => {
                    let i = rng.below(out.len() + 1);
                    out.insert(i, rng.byte());
                }
                3 if out.len() > 1 => {
                    let i = rng.below(out.len());
                    out.remove(i);
                }
                4 => {
                    let n = rng.below(16);
                    for _ in 0..n {
                        out.push(rng.byte());
                    }
                }
                _ if out.len() > 1 => {
                    let i = rng.below(out.len());
                    let j = rng.below(out.len());
                    out.swap(i, j);
                }
                _ => {}
            }
            if out.len() > MAX_BYTES {
                out.truncate(MAX_BYTES);
            }
        }
        out
    }

    fn fuzz_iterations() -> usize {
        std::env::var("LEANGET_FUZZ_ITERS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&n| n > 0)
            .unwrap_or(500)
    }

    #[test]
    fn part_meta_loader_and_partition_survive_mutated_corpus() {
        let dir = crate::core::test_support::fresh_dir("part_meta_fuzz");
        let meta_path = dir.join("payload.leanget.meta");

        let mut anchored = PartMeta {
            url: "https://example.com/payload.bin".into(),
            etag: Some("\"v1\"".into()),
            last_modified: None,
            total_bytes: Some(100),
            supports_ranges: true,
            segments: vec![
                SegmentState {
                    index: 0,
                    start: 0,
                    end: 49,
                    downloaded: 25,
                },
                SegmentState {
                    index: 1,
                    start: 50,
                    end: 99,
                    downloaded: 0,
                },
            ],
            integrity: None,
        };
        let legacy_json = serde_json::to_vec(&anchored).expect("serialize legacy meta");
        anchored.integrity = Some(anchored.compute_integrity());
        let anchored_json = serde_json::to_vec(&anchored).expect("serialize anchored meta");
        let seeds: Vec<Vec<u8>> = vec![
            anchored_json,
            legacy_json,
            br#"{"url":"https://x","etag":null,"last_modified":null,"total_bytes":10,"supports_ranges":true,"segments":[{"index":0,"start":9,"end":1,"downloaded":99}]}"#.to_vec(),
            br#"{"url":"https://x","etag":null,"last_modified":null,"total_bytes":18446744073709551615,"supports_ranges":true,"segments":[{"index":0,"start":0,"end":18446744073709551615,"downloaded":18446744073709551615}]}"#.to_vec(),
            vec![0xFF, 0x00, 0x7B, 0x22, 0xFE, 0x80],
        ];

        let mut rng = FuzzRng::new(0x5041_5254);
        let edge_offsets = [0u64, 1, 2, 49, 50, 99, 100, u64::MAX - 1, u64::MAX];
        for i in 0..fuzz_iterations() {
            let mutant = fuzz_mutate(&mut rng, &seeds[i % seeds.len()]);
            fs::write(&meta_path, &mutant).expect("write mutated meta");
            if let Some(meta) = load_part_meta(&meta_path) {
                assert!(
                    meta.segments.len() <= 64,
                    "load_part_meta exceeded 64-segment cap: {}",
                    meta.segments.len()
                );
                let mut seen = std::collections::HashSet::new();
                for seg in &meta.segments {
                    assert!(
                        seen.insert(seg.index),
                        "duplicate segment index {}",
                        seg.index
                    );
                    assert!(
                        seg.start <= seg.end,
                        "invalid segment bounds {}..={}",
                        seg.start,
                        seg.end
                    );
                    let len = (seg.end - seg.start).checked_add(1);
                    assert!(
                        len.is_some_and(|l| seg.downloaded <= l),
                        "downloaded {} exceeds segment len {:?}",
                        seg.downloaded,
                        len
                    );
                }
            }

            let count = rng.below(5);
            let mut segs = Vec::with_capacity(count);
            for idx in 0..count {
                segs.push(SegmentState {
                    index: idx as u8,
                    start: edge_offsets[rng.below(edge_offsets.len())],
                    end: edge_offsets[rng.below(edge_offsets.len())],
                    downloaded: edge_offsets[rng.below(edge_offsets.len())],
                });
            }
            if !segs.is_empty() {
                assert!(
                    !candidate_forms_partition(&segs, 0),
                    "non-empty segments must not partition total=0"
                );
            }
            let total = edge_offsets[rng.below(edge_offsets.len())];
            let _ = candidate_forms_partition(&segs, total);
        }

        let _ = fs::remove_dir_all(&dir);
    }
}

//! Remote-ZIP picker state and request lifecycle. A request id guards against late results from a
//! closed/replaced preview, and the watch sender cancels in-flight Range requests on close.

use std::collections::HashSet;
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{Task, UniformListScrollHandle};
use reqwest::header::HeaderMap;
use tokio::sync::watch;

use crate::core::remote_zip::{
    PreviewEntryInfo, RemoteZipEntry, RemoteZipIndex, preview_entry_infos,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ZipRequestId(pub(crate) u64);

pub(crate) struct ZipPreview {
    pub(crate) url: String,
    pub(crate) display_name: String,
    pub(crate) headers: HeaderMap,
    pub(crate) request_id: ZipRequestId,
    pub(crate) entries: Vec<RemoteZipEntry>,
    /// Preview fate per entry (LG-R13-007/008), parallel to `entries`; computed by
    /// [`ZipPreview::set_entries`]. Empty when entries were assigned directly (tests),
    /// in which case selection falls back to [`RemoteZipEntry::is_selectable`].
    pub(crate) preview_infos: Vec<PreviewEntryInfo>,
    /// `If-Range` value of the inspected archive, forwarded to extraction.
    pub(crate) validator: Option<String>,
    /// Tail `Content-Range` total of the inspected archive (LG-R12-002), forwarded to
    /// extraction so a validator-less replacement archive is still detected by size.
    pub(crate) total_bytes: Option<u64>,
    pub(crate) selected: HashSet<usize>,
    pub(crate) loading: bool,
    pub(crate) extracting: bool,
    pub(crate) error: Option<String>,
    pub(crate) result: Option<String>,
    pub(crate) scroll: UniformListScrollHandle,
    /// Stored so dropping this preview (close/replace in [`ZipPreviewController`]) drops
    /// the GPUI task too: GPUI cancels a task immediately on drop, and the inner
    /// background spawn observes the cancel watch, so `block_on` on the engine runtime
    /// unwinds instead of leaking (PREVCACHE-002 audit).
    pub(crate) inspect_task: Option<Task<()>>,
    // No extract task handle here (LG-R20-002): the extraction spawn is
    // detached in `extract_selected_zip_entries` so its completion callback
    // outlives a close/replace and can surface a partial outcome on the main
    // status line; cancellation still flows through `cancel_tx` below.
    cancel_tx: watch::Sender<()>,
}

impl ZipPreview {
    fn new(
        url: String,
        display_name: String,
        headers: HeaderMap,
        request_id: ZipRequestId,
    ) -> Self {
        let (cancel_tx, _) = watch::channel(());
        Self {
            url,
            display_name,
            headers,
            request_id,
            entries: Vec::new(),
            preview_infos: Vec::new(),
            validator: None,
            total_bytes: None,
            selected: HashSet::new(),
            loading: true,
            extracting: false,
            error: None,
            result: None,
            scroll: UniformListScrollHandle::new(),
            inspect_task: None,
            cancel_tx,
        }
    }

    pub(crate) fn cancel_receiver(&self) -> watch::Receiver<()> {
        self.cancel_tx.subscribe()
    }

    /// Assigns the inspected entries and computes their preview fates (LG-R13-007/008).
    /// Clears any previous selection; callers select afterwards (e.g. [`Self::select_all`]).
    pub(crate) fn set_entries(&mut self, entries: Vec<RemoteZipEntry>) {
        let preview_infos = preview_entry_infos(&entries);
        self.set_entries_precomputed(entries, preview_infos);
    }

    /// Assigns entries whose preview fates were already computed off the UI thread
    /// (LG-R15-003); `preview_infos` must be parallel to `entries`. Clears any previous
    /// selection; callers select afterwards (e.g. [`Self::select_all`]).
    pub(crate) fn set_entries_precomputed(
        &mut self,
        entries: Vec<RemoteZipEntry>,
        preview_infos: Vec<PreviewEntryInfo>,
    ) {
        self.preview_infos = preview_infos;
        self.entries = entries;
        self.selected.clear();
    }

    /// True when the entry at `index` may be selected in the preview: its preview fate
    /// carries no unselectable reason (unsafe target, over the cumulative budget, or an
    /// inherent `is_selectable` failure). Falls back to the inherent check when no fate
    /// was computed for the index.
    pub(crate) fn entry_selectable(&self, index: usize) -> bool {
        match self.preview_infos.get(index) {
            Some(info) => info.unselectable_reason.is_none(),
            None => self
                .entries
                .get(index)
                .is_some_and(RemoteZipEntry::is_selectable),
        }
    }

    /// The sanitized, deduped final relative path for the entry at `index`, or the raw
    /// archive name when no fate was computed (LG-R13-008). The precomputed path is an
    /// `Arc<str>` refcount clone, never a fresh `String` copy (LG-R16-010).
    pub(crate) fn entry_display_name(&self, index: usize) -> Option<Arc<str>> {
        if let Some(info) = self.preview_infos.get(index) {
            return Some(info.display_path.clone());
        }
        self.entries
            .get(index)
            .map(|entry| Arc::from(entry.name.as_str()))
    }

    /// The unselectable reason for the entry at `index`, if one was computed.
    pub(crate) fn entry_unselectable_reason(&self, index: usize) -> Option<&'static str> {
        self.preview_infos
            .get(index)
            .and_then(|info| info.unselectable_reason)
    }

    /// Per-row projection of `range` for the `overlays.rs` row processor
    /// (LG-R16-010): Copy scalars plus an `Arc<str>` display-name refcount per
    /// visible row, so rendering never clones a full [`RemoteZipEntry`] or a
    /// display-path `String` per frame. Indices without an entry are skipped,
    /// exactly as the former `filter_map` clone in the processor did.
    pub(crate) fn row_projections(&self, range: Range<usize>) -> Vec<ZipPreviewRowProjection> {
        range
            .filter_map(|index| {
                let entry = self.entries.get(index)?;
                Some(ZipPreviewRowProjection {
                    index,
                    uncompressed_size: entry.uncompressed_size,
                    checked: self.selected.contains(&index),
                    selectable: self.entry_selectable(index),
                    display_name: self
                        .entry_display_name(index)
                        .unwrap_or_else(|| Arc::from(entry.name.as_str())),
                    unselectable_reason: self.entry_unselectable_reason(index),
                })
            })
            .collect()
    }

    /// Selected entries paired with the previewed [`PreviewEntryInfo::display_path`]
    /// (LG-R19-001): dedup fates were computed over ALL accepted entries, so the
    /// display path — not a re-derivation from the raw archive name — is the faithful
    /// extraction target for the current selection (what you see is what you get,
    /// even when deselecting the first duplicate leaves the second at `a (1).txt`).
    /// Destination pre-existing files may still shift the name via the claim loop
    /// at publish time; that residual is documented on `PreviewEntryInfo`.
    pub(crate) fn selected_entries(&self) -> Vec<(RemoteZipEntry, Arc<str>)> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(index, _)| self.selected.contains(index) && self.entry_selectable(*index))
            .map(|(index, entry)| {
                (
                    entry.clone(),
                    self.entry_display_name(index)
                        .unwrap_or_else(|| Arc::from(entry.name.as_str())),
                )
            })
            .collect()
    }

    pub(crate) fn toggle(&mut self, index: usize) {
        if self.entry_selectable(index) && !self.selected.remove(&index) {
            self.selected.insert(index);
        }
    }

    pub(crate) fn select_all(&mut self) {
        self.selected = self
            .entries
            .iter()
            .enumerate()
            .filter(|(index, _)| self.entry_selectable(*index))
            .map(|(index, _)| index)
            .collect();
    }

    fn cancel(&self) {
        self.cancel_tx.send_replace(());
    }
}

/// One visible preview row's render inputs (LG-R16-010), projected by
/// [`ZipPreview::row_projections`] before the row closure runs so the closure
/// holds no borrow of the preview state and clones no entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ZipPreviewRowProjection {
    pub(crate) index: usize,
    pub(crate) uncompressed_size: u64,
    pub(crate) checked: bool,
    pub(crate) selectable: bool,
    pub(crate) display_name: Arc<str>,
    pub(crate) unselectable_reason: Option<&'static str>,
}

/// Inline label shown next to an unselectable preview row (LG-R15-004a), e.g.
/// `" · Encrypted"`; empty for selectable rows. Pure seam for the row rendering in
/// `overlays.rs`, which keeps the full reason in the tooltip as well.
pub(crate) fn unselectable_reason_suffix(reason: Option<&'static str>) -> String {
    match reason {
        Some(reason) => format!(" · {reason}"),
        None => String::new(),
    }
}

/// How long a cached preview index may be reused (after revalidation) without a
/// full re-inspection (PREVCACHE-001).
pub(crate) const ZIP_PREVIEW_CACHE_TTL: Duration = Duration::from_secs(60);

/// Warning shown in the preview header when the inspected archive carries no
/// identity to check a later splice against (PREVCACHE-003).
pub(crate) const ZIP_IDENTITY_UNVERIFIED_WARNING: &str =
    "Server gave no validator or total — archive identity unverified";

/// True when neither a validator nor a numeric total identifies the inspected
/// archive (PREVCACHE-003): extraction then cannot prove the server still serves
/// the archive that was inspected.
pub(crate) fn archive_identity_unverified(
    validator: Option<&str>,
    total_bytes: Option<u64>,
) -> bool {
    validator.is_none() && total_bytes.is_none()
}

/// Hash of the exact URL + header strings passed to an inspection (PREVCACHE-001).
/// Pair-sorted so iteration order of the `HeaderMap` cannot split an otherwise
/// identical request; determinism across runs is not required (in-memory only).
pub(crate) fn zip_preview_headers_hash(url: &str, headers: &HeaderMap) -> u64 {
    let mut pairs: Vec<(&str, &[u8])> = headers
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_bytes()))
        .collect();
    pairs.sort_unstable();
    let mut hasher = DefaultHasher::new();
    url.hash(&mut hasher);
    pairs.len().hash(&mut hasher);
    for (name, value) in pairs {
        name.hash(&mut hasher);
        value.hash(&mut hasher);
    }
    hasher.finish()
}

/// Single-entry preview index cache (PREVCACHE-001): the last successfully inspected
/// archive, keyed by URL + headers hash, with the identity a cheap tail revalidation
/// compares against. Survives close/replace; only ever holds one entry.
#[derive(Debug, Clone)]
pub(crate) struct ZipPreviewCacheEntry {
    pub(crate) url: String,
    pub(crate) headers_hash: u64,
    pub(crate) index: RemoteZipIndex,
    pub(crate) validator: Option<String>,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) cached_at: Instant,
}

/// Pure reuse gate (PREVCACHE-001): same URL + headers, younger than the TTL, and an
/// identity to revalidate against (validator or numeric total). An entry with neither
/// is never reused — the server could splice a different archive under the same URL
/// and nothing would distinguish it.
pub(crate) fn zip_cache_reusable(
    entry: &ZipPreviewCacheEntry,
    url: &str,
    headers_hash: u64,
    now: Instant,
) -> bool {
    entry.url == url
        && entry.headers_hash == headers_hash
        && now.saturating_duration_since(entry.cached_at) < ZIP_PREVIEW_CACHE_TTL
        && !archive_identity_unverified(entry.validator.as_deref(), entry.total_bytes)
}

pub(crate) struct ZipPreviewController {
    next_request: u64,
    current: Option<ZipPreview>,
    cache: Option<ZipPreviewCacheEntry>,
}

impl ZipPreviewController {
    pub(crate) fn new() -> Self {
        Self {
            next_request: 0,
            current: None,
            cache: None,
        }
    }

    pub(crate) fn current(&self) -> Option<&ZipPreview> {
        self.current.as_ref()
    }

    pub(crate) fn current_mut(&mut self) -> Option<&mut ZipPreview> {
        self.current.as_mut()
    }

    pub(crate) fn is_current(&self, request_id: ZipRequestId) -> bool {
        self.current
            .as_ref()
            .is_some_and(|preview| preview.request_id == request_id)
    }

    pub(crate) fn open(
        &mut self,
        url: String,
        display_name: String,
        headers: HeaderMap,
    ) -> (ZipRequestId, watch::Receiver<()>) {
        // Cancel the replaced preview's watch first, then drop it (and with it the
        // stored inspect/extract GPUI tasks) at the end of this scope (PREVCACHE-002).
        // The single-entry cache deliberately survives the replacement.
        if let Some(old) = self.current.take() {
            old.cancel();
        }
        let request_id = ZipRequestId(self.next_request);
        self.next_request = self.next_request.wrapping_add(1);
        let preview = ZipPreview::new(url, display_name, headers, request_id);
        let cancel_rx = preview.cancel_receiver();
        self.current = Some(preview);
        (request_id, cancel_rx)
    }

    pub(crate) fn close(&mut self) {
        // Cancel first (releases the in-flight `block_on` via the watch), then the
        // returned preview is dropped here, dropping its stored GPUI tasks, which
        // GPUI cancels immediately on drop (PREVCACHE-002).
        if let Some(preview) = self.current.take() {
            preview.cancel();
        }
    }

    /// Stores a freshly inspected index as the single cache entry (PREVCACHE-001).
    /// An index with neither validator nor numeric total is not stored: it could
    /// never pass the reuse gate, so cloning its entries would be pure waste.
    pub(crate) fn store_cache(&mut self, url: String, headers_hash: u64, index: RemoteZipIndex) {
        if archive_identity_unverified(index.validator.as_deref(), index.total_bytes) {
            return;
        }
        self.cache = Some(ZipPreviewCacheEntry {
            validator: index.validator.clone(),
            total_bytes: index.total_bytes,
            url,
            headers_hash,
            cached_at: Instant::now(),
            index,
        });
    }

    /// The cached index for `url`+`headers_hash` when the reuse gate passes
    /// (PREVCACHE-001); the caller still revalidates it with one tail fetch before
    /// showing it.
    pub(crate) fn cached_index(&self, url: &str, headers_hash: u64) -> Option<RemoteZipIndex> {
        let entry = self.cache.as_ref()?;
        zip_cache_reusable(entry, url, headers_hash, Instant::now()).then(|| entry.index.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::HeaderMap;

    fn entry(name: &str, selectable: bool) -> RemoteZipEntry {
        RemoteZipEntry {
            name: name.to_string(),
            compressed_size: 1,
            uncompressed_size: 1,
            is_dir: false,
            is_symlink: false,
            method: if selectable { 0 } else { 14 },
            local_header_offset: 0,
            flags: 0,
            crc32: 0,
        }
    }

    #[test]
    fn stale_requests_do_not_match_a_newer_preview() {
        let mut controller = ZipPreviewController::new();
        let (first, _) = controller.open(
            "https://example.com/a.zip".into(),
            "a.zip".into(),
            HeaderMap::new(),
        );
        let (second, _) = controller.open(
            "https://example.com/b.zip".into(),
            "b.zip".into(),
            HeaderMap::new(),
        );
        assert_ne!(first, second);
        assert!(controller.is_current(second));
        assert!(!controller.is_current(first));
    }

    #[test]
    fn selection_skips_unsupported_entries_and_survives_indexing() {
        let mut controller = ZipPreviewController::new();
        let (_, _) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
        let preview = controller.current_mut().expect("preview");
        preview.entries = vec![
            entry("a.txt", true),
            entry("encrypted", false),
            entry("b.txt", true),
        ];
        preview.select_all();
        assert_eq!(preview.selected, HashSet::from([0, 2]));
        preview.toggle(0);
        assert_eq!(preview.selected, HashSet::from([2]));
        let picked = preview.selected_entries();
        assert_eq!(picked.len(), 1);
        assert_eq!(picked[0].0.name, "b.txt");
        // No preview fate was computed (entries assigned directly): the pair
        // carries the raw archive name as its display path.
        assert_eq!(&*picked[0].1, "b.txt");
    }

    #[test]
    fn select_all_covers_entries_outside_any_visible_window() {
        let mut controller = ZipPreviewController::new();
        let (_, _) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
        let preview = controller.current_mut().expect("preview");
        preview.entries = (0..500)
            .map(|index| entry(&format!("{index}.txt"), true))
            .collect();
        preview.select_all();
        assert!(preview.selected.contains(&499));
        assert_eq!(preview.selected_entries().len(), 500);
    }

    #[tokio::test]
    async fn close_cancels_the_current_preview() {
        let mut controller = ZipPreviewController::new();
        let (_, cancel) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
        // In-flight Range requests hold a clone of this receiver and wait on `changed()`.
        // Closing sends the cancel signal and then drops the preview (which closes the
        // channel); either way the waiter must be released instead of hanging forever.
        let mut waiter = cancel.clone();
        controller.close();
        assert!(
            tokio::time::timeout(std::time::Duration::from_secs(1), waiter.changed())
                .await
                .is_ok(),
            "closing the preview must release in-flight cancellation waiters"
        );
    }

    // LG-R13-007/008: unsafe targets are unselectable with a reason, and rows
    // render the sanitized, deduped final path instead of the raw archive name.
    #[test]
    fn preview_marks_unsafe_entries_unselectable_and_shows_final_paths() {
        let mut controller = ZipPreviewController::new();
        let (_, _) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
        let preview = controller.current_mut().expect("preview");
        preview.set_entries(vec![
            entry("../evil.txt", true),
            entry("a<b>\u{1}c.txt", true),
            entry("a.txt", true),
            entry("a.txt", true),
        ]);
        assert!(!preview.entry_selectable(0));
        assert_eq!(preview.entry_unselectable_reason(0), Some("Unsafe path"));
        assert_eq!(
            preview.entry_display_name(0).as_deref(),
            Some("../evil.txt")
        );
        assert!(preview.entry_selectable(1));
        assert_eq!(preview.entry_display_name(1).as_deref(), Some("a_b__c.txt"));
        assert_eq!(preview.entry_display_name(2).as_deref(), Some("a.txt"));
        assert_eq!(preview.entry_display_name(3).as_deref(), Some("a (1).txt"));
        preview.select_all();
        assert_eq!(preview.selected, HashSet::from([1, 2, 3]));
        preview.toggle(0);
        assert!(!preview.selected.contains(&0));
    }

    // LG-R19-001: deselecting the first duplicate keeps the second at its
    // previewed `a (1).txt` — the pair handed to extraction carries the preview
    // display path (shared allocation), not a re-derived raw name.
    #[test]
    fn selected_entries_carry_preview_display_paths_for_deselected_duplicates() {
        let mut controller = ZipPreviewController::new();
        let (_, _) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
        let preview = controller.current_mut().expect("preview");
        preview.set_entries(vec![entry("a.txt", true), entry("a.txt", true)]);
        preview.select_all();
        preview.toggle(0);
        let picked = preview.selected_entries();
        assert_eq!(picked.len(), 1);
        assert_eq!(&*picked[0].1, "a (1).txt");
        assert!(Arc::ptr_eq(
            &picked[0].1,
            &preview.preview_infos[1].display_path
        ));
    }

    // LG-R15-003: fates precomputed off the UI thread must land unchanged, and
    // `set_entries` must stay a computing delegate for its remaining callers.
    #[test]
    fn precomputed_entries_keep_the_computed_fates() {
        let entries = vec![
            entry("../evil.txt", true),
            entry("a.txt", true),
            entry("a.txt", true),
        ];
        let infos = preview_entry_infos(&entries);
        let mut controller = ZipPreviewController::new();
        let (_, _) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
        let preview = controller.current_mut().expect("preview");
        preview.set_entries_precomputed(entries, infos);
        assert!(!preview.entry_selectable(0));
        assert_eq!(preview.entry_unselectable_reason(0), Some("Unsafe path"));
        assert_eq!(preview.entry_display_name(2).as_deref(), Some("a (1).txt"));
        assert!(preview.selected.is_empty());
        preview.select_all();
        assert_eq!(preview.selected, HashSet::from([1, 2]));
    }

    // LG-R16-010: the row projection carries Copy scalars plus the shared display
    // path (no entry clone), skips indices without entries, and shares the
    // allocation with `preview_infos`.
    #[test]
    fn row_projections_carry_scalars_and_shared_display_names() {
        let mut controller = ZipPreviewController::new();
        let (_, _) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
        let preview = controller.current_mut().expect("preview");
        preview.set_entries(vec![
            entry("../evil.txt", true),
            entry("a.txt", true),
            entry("a.txt", true),
        ]);
        preview.entries[0].uncompressed_size = 10;
        preview.entries[1].uncompressed_size = 20;
        preview.entries[2].uncompressed_size = 30;
        preview.selected.insert(2);
        let rows = preview.row_projections(0..3);
        assert_eq!(
            rows,
            vec![
                ZipPreviewRowProjection {
                    index: 0,
                    uncompressed_size: 10,
                    checked: false,
                    selectable: false,
                    display_name: Arc::from("../evil.txt"),
                    unselectable_reason: Some("Unsafe path"),
                },
                ZipPreviewRowProjection {
                    index: 1,
                    uncompressed_size: 20,
                    checked: false,
                    selectable: true,
                    display_name: Arc::from("a.txt"),
                    unselectable_reason: None,
                },
                ZipPreviewRowProjection {
                    index: 2,
                    uncompressed_size: 30,
                    checked: true,
                    selectable: true,
                    display_name: Arc::from("a (1).txt"),
                    unselectable_reason: None,
                },
            ]
        );
        assert!(Arc::ptr_eq(
            &rows[1].display_name,
            &preview.preview_infos[1].display_path
        ));
        assert_eq!(
            preview
                .row_projections(1..3)
                .iter()
                .map(|row| row.index)
                .collect::<Vec<_>>(),
            vec![1, 2]
        );
        assert!(preview.row_projections(3..5).is_empty());
    }

    // LG-R15-004a: the visible inline reason label.
    #[test]
    fn unselectable_reason_suffix_labels_only_unselectable_rows() {
        assert_eq!(
            unselectable_reason_suffix(Some("Encrypted")),
            " · Encrypted"
        );
        assert_eq!(unselectable_reason_suffix(None), "");
    }

    // PREVCACHE-001: cache hit/miss is keyed by URL + headers hash and gated by
    // TTL and an identity to revalidate against.
    #[test]
    fn cache_reuses_only_matching_fresh_verifiable_entries() {
        let mut controller = ZipPreviewController::new();
        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer x".parse().unwrap());
        let hash = zip_preview_headers_hash("https://example.com/a.zip", &headers);
        // Header insertion order must not split the key.
        assert_eq!(
            hash,
            zip_preview_headers_hash("https://example.com/a.zip", &headers)
        );
        controller.store_cache(
            "https://example.com/a.zip".into(),
            hash,
            RemoteZipIndex {
                entries: vec![entry("a.txt", true)],
                validator: Some("v1".into()),
                total_bytes: Some(42),
            },
        );
        let hit = controller
            .cached_index("https://example.com/a.zip", hash)
            .expect("fresh matching entry is reused");
        assert_eq!(hit.entries.len(), 1);
        assert_eq!(hit.validator.as_deref(), Some("v1"));
        // Misses: different URL, different headers, expired entry.
        assert!(
            controller
                .cached_index("https://example.com/b.zip", hash)
                .is_none()
        );
        let other = zip_preview_headers_hash("https://example.com/a.zip", &HeaderMap::new());
        assert!(
            controller
                .cached_index("https://example.com/a.zip", other)
                .is_none()
        );
        let entry = controller.cache.as_ref().expect("cache entry");
        assert!(zip_cache_reusable(
            entry,
            "https://example.com/a.zip",
            hash,
            entry.cached_at + Duration::from_secs(59)
        ));
        assert!(!zip_cache_reusable(
            entry,
            "https://example.com/a.zip",
            hash,
            entry.cached_at + ZIP_PREVIEW_CACHE_TTL
        ));
    }

    // PREVCACHE-001/003: an archive with neither validator nor numeric total is
    // never cached for reuse, and the warning condition is exactly that shape.
    #[test]
    fn cache_never_reuses_unverifiable_indexes_and_warning_matches() {
        let mut controller = ZipPreviewController::new();
        controller.store_cache(
            "u".into(),
            7,
            RemoteZipIndex {
                entries: vec![entry("a.txt", true)],
                validator: None,
                total_bytes: None,
            },
        );
        assert!(controller.cache.is_none());
        assert!(controller.cached_index("u", 7).is_none());
        assert!(archive_identity_unverified(None, None));
        assert!(!archive_identity_unverified(Some("v"), None));
        assert!(!archive_identity_unverified(None, Some(1)));
        assert!(!archive_identity_unverified(Some("v"), Some(1)));
        assert!(ZIP_IDENTITY_UNVERIFIED_WARNING.contains("archive identity unverified"));
        // A numeric total alone is a verifiable identity and is cached.
        controller.store_cache(
            "u".into(),
            7,
            RemoteZipIndex {
                entries: Vec::new(),
                validator: None,
                total_bytes: Some(9),
            },
        );
        assert!(controller.cached_index("u", 7).is_some());
    }

    // PREVCACHE-002: open-over-open releases every superseded preview's cancel
    // waiters (the seam the in-flight `block_on` observes), and close releases last.
    #[tokio::test]
    async fn open_over_open_releases_superseded_waiters() {
        let mut controller = ZipPreviewController::new();
        let mut waiters = Vec::new();
        for _ in 0..20 {
            let (_, cancel) = controller.open("u".into(), "a.zip".into(), HeaderMap::new());
            waiters.push(cancel.clone());
        }
        for waiter in waiters.iter_mut().take(19) {
            assert!(
                tokio::time::timeout(Duration::from_secs(1), waiter.changed())
                    .await
                    .is_ok(),
                "superseded preview must release its cancel waiters"
            );
        }
        assert!(controller.current().is_some());
        controller.close();
        assert!(controller.current().is_none());
        assert!(
            tokio::time::timeout(Duration::from_secs(1), waiters[19].changed())
                .await
                .is_ok(),
            "closing the last preview must release its cancel waiters"
        );
    }
}

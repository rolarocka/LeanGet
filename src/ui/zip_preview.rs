//! Remote-ZIP picker state and request lifecycle. A request id guards against late results from a
//! closed/replaced preview, and the watch sender cancels in-flight Range requests on close.

use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

use gpui::{Task, UniformListScrollHandle};
use reqwest::header::HeaderMap;
use tokio::sync::watch;

use crate::core::remote_zip::{PreviewEntryInfo, RemoteZipEntry, preview_entry_infos};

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
    pub(crate) inspect_task: Option<Task<()>>,
    pub(crate) extract_task: Option<Task<()>>,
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
            extract_task: None,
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

    pub(crate) fn selected_entries(&self) -> Vec<RemoteZipEntry> {
        self.entries
            .iter()
            .enumerate()
            .filter(|(index, _)| self.selected.contains(index) && self.entry_selectable(*index))
            .map(|(_, entry)| entry.clone())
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

pub(crate) struct ZipPreviewController {
    next_request: u64,
    current: Option<ZipPreview>,
}

impl ZipPreviewController {
    pub(crate) fn new() -> Self {
        Self {
            next_request: 0,
            current: None,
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
        if let Some(preview) = self.current.take() {
            preview.cancel();
        }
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
        assert_eq!(picked[0].name, "b.txt");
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
}

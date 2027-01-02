use std::collections::{HashMap, HashSet};
use std::fs::{self};
use std::future::Future;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use bytes::Bytes;
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, DATE, ETAG, HeaderMap, IF_RANGE, LAST_MODIFIED,
    RANGE,
};
use reqwest::{Client, Response};
use tokio::sync::{mpsc, watch};

pub use crate::core::archive::ZoneMark;
use crate::core::archive::{
    ancestors_reparse_free, apply_motw_with_retry, create_new_delete_capable,
    delete_file_via_handle, dest_root_reparse_free, is_reparse_or_symlink, safe_archive_target,
    safe_archive_target_with_prefix_len, verify_handle_inside_root,
};
use crate::core::filename::deduplicate_path;
use crate::core::http::{
    RedirectError, header_str, header_value_is_valid, parse_content_range,
    response_validator_mismatch, response_validator_missing, send_with_origin_guarded_redirects,
    strong_validator,
};
use crate::io::atomic_fs::rename_with_retry;

/// Maximum tail window fetched to locate EOCD + optional ZIP64 locator/EOCD.
const TAIL_FETCH_BYTES: u64 = 64 * 1024 + 98;
/// Upper bound on Central Directory size to protect memory on untrusted archives.
/// LG-R21-003: aligned with the local extractor by reusing its constant (32 MiB)
/// instead of a second, smaller remote-only value.
const MAX_CENTRAL_DIR_BYTES: u64 = crate::core::archive::MAX_LOCAL_ZIP_CD_BYTES;
/// Upper bound on parsed entries so a crafted archive cannot freeze the picker.
/// LG-R21-003: aligned with the local extractor's entry cap (50_000) by reusing
/// `DEFAULT_EXTRACT_LIMITS` rather than duplicating the number.
const MAX_CENTRAL_DIR_ENTRIES: usize = crate::core::archive::DEFAULT_EXTRACT_LIMITS.max_entries;
/// Header wait and body-read idle bounds for Remote-ZIP Range requests. These are deliberately
/// independent from the download client's connect timeout. The body bound is an idle timeout
/// reset by every received chunk, never a total-transfer budget (LG-003).
const ZIP_HEADER_TIMEOUT: Duration = Duration::from_secs(20);
const ZIP_BODY_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for one selectively extracted entry (compressed or uncompressed). Larger files
/// should be downloaded as a whole archive instead of being buffered in memory.
pub const MAX_SELECTIVE_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
/// Total uncompressed bytes one selective extraction may write across all selected entries,
/// matching the automatic extractor's 16 GiB cap so "select all" cannot fill the disk.
pub const MAX_SELECTIVE_TOTAL_BYTES: u64 = 16 * 1024 * 1024 * 1024;
/// Unselectable reason shown when an entry would push the CURRENT selection over
/// [`MAX_SELECTIVE_TOTAL_BYTES`] (LG-R20-001). Deliberately not part of the static
/// preview fate: deselecting earlier entries frees budget and clears this reason.
pub const OVER_BUDGET_REASON: &str = "Over the 16 GiB extraction budget";
const CD_HEADER_SIG: &[u8; 4] = b"PK\x01\x02";
const CD_FIXED_LEN: usize = 46;
const LOCAL_HEADER_SIG: &[u8; 4] = b"PK\x03\x04";
const LOCAL_HEADER_LEN: usize = 30;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const FLAG_ENCRYPTED: u16 = 0x0001;
const FLAG_UTF8_NAME: u16 = 0x0800;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteZipEntry {
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub is_dir: bool,
    /// Unix symlink entry (creator OS 3 + S_IFLNK external attributes):
    /// never selectable, never extracted as a file with link-target text.
    pub is_symlink: bool,
    /// Unix non-regular entry (FIFO/device/socket): never selectable,
    /// never materialised as a regular file.
    pub is_non_file: bool,
    /// Central Directory compression method (`0` stored, `8` deflate).
    pub method: u16,
    /// Absolute offset of this entry's Local File Header.
    pub local_header_offset: u64,
    /// General-purpose bit flags from the Central Directory (bit 0 = encrypted).
    pub flags: u16,
    /// CRC-32 of the uncompressed data, from the Central Directory.
    pub crc32: u32,
}

/// The file list of a remote archive plus what identifies the version it was read from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteZipIndex {
    pub entries: Vec<RemoteZipEntry>,
    /// Strong `ETag` or `Last-Modified` of the inspected archive, sent as `If-Range` while
    /// extracting. `None` when the server offers neither; CRC-32 is then the only check.
    pub validator: Option<String>,
    /// Total archive size from the tail's `Content-Range` (LG-R12-002). Every later range
    /// response must repeat it: with no validator it is the only thing that proves the
    /// server still serves the inspected archive instead of a spliced replacement.
    /// `None` when the server reported a `*` total.
    pub total_bytes: Option<u64>,
}

impl RemoteZipEntry {
    /// True when LeanGet can decompress this entry inside the selective extractor.
    pub fn is_selectable(&self) -> bool {
        !self.is_dir
            && !self.is_symlink
            && !self.is_non_file
            && crate::core::archive::entry_expansion_plausible(
                self.uncompressed_size,
                Some(self.compressed_size),
            )
            && !self.name.is_empty()
            && !self.name.contains('\\')
            && !self.name.starts_with(['/', '\\'])
            && !self
                .name
                .split(['/', '\\'])
                .any(|segment| segment == ".." || segment.is_empty())
            // Control / Windows-illegal characters are not unsafe here:
            // `safe_archive_target` sanitizes them (`a<b>\u{1}c.txt` previews
            // and extracts as `a_b__c.txt`), so they stay selectable.
            && self.flags & FLAG_ENCRYPTED == 0
            && matches!(self.method, METHOD_STORED | METHOD_DEFLATE)
            && self.compressed_size <= MAX_SELECTIVE_ENTRY_BYTES
            && self.uncompressed_size <= MAX_SELECTIVE_ENTRY_BYTES
    }
}

/// Per-entry preview fate (LG-R13-007/008), computed once for the whole index so the picker
/// can mark entries unselectable up front instead of failing only at extraction time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewEntryInfo {
    /// Sanitized relative path mirroring the publish-time claim loop's dedup against
    /// the archive itself (plus `safe_archive_target` validity). The preview does not
    /// know the destination folder, so this dedup is in-memory only: if the destination
    /// already contains a file with this name, extraction's claim loop will add its
    /// ` (1)` suffix on disk. The raw archive name when the target is unsafe, so the
    /// user sees what the archive claimed.
    pub display_path: Arc<str>,
    /// `Some(reason)` when the entry must not be selectable in the preview.
    pub unselectable_reason: Option<&'static str>,
}

/// The inherent reason an entry fails [`RemoteZipEntry::is_selectable`], if any. Kept in
/// the same condition order as `is_selectable` so the two never disagree.
fn inherent_unselectable_reason(entry: &RemoteZipEntry) -> Option<&'static str> {
    // Mirrors `is_selectable` condition for condition: preview and the
    // extractor must never disagree about an entry's fate.
    if entry.is_dir {
        return Some("Directory");
    }
    if entry.is_symlink {
        return Some("Symbolic link");
    }
    if entry.is_non_file {
        return Some("Not a regular file");
    }
    if entry.name.is_empty() {
        return Some("Empty name");
    }
    // Control / Windows-illegal characters are sanitized by
    // `safe_archive_target`, not unsafe (mirrors `is_selectable`).
    if entry.name.contains('\\')
        || entry.name.starts_with(['/', '\\'])
        || entry
            .name
            .split(['/', '\\'])
            .any(|segment| segment == ".." || segment.is_empty())
    {
        return Some("Unsafe path");
    }
    if entry.flags & FLAG_ENCRYPTED != 0 {
        return Some("Encrypted");
    }
    if !matches!(entry.method, METHOD_STORED | METHOD_DEFLATE) {
        return Some("Unsupported compression");
    }
    if entry.compressed_size > MAX_SELECTIVE_ENTRY_BYTES
        || entry.uncompressed_size > MAX_SELECTIVE_ENTRY_BYTES
    {
        return Some("Too large for selective extraction");
    }
    if !crate::core::archive::entry_expansion_plausible(
        entry.uncompressed_size,
        Some(entry.compressed_size),
    ) {
        return Some("Implausible expansion ratio");
    }
    None
}

/// Mirrors the ` (n)` suffix step of the publish-time claim loop (`claim_write_target` /
/// `dedup_with` in `filename.rs`) against an in-memory reservation set instead of the
/// destination filesystem, which the preview does not know yet (LG-R13-008). Continuing an
/// existing ` (n)` counter instead of nesting it is preserved.
/// Key of one preview dedup family: the names `parent/{stem} ({n})[.{ext}]` for every `n`.
/// All three parts are lowercased exactly like the reserved-path comparison, so a family is
/// keyed case-insensitively while the requested name's case is kept in the emitted path.
type PreviewSuffixKey = (String, String, Option<String>);

fn preview_suffix_key(parent: &Path, base_stem: &str, ext: Option<&str>) -> PreviewSuffixKey {
    (
        crate::core::filename::ntfs_casefold_key(&parent.to_string_lossy()),
        crate::core::filename::ntfs_casefold_key(base_stem),
        ext.map(crate::core::filename::ntfs_casefold_key),
    )
}

/// In-memory preview reservations (LG-R15-001): the reserved set plus, per dedup family, a
/// disjoint-set "next free slot" map, so a collision resolves in amortized constant time
/// instead of re-probing every already-taken ` (n)` suffix from the start (O(n^2) for an
/// archive full of duplicate or sanitized-colliding names).
#[derive(Default)]
struct PreviewDedup {
    reserved_lower: HashSet<String>,
    /// Per family: taken index -> next index to try. An index has an entry iff the canonical
    /// generated name for it was claimed (see `register_claimed`), which is what makes
    /// `find_next_free` return exactly the first untaken index the old linear probe found.
    suffix_next: HashMap<PreviewSuffixKey, HashMap<u32, u32>>,
    /// Per `(parent_lower, file_name_lower)`: next pid-fallback slot to try (0 = the plain
    /// `.{pid}` name, then 1, 2, ...). Slots below it were all reserved when it advanced past
    /// them and reservations only ever grow, so resuming there cannot skip a free slot.
    pid_next: HashMap<(String, String), u32>,
}

impl PreviewDedup {
    fn is_taken(&self, path: &Path) -> bool {
        self.reserved_lower
            .contains(&crate::core::filename::ntfs_casefold_key(
                &path.to_string_lossy(),
            ))
    }

    /// Records a claimed preview path: reserves its lowercased full path and, when the claim
    /// is the canonical generated form `{base} ({idx})[.{ext}]` (modulo case), marks `idx` as
    /// taken in its family's next-free map. Non-canonical lookalikes such as `a (001).txt`
    /// must not mark index 1 taken: the probe generates `a (1).txt`, a different reserved key.
    fn register_claimed(&mut self, claimed: &Path) {
        self.reserved_lower
            .insert(crate::core::filename::ntfs_casefold_key(
                &claimed.to_string_lossy(),
            ));
        let Some(file_name) = claimed.file_name() else {
            return;
        };
        let file_name = file_name.to_string_lossy();
        let (stem, ext) = match file_name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() => (s, Some(e)),
            _ => (&*file_name, None),
        };
        let Some((base_stem, idx)) = occupied_existing_suffix_mirror(stem) else {
            return;
        };
        let generated = match ext {
            Some(e) => format!("{base_stem} ({idx}).{e}"),
            None => format!("{base_stem} ({idx})"),
        };
        if crate::core::filename::ntfs_casefold_key(&generated)
            != crate::core::filename::ntfs_casefold_key(&file_name)
        {
            return;
        }
        let parent = claimed.parent().unwrap_or_else(|| Path::new(""));
        let key = preview_suffix_key(parent, base_stem, ext);
        let next_map = self.suffix_next.entry(key).or_default();
        let next = find_next_free(next_map, idx.saturating_add(1));
        next_map.insert(idx, next);
    }
}

/// Smallest index at or after `start` with no entry in `next`, following taken-index links
/// with path compression. Pure over the map, so it is unit-testable without a reservation set.
fn find_next_free(next: &mut HashMap<u32, u32>, start: u32) -> u32 {
    let mut root = start;
    while let Some(&candidate) = next.get(&root) {
        if candidate <= root {
            break;
        }
        root = candidate;
    }
    let mut current = start;
    while current < root {
        let Some(&candidate) = next.get(&current) else {
            break;
        };
        if candidate <= current {
            break;
        }
        next.insert(current, root);
        current = candidate;
    }
    root
}

fn dedup_preview_path(parent: &Path, file_name: &str, state: &mut PreviewDedup) -> PathBuf {
    let candidate = parent.join(file_name);
    if !state.is_taken(&candidate) {
        return candidate;
    }
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (file_name, None),
    };
    let (base_stem, first_idx) = split_existing_suffix_mirror(stem);
    // The old probe walked `first_idx..first_idx + 10_000` checking the reserved set each
    // time; the next-free map jumps straight to the first untaken index in that window.
    let window_end = first_idx.saturating_add(10_000);
    let key = preview_suffix_key(parent, base_stem, ext);
    let idx = {
        let next_map = state.suffix_next.entry(key).or_default();
        find_next_free(next_map, first_idx)
    };
    if idx < window_end {
        let next_name = match ext {
            Some(e) => format!("{base_stem} ({idx}).{e}"),
            None => format!("{base_stem} ({idx})"),
        };
        return parent.join(next_name);
    }
    // Last resort mirrors `dedup_with`: pid-suffixed, still reservation-checked. The slot
    // order (plain, then 1..10_000) and the taken-base return are unchanged; only the
    // resume point is remembered per name.
    let base = format!("{file_name}.{}", std::process::id());
    let pid_key = (
        crate::core::filename::ntfs_casefold_key(&parent.to_string_lossy()),
        crate::core::filename::ntfs_casefold_key(file_name),
    );
    let mut slot = state.pid_next.get(&pid_key).copied().unwrap_or(0);
    while slot < 10_000 {
        let next = if slot == 0 {
            parent.join(&base)
        } else {
            parent.join(format!("{base}.{slot}"))
        };
        if !state.is_taken(&next) {
            state.pid_next.insert(pid_key, slot + 1);
            return next;
        }
        slot += 1;
    }
    state.pid_next.insert(pid_key, slot);
    parent.join(base)
}

/// The index a stem already carries, when it ends in a valid ` (n)` counter: the base stem
/// and `n` itself. Copy of the parsing in `filename::split_existing_suffix` (private there).
fn occupied_existing_suffix_mirror(stem: &str) -> Option<(&str, u32)> {
    if let Some(open) = stem.rfind(" (")
        && open > 0
        && stem.ends_with(')')
    {
        let digits = &stem[open + 2..stem.len() - 1];
        if !digits.is_empty()
            && digits.bytes().all(|b| b.is_ascii_digit())
            && let Ok(n) = digits.parse::<u32>()
            && n < u32::MAX
        {
            return Some((&stem[..open], n));
        }
    }
    None
}

/// Copy of the suffix parsing in `filename::split_existing_suffix` (private there).
fn split_existing_suffix_mirror(stem: &str) -> (&str, u32) {
    match occupied_existing_suffix_mirror(stem) {
        Some((base_stem, idx)) => (base_stem, idx + 1),
        None => (stem, 1),
    }
}

/// Computes the STATIC preview fate of every entry in index order (LG-R13-007/008):
/// inherent selectability, `safe_archive_target` validity (traversal and depth checked
/// against an empty root so display paths stay relative; the length cap additionally
/// counts `dest_root_prefix_len` — the real destination root's UTF-16 length, computed
/// by the caller exactly as extraction composes it — so an entry near the cap is
/// unselectable in the preview instead of failing mid-extraction, LG-R20-003), and
/// sanitized-name collision deduplication mirroring the publish-time claim loop.
/// Entries failing any check get a reason and are not selectable; collisions are
/// resolved by the deduped final name and stay selectable, exactly as the claim loop
/// would publish them.
///
/// The cumulative [`MAX_SELECTIVE_TOTAL_BYTES`] budget is deliberately NOT a static
/// fate (LG-R20-001): it is evaluated dynamically against the current selection in
/// `ZipPreview` (`entry_selectable` / `toggle` / `select_all`), so deselecting an
/// earlier large entry frees budget for later entries. The extractor rechecks the
/// budget over the actually-selected subset regardless.
pub fn preview_entry_infos(
    entries: &[RemoteZipEntry],
    dest_root_prefix_len: usize,
) -> Vec<PreviewEntryInfo> {
    let mut dedup = PreviewDedup::default();
    // Datei/Dir-Kollision: claimed file paths (lowercased) so a later entry
    // below an earlier file (`a` then `a/b`) is unselectable up front
    // instead of failing mid-extraction when its parent cannot be created.
    // Directory targets and file ancestors are reserved in the dedup set,
    // so a file colliding with a folder name previews at its deduped name,
    // exactly like the publish claim loop would rename it.
    let mut claimed_files: HashSet<String> = HashSet::new();
    entries
        .iter()
        .map(|entry| {
            let target = safe_archive_target_with_prefix_len(
                Path::new(""),
                Path::new(&entry.name),
                dest_root_prefix_len,
            );
            let display_path: Arc<str> = target
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned().into())
                .unwrap_or_else(|| Arc::from(entry.name.as_str()));
            let inherent = inherent_unselectable_reason(entry);
            if inherent.is_some() {
                if entry.is_dir
                    && let Some(target) = &target
                {
                    dedup.register_claimed(target);
                    let mut ancestor = target.parent();
                    while let Some(dir) = ancestor {
                        if dir.as_os_str().is_empty() {
                            break;
                        }
                        dedup.register_claimed(dir);
                        ancestor = dir.parent();
                    }
                }
                return PreviewEntryInfo {
                    display_path,
                    unselectable_reason: inherent,
                };
            }
            let Some(target) = target else {
                return PreviewEntryInfo {
                    display_path,
                    unselectable_reason: Some("Unsafe path"),
                };
            };
            let mut ancestor = target.parent();
            while let Some(dir) = ancestor {
                if dir.as_os_str().is_empty() {
                    break;
                }
                if claimed_files.contains(&crate::core::filename::ntfs_casefold_key(
                    &dir.to_string_lossy(),
                )) {
                    return PreviewEntryInfo {
                        display_path,
                        unselectable_reason: Some("Path is below another file"),
                    };
                }
                ancestor = dir.parent();
            }
            let parent = target.parent().unwrap_or_else(|| Path::new(""));
            let file_name = target
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            let claimed = dedup_preview_path(parent, &file_name, &mut dedup);
            dedup.register_claimed(&claimed);
            // Claim the raw (sanitized, pre-dedup) target as a file too: a
            // later `a/b.txt` is below the archive's file `a` even when `a`
            // itself previewed deduped (`a (1)`) against a directory `a/`.
            claimed_files.insert(crate::core::filename::ntfs_casefold_key(
                &target.to_string_lossy(),
            ));
            claimed_files.insert(crate::core::filename::ntfs_casefold_key(
                &claimed.to_string_lossy(),
            ));
            let mut ancestor = claimed.parent();
            while let Some(dir) = ancestor {
                if dir.as_os_str().is_empty() {
                    break;
                }
                dedup.register_claimed(dir);
                ancestor = dir.parent();
            }
            PreviewEntryInfo {
                display_path: claimed.to_string_lossy().into_owned().into(),
                unselectable_reason: None,
            }
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteZipError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("redirect rejected: {0}")]
    Redirect(String),
    #[error("server does not support HTTP range requests (status {0})")]
    RangeUnsupported(u16),
    #[error("invalid or missing Content-Range header")]
    InvalidContentRange,
    #[error(
        "Content-Range does not match the requested bytes (expected {expected_start}-{expected_end})"
    )]
    ContentRangeMismatch {
        expected_start: u64,
        expected_end: u64,
    },
    #[error("remote ZIP response body length mismatch (expected {expected} bytes, got {actual})")]
    BodyLengthMismatch { expected: u64, actual: u64 },
    #[error("timed out waiting for {0}")]
    Timeout(&'static str),
    #[error("remote ZIP request was cancelled")]
    Cancelled,
    #[error("ZIP end-of-central-directory record not found")]
    EocdNotFound,
    #[error("ZIP central directory exceeds limit ({0} bytes)")]
    CentralDirectoryTooLarge(u64),
    #[error("ZIP central directory has too many entries (limit {0})")]
    TooManyEntries(usize),
    #[error("malformed ZIP central directory header")]
    MalformedCentralDirectory,
    #[error("unsupported ZIP compression method {0} (only stored/deflate)")]
    UnsupportedCompression(u16),
    #[error("ZIP entry '{0}' is encrypted")]
    EncryptedEntry(String),
    #[error("malformed ZIP local file header for '{0}'")]
    MalformedLocalHeader(String),
    #[error("ZIP entry '{0}' is too large for selective extraction ({1} bytes)")]
    EntryTooLarge(String, u64),
    #[error("selected ZIP entries exceed the extraction budget of {0} bytes")]
    ExtractionBudgetExceeded(u64),
    #[error("ZIP entry '{0}' has an unsafe target path")]
    UnsafeEntryPath(String),
    #[error("ZIP entry '{0}' is a symbolic link")]
    SymlinkEntry(String),
    #[error("ZIP entry '{0}' size mismatch (expected {1}, got {2})")]
    EntrySizeMismatch(String, u64, u64),
    #[error("ZIP entry '{name}' is corrupt (CRC-32 expected {expected:08x}, got {actual:08x})")]
    CrcMismatch {
        name: String,
        expected: u32,
        actual: u32,
    },
    #[error("the remote archive changed since it was inspected - inspect it again")]
    ArchiveChanged,
    #[error("{cause} - {kept} file(s) extracted before that were kept in {}", folder.display())]
    PartialExtraction {
        kept: usize,
        /// LG-R21-002: entries already present with matching size+CRC that were
        /// skipped without a fetch (not counted in `kept`, which is newly written).
        skipped_existing: usize,
        folder: PathBuf,
        cause: Box<RemoteZipError>,
    },
    #[error("failed to write {0}: {1}")]
    Write(PathBuf, String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// User-visible text for the concurrent-extraction gate (LG-R20-004): a second
/// extraction is refused (not queued) while any ZIP job is in flight.
pub const ZIP_EXTRACT_BUSY_MESSAGE: &str =
    "Another remote ZIP job is already running — wait for it to finish, then extract again.";

/// Typed extraction outcome at the engine boundary (LG-R20-002/004). The engine
/// redacts the cause text before constructing it, so a signed URL can never leak
/// through the partial-extraction notice; the structured `kept`/`folder` survive
/// so the main view can surface them even after the preview is gone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ZipExtractError {
    /// Another ZIP job was in flight; nothing was extracted by this call.
    Busy,
    /// At least one entry was published (or a CRC-verified entry was skipped,
    /// LG-R21-002) before the failure/cancellation.
    Partial {
        kept: usize,
        skipped_existing: usize,
        folder: PathBuf,
        cause: String,
    },
    /// Failure before any entry was published.
    Other(String),
}

/// Pure notice text for a partially extracted batch (LG-R20-002): the kept
/// count, the selected total and the destination folder, plus the cause.
/// LG-R21-002: when `skipped_existing > 0` a segment names the CRC-verified
/// entries that were already present and skipped without a fetch.
pub fn partial_extraction_notice(
    kept: usize,
    total_selected: usize,
    folder: &Path,
    cause: &str,
    skipped_existing: usize,
) -> String {
    let skipped_segment = if skipped_existing > 0 {
        format!("; {skipped_existing} already present and skipped")
    } else {
        String::new()
    };
    if total_selected > kept {
        format!(
            "Extracted {kept} of {total_selected} files to {} — rest not extracted ({cause}){skipped_segment}",
            folder.display()
        )
    } else {
        format!(
            "Extracted {kept} file(s) to {} — extraction stopped ({cause}){skipped_segment}",
            folder.display()
        )
    }
}

/// Pure notice text for a fully successful batch (LG-R21-002): the written
/// count and folder, plus the skipped-existing count when any entry was
/// already present with matching size+CRC and needed no fetch.
pub fn extraction_success_notice(written: usize, skipped_existing: usize, folder: &Path) -> String {
    extraction_success_notice_with_motw(written, skipped_existing, 0, folder)
}

pub fn extraction_success_notice_with_motw(
    written: usize,
    skipped_existing: usize,
    motw_failures: usize,
    folder: &Path,
) -> String {
    let mut notice = if skipped_existing > 0 {
        format!(
            "Extracted {written} file(s) to {} — {skipped_existing} already present and skipped",
            folder.display()
        )
    } else {
        format!("Extracted {written} file(s) to {}", folder.display())
    };
    if motw_failures > 0 {
        notice.push_str(&format!(
            " — Mark-of-the-Web could not be applied to {motw_failures} file(s)"
        ));
    }
    notice
}

impl ZipExtractError {
    /// Notice for the main view's persistent status line when the preview is
    /// already gone (LG-R20-002). `None` for failures that kept nothing — those
    /// stay silent on the main view exactly as a dismissed preview would.
    pub fn main_notice(&self, total_selected: usize) -> Option<String> {
        match self {
            ZipExtractError::Busy => Some(ZIP_EXTRACT_BUSY_MESSAGE.to_string()),
            ZipExtractError::Partial {
                kept,
                skipped_existing,
                folder,
                cause,
            } => Some(partial_extraction_notice(
                *kept,
                total_selected,
                folder,
                cause,
                *skipped_existing,
            )),
            ZipExtractError::Other(_) => None,
        }
    }

    /// Error text for the still-open preview (same partial notice as the main
    /// status line, so both surfaces agree on what was kept).
    pub fn preview_text(&self, total_selected: usize) -> String {
        match self {
            ZipExtractError::Busy => ZIP_EXTRACT_BUSY_MESSAGE.to_string(),
            ZipExtractError::Partial {
                kept,
                skipped_existing,
                folder,
                cause,
            } => partial_extraction_notice(*kept, total_selected, folder, cause, *skipped_existing),
            ZipExtractError::Other(message) => message.clone(),
        }
    }
}

/// Synchronous cancel probe (LG-R20-003): true once the sender has bumped the
/// watch version since this receiver was created/subscribed, or when every
/// sender is gone (preview dropped without an explicit cancel still means the
/// work must stop). The extraction passes one long-lived receiver, so a cancel
/// stays latched for every later check.
fn cancel_requested(cancel: &watch::Receiver<()>) -> bool {
    cancel.has_changed().unwrap_or(true)
}

/// Batch-loop outcome for a cancellation between entries (LG-R20-003): plain
/// `Cancelled` when nothing was published yet, otherwise a `PartialExtraction`
/// naming the kept files so the caller can surface them.
fn cancelled_outcome(kept: usize, folder: &Path, skipped_existing: usize) -> RemoteZipError {
    if kept == 0 && skipped_existing == 0 {
        RemoteZipError::Cancelled
    } else {
        RemoteZipError::PartialExtraction {
            kept,
            skipped_existing,
            folder: folder.to_path_buf(),
            cause: Box::new(RemoteZipError::Cancelled),
        }
    }
}

/// Reads a little-endian `u16` at `at`, or `None` when the slice is truncated.
fn read_u16_le(bytes: &[u8], at: usize) -> Option<u16> {
    let end = at.checked_add(2)?;
    Some(u16::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

/// Reads a little-endian `u32` at `at`, or `None` when the slice is truncated.
fn read_u32_le(bytes: &[u8], at: usize) -> Option<u32> {
    let end = at.checked_add(4)?;
    Some(u32::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

/// Reads a little-endian `u64` at `at`, or `None` when the slice is truncated.
fn read_u64_le(bytes: &[u8], at: usize) -> Option<u64> {
    let end = at.checked_add(8)?;
    Some(u64::from_le_bytes(bytes.get(at..end)?.try_into().ok()?))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CentralDirLookup {
    Bounds {
        cd_offset: u64,
        cd_size: u64,
        /// Entry count declared by the EOCD / ZIP64 EOCD record. The parsed
        /// central directory must contain exactly this many entries.
        declared_entries: u64,
    },
    /// The ZIP64 EOCD record lies before `tail_offset`; fetch 56 bytes at this offset.
    Zip64EocdAt(u64),
}

/// Parses `(central_dir_offset, central_dir_size, declared_entries)` from a
/// 56-byte ZIP64 EOCD record.
fn parse_zip64_eocd_record(record: &[u8]) -> Result<(u64, u64, u64), RemoteZipError> {
    if record.len() < 56 || &record[0..4] != b"PK\x06\x06" {
        return Err(RemoteZipError::MalformedCentralDirectory);
    }
    // LG-R21-003: caps first, mirroring the local `precheck_zip_eocd` — an
    // over-limit count/size is refused by that alone, before any structural
    // or per-entry parsing.
    let entries_64 = read_u64_le(record, 32).ok_or(RemoteZipError::MalformedCentralDirectory)?;
    if entries_64 > MAX_CENTRAL_DIR_ENTRIES as u64 {
        return Err(RemoteZipError::TooManyEntries(MAX_CENTRAL_DIR_ENTRIES));
    }
    let cd_size_64 = read_u64_le(record, 40).ok_or(RemoteZipError::MalformedCentralDirectory)?;
    if cd_size_64 > MAX_CENTRAL_DIR_BYTES {
        return Err(RemoteZipError::CentralDirectoryTooLarge(cd_size_64));
    }
    let cd_offset_64 = read_u64_le(record, 48).ok_or(RemoteZipError::MalformedCentralDirectory)?;
    // Record-size + multi-disk fields fail closed on nonzero inconsistency.
    // A zero record-size / this-disk count is treated as unspecified, not
    // multi-disk: the fixed 56-byte record was already fetched and
    // signature-checked, and the declared count is still cross-checked
    // against the parsed central directory.
    let record_size = read_u64_le(record, 4).ok_or(RemoteZipError::MalformedCentralDirectory)?;
    let disk = read_u32_le(record, 16).ok_or(RemoteZipError::MalformedCentralDirectory)?;
    let cd_disk = read_u32_le(record, 20).ok_or(RemoteZipError::MalformedCentralDirectory)?;
    let entries_this_disk =
        read_u64_le(record, 24).ok_or(RemoteZipError::MalformedCentralDirectory)?;
    if (record_size != 0 && record_size < 44)
        || disk != 0
        || cd_disk != 0
        || (entries_this_disk != 0 && entries_this_disk != entries_64)
    {
        return Err(RemoteZipError::MalformedCentralDirectory);
    }
    Ok((cd_offset_64, cd_size_64, entries_64))
}

fn locate_central_dir(tail: &[u8], tail_offset: u64) -> Result<CentralDirLookup, RemoteZipError> {
    // The real EOCD ends exactly at the end of the tail, comment included. A signature inside
    // the ZIP comment (or file data) does not satisfy that, so scan candidates from the end and
    // keep the first whose declared comment length lands exactly on the tail end.
    // A tail shorter than one EOCD record (min. 22 bytes) or than a signature
    // can never match; bail out instead of slicing past the end below.
    if tail.len() < 22 {
        return Err(RemoteZipError::EocdNotFound);
    }
    let eocd_pos = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&pos| {
            tail[pos..pos + 4] == [0x50, 0x4B, 0x05, 0x06]
                && read_u16_le(tail, pos + 20)
                    .is_some_and(|comment_len| pos + 22 + usize::from(comment_len) == tail.len())
        })
        .ok_or(RemoteZipError::EocdNotFound)?;

    let entries_16 = read_u16_le(tail, eocd_pos + 10).ok_or(RemoteZipError::EocdNotFound)?;
    let cd_size_32 = read_u32_le(tail, eocd_pos + 12).ok_or(RemoteZipError::EocdNotFound)?;
    let cd_offset_32 = read_u32_le(tail, eocd_pos + 16).ok_or(RemoteZipError::EocdNotFound)?;
    // The entry count has its own ZIP64 sentinel: `u16::MAX` means the real
    // count lives in the ZIP64 EOCD record, exactly like the size/offset.
    let has_zip64_sentinel =
        entries_16 == u16::MAX || cd_size_32 == u32::MAX || cd_offset_32 == u32::MAX;

    // Check for ZIP64 EOCD Locator immediately preceding EOCD.
    if eocd_pos >= 20 && &tail[eocd_pos - 20..eocd_pos - 16] == b"PK\x06\x07" {
        let locator_pos = eocd_pos - 20;
        let zip64_eocd_abs =
            read_u64_le(tail, locator_pos + 8).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        if let Some(rel) = zip64_eocd_abs.checked_sub(tail_offset) {
            if let Some(rel_usize) = usize::try_from(rel).ok()
                && let Some(record_end) = rel_usize.checked_add(56)
                && record_end <= tail.len()
                && &tail[rel_usize..rel_usize + 4] == b"PK\x06\x06"
            {
                let (cd_offset_64, cd_size_64, entries_64) =
                    parse_zip64_eocd_record(&tail[rel_usize..record_end])?;
                // A non-sentinel EOCD count must agree with the ZIP64
                // record; two different declared counts are malformed,
                // not a choice of which one to trust.
                if entries_16 != u16::MAX && u64::from(entries_16) != entries_64 {
                    return Err(RemoteZipError::MalformedCentralDirectory);
                }
                return Ok(CentralDirLookup::Bounds {
                    cd_offset: cd_offset_64,
                    cd_size: cd_size_64,
                    declared_entries: entries_64,
                });
            }
        } else if has_zip64_sentinel {
            return Ok(CentralDirLookup::Zip64EocdAt(zip64_eocd_abs));
        }
    }

    // A ZIP64 sentinel without an in-window ZIP64 EOCD is malformed: the real values are not
    // available here, and treating the sentinel as a literal would read the wrong directory.
    if has_zip64_sentinel {
        return Err(RemoteZipError::MalformedCentralDirectory);
    }

    // LG-R21-003: like the local precheck, enforce the EOCD entry count and
    // CD size caps before the caller allocates/fetches the central
    // directory, and before structural checks, so an over-limit archive is
    // refused by the cap alone.
    if usize::from(entries_16) > MAX_CENTRAL_DIR_ENTRIES {
        return Err(RemoteZipError::TooManyEntries(MAX_CENTRAL_DIR_ENTRIES));
    }
    let cd_size = u64::from(cd_size_32);
    if cd_size > MAX_CENTRAL_DIR_BYTES {
        return Err(RemoteZipError::CentralDirectoryTooLarge(cd_size));
    }

    // Multi-disk archives are not supported: a nonzero disk number or a
    // this-disk count below the total means the central directory named
    // here is only part of the archive.
    let disk_number = read_u16_le(tail, eocd_pos + 4).ok_or(RemoteZipError::EocdNotFound)?;
    let cd_start_disk = read_u16_le(tail, eocd_pos + 6).ok_or(RemoteZipError::EocdNotFound)?;
    let entries_this_disk = read_u16_le(tail, eocd_pos + 8).ok_or(RemoteZipError::EocdNotFound)?;
    if disk_number != 0 || cd_start_disk != 0 || entries_this_disk != entries_16 {
        return Err(RemoteZipError::MalformedCentralDirectory);
    }
    // The CD position is deliberately not validated against the EOCD here,
    // exactly as on the ZIP64 path above: this is a bounds parser, and the
    // caller validates the fetched range, the declared entry count and the
    // strictly parsed directory bytes before trusting any entry.
    Ok(CentralDirLookup::Bounds {
        cd_offset: u64::from(cd_offset_32),
        cd_size,
        declared_entries: u64::from(entries_16),
    })
}

/// Parses `(central_dir_offset, central_dir_size)` from the tail slice of a ZIP archive.
pub fn parse_central_dir_bounds(
    tail: &[u8],
    tail_offset: u64,
) -> Result<(u64, u64), RemoteZipError> {
    match locate_central_dir(tail, tail_offset)? {
        CentralDirLookup::Bounds {
            cd_offset, cd_size, ..
        } => Ok((cd_offset, cd_size)),
        CentralDirLookup::Zip64EocdAt(_) => Err(RemoteZipError::MalformedCentralDirectory),
    }
}

/// CP437 high-half mapping (0x80..=0xFF), the ZIP legacy name encoding.
const CP437_HIGH: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', 'É', 'æ', 'Æ',
    'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', 'á', 'í', 'ó', 'ú', 'ñ', 'Ñ',
    'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕',
    '╣', '║', '╗', '╝', '╜', '╛', '┐', '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦',
    '╠', '═', '╬', '╧', '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐',
    '▀', 'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', '≡', '±',
    '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{00a0}',
];

/// Decodes a ZIP entry name: UTF-8 when flag bit 11 says so. Without the
/// flag the spec encoding is CP437; a name that is nevertheless valid
/// non-ASCII UTF-8 (many writers omit the flag) is kept as UTF-8 instead of
/// being mangled through CP437.
fn decode_zip_name(bytes: &[u8], flags: u16) -> String {
    if flags & FLAG_UTF8_NAME != 0 {
        return String::from_utf8_lossy(bytes).into_owned();
    }
    if bytes.iter().any(|b| *b >= 0x80)
        && let Ok(text) = std::str::from_utf8(bytes)
    {
        return text.to_string();
    }
    bytes
        .iter()
        .map(|b| {
            if *b < 0x80 {
                char::from(*b)
            } else {
                CP437_HIGH[usize::from(b - 0x80)]
            }
        })
        .collect()
}

/// Parses ZIP entries directly from the Central Directory bytes without touching file payloads.
pub fn parse_entries_from_central_dir(
    cd_bytes: &[u8],
) -> Result<Vec<RemoteZipEntry>, RemoteZipError> {
    parse_entries_from_central_dir_with_limit(cd_bytes, MAX_CENTRAL_DIR_ENTRIES)
}

/// Like [`parse_entries_from_central_dir`], but the parsed count must equal
/// the count declared by the EOCD / ZIP64 EOCD record: a central directory
/// holding more or fewer entries than declared is malformed, not a listing
/// to preview (the extra/missing entries would desync every later check
/// that trusts the declared count).
fn parse_entries_from_central_dir_declared(
    cd_bytes: &[u8],
    declared_entries: u64,
) -> Result<Vec<RemoteZipEntry>, RemoteZipError> {
    let entries = parse_entries_from_central_dir(cd_bytes)?;
    if entries.len() as u64 != declared_entries {
        return Err(RemoteZipError::MalformedCentralDirectory);
    }
    Ok(entries)
}

fn parse_entries_from_central_dir_with_limit(
    cd_bytes: &[u8],
    max_entries: usize,
) -> Result<Vec<RemoteZipEntry>, RemoteZipError> {
    let mut entries = Vec::new();
    let mut pos = 0usize;

    while pos < cd_bytes.len() {
        // LG-R22: a central-directory digital signature record
        // (`PK\x05\x05`, APPNOTE 4.3.12) trails the file headers inside
        // the declared CD size but is not an entry. Signed archives are
        // legitimate; accept the record only as the exact CD tail.
        if cd_bytes[pos..].starts_with(b"PK\x05\x05") {
            let sig_len = usize::from(
                read_u16_le(cd_bytes, pos + 4).ok_or(RemoteZipError::MalformedCentralDirectory)?,
            );
            if pos + 6 + sig_len != cd_bytes.len() {
                return Err(RemoteZipError::MalformedCentralDirectory);
            }
            break;
        }
        if entries.len() >= max_entries {
            return Err(RemoteZipError::TooManyEntries(max_entries));
        }
        if pos + CD_FIXED_LEN > cd_bytes.len() || &cd_bytes[pos..pos + 4] != CD_HEADER_SIG {
            return Err(RemoteZipError::MalformedCentralDirectory);
        }

        let flags =
            read_u16_le(cd_bytes, pos + 8).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let method =
            read_u16_le(cd_bytes, pos + 10).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let crc32 =
            read_u32_le(cd_bytes, pos + 16).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let compressed_32 =
            read_u32_le(cd_bytes, pos + 20).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let uncompressed_32 =
            read_u32_le(cd_bytes, pos + 24).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let name_len = usize::from(
            read_u16_le(cd_bytes, pos + 28).ok_or(RemoteZipError::MalformedCentralDirectory)?,
        );
        let extra_len = usize::from(
            read_u16_le(cd_bytes, pos + 30).ok_or(RemoteZipError::MalformedCentralDirectory)?,
        );
        let comment_len = usize::from(
            read_u16_le(cd_bytes, pos + 32).ok_or(RemoteZipError::MalformedCentralDirectory)?,
        );
        let local_offset_32 =
            read_u32_le(cd_bytes, pos + 42).ok_or(RemoteZipError::MalformedCentralDirectory)?;

        let name_start = pos + CD_FIXED_LEN;
        let extra_start = name_start + name_len;
        let next_pos = extra_start + extra_len + comment_len;
        if next_pos > cd_bytes.len() {
            return Err(RemoteZipError::MalformedCentralDirectory);
        }

        let name = decode_zip_name(&cd_bytes[name_start..extra_start], flags);
        let (uncompressed_size, compressed_size, local_header_offset) = resolve_zip64_fields(
            uncompressed_32,
            compressed_32,
            local_offset_32,
            &cd_bytes[extra_start..extra_start + extra_len],
        )?;
        let is_dir = name.ends_with('/') || name.ends_with('\\');
        let version_made_by =
            read_u16_le(cd_bytes, pos + 4).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let external_attrs =
            read_u32_le(cd_bytes, pos + 38).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let unix_type = (external_attrs >> 16) & 0o170000;
        let is_symlink = matches!(version_made_by >> 8, 3 | 19) && unix_type == 0o120000;
        let is_non_file = matches!(version_made_by >> 8, 3 | 19)
            && unix_type != 0
            && unix_type != 0o100000
            && unix_type != 0o040000
            && unix_type != 0o120000;

        entries.push(RemoteZipEntry {
            name,
            compressed_size,
            uncompressed_size,
            is_dir,
            is_symlink,
            is_non_file,
            method,
            local_header_offset,
            flags,
            crc32,
        });
        pos = next_pos;
    }

    Ok(entries)
}

fn resolve_zip64_fields(
    uncompressed_32: u32,
    compressed_32: u32,
    local_offset_32: u32,
    extra: &[u8],
) -> Result<(u64, u64, u64), RemoteZipError> {
    let mut uncompressed = u64::from(uncompressed_32);
    let mut compressed = u64::from(compressed_32);
    let mut local_offset = u64::from(local_offset_32);
    if uncompressed_32 != u32::MAX && compressed_32 != u32::MAX && local_offset_32 != u32::MAX {
        return Ok((uncompressed, compressed, local_offset));
    }

    let mut idx = 0usize;
    let mut saw_zip64 = false;
    while idx + 4 <= extra.len() {
        let tag = read_u16_le(extra, idx).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let len = usize::from(
            read_u16_le(extra, idx + 2).ok_or(RemoteZipError::MalformedCentralDirectory)?,
        );
        idx += 4;
        let end = idx
            .checked_add(len)
            .ok_or(RemoteZipError::MalformedCentralDirectory)?;
        if end > extra.len() {
            break;
        }
        if tag == 0x0001 {
            saw_zip64 = true;
            let mut field_off = 0usize;
            if uncompressed_32 == u32::MAX {
                if field_off + 8 > len {
                    return Err(RemoteZipError::MalformedCentralDirectory);
                }
                uncompressed = read_u64_le(extra, idx + field_off)
                    .ok_or(RemoteZipError::MalformedCentralDirectory)?;
                field_off += 8;
            }
            if compressed_32 == u32::MAX {
                if field_off + 8 > len {
                    return Err(RemoteZipError::MalformedCentralDirectory);
                }
                compressed = read_u64_le(extra, idx + field_off)
                    .ok_or(RemoteZipError::MalformedCentralDirectory)?;
                field_off += 8;
            }
            if local_offset_32 == u32::MAX {
                if field_off + 8 > len {
                    return Err(RemoteZipError::MalformedCentralDirectory);
                }
                local_offset = read_u64_le(extra, idx + field_off)
                    .ok_or(RemoteZipError::MalformedCentralDirectory)?;
            }
            break;
        }
        idx = end;
    }
    if !saw_zip64 {
        // A 0xFFFFFFFF field is only a sentinel when the ZIP64 extra field supplies the real
        // value. Without it the size/offset is unknown, not a literal 4 GiB.
        return Err(RemoteZipError::MalformedCentralDirectory);
    }
    Ok((uncompressed, compressed, local_offset))
}

/// Delegates to the canonical parser in `crate::core::http`; kept under this name for the
/// existing remote-ZIP callers and tests.
fn parse_content_range_bounds(header: &str) -> Option<(u64, u64, Option<u64>)> {
    parse_content_range(header)
}

async fn with_cancel<T, F>(cancel: &watch::Receiver<()>, future: F) -> Result<T, RemoteZipError>
where
    F: Future<Output = Result<T, RemoteZipError>>,
{
    let mut cancel = cancel.clone();
    tokio::select! {
        _ = cancel.changed() => Err(RemoteZipError::Cancelled),
        result = future => result,
    }
}

async fn send_range_request(
    client: &Client,
    url: &str,
    extra_headers: &HeaderMap,
    range: String,
    validator: Option<&str>,
    header_timeout: Duration,
    cancel: &watch::Receiver<()>,
) -> Result<Response, RemoteZipError> {
    let mut req = client
        .get(url)
        .headers(extra_headers.clone())
        .header(RANGE, range)
        .header(ACCEPT_ENCODING, "identity");
    // The validator can come from on-disk state; never forward header-invalid
    // values (CR/LF would panic or error-loop the request build) — and never
    // silently drop one either: without If-Range a 206 proves nothing about
    // identity, so an invalid validator fails as ArchiveChanged (re-inspect).
    if let Some(validator) = validator {
        if !header_value_is_valid(validator) {
            return Err(RemoteZipError::ArchiveChanged);
        }
        req = req.header(IF_RANGE, validator);
    }
    with_cancel(cancel, async {
        match tokio::time::timeout(
            header_timeout,
            send_with_origin_guarded_redirects(client, req),
        )
        .await
        {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(err)) => Err(match err {
                RedirectError::Http(err) => RemoteZipError::Http(err),
                other => RemoteZipError::Redirect(other.to_string()),
            }),
            Err(_) => Err(RemoteZipError::Timeout("HTTP response headers")),
        }
    })
    .await
}

/// Reads a response body, refusing to buffer more than `expected_len` bytes. An over-long
/// `Content-Length` is rejected from the header before any payload is read, and the streamed body
/// is hard-capped so a lying/chunked server cannot make us buffer an unbounded response.
async fn read_response_body(
    response: Response,
    expected_len: u64,
    body_timeout: Duration,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<u8>, RemoteZipError> {
    if let Some(declared) = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        && declared > expected_len
    {
        return Err(RemoteZipError::BodyLengthMismatch {
            expected: expected_len,
            actual: declared,
        });
    }

    let mut response = response;
    with_cancel(cancel, async {
        // Idle timeout per chunk (LG-003): a healthy-but-slow body keeps making progress and
        // must not fail just because the whole transfer exceeds `body_timeout`. Only a stall
        // of `body_timeout` without a single byte times out.
        // Every caller bounds `expected_len` (tail window, central directory, or a
        // size-capped entry), so preallocating avoids growth copies without letting a
        // server declare a body larger than the cap checked above.
        let mut body: Vec<u8> = Vec::with_capacity(expected_len as usize);
        loop {
            let chunk = match tokio::time::timeout(body_timeout, response.chunk()).await {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(err)) => return Err(RemoteZipError::Http(err)),
                Err(_) => return Err(RemoteZipError::Timeout("HTTP response body")),
            };
            let Some(chunk) = chunk else { break };
            // Reject before extending: the allocation never exceeds the
            // expected length, not even by one transport chunk.
            if body.len() as u64 + chunk.len() as u64 > expected_len {
                return Err(RemoteZipError::BodyLengthMismatch {
                    expected: expected_len,
                    actual: body.len() as u64 + chunk.len() as u64,
                });
            }
            body.extend_from_slice(&chunk);
        }
        Ok::<Vec<u8>, RemoteZipError>(body)
    })
    .await
}

fn ensure_partial_content(response: &Response) -> Result<(), RemoteZipError> {
    let status = response.status().as_u16();
    if status == 206 {
        Ok(())
    } else {
        Err(RemoteZipError::RangeUnsupported(status))
    }
}

/// `200` in answer to `If-Range` means the validator no longer matches the remote file.
/// A `206` is not proof by itself: servers that ignore `If-Range` (Azure
/// Blob) answer 206 for a replaced archive too, so when we sent a validator
/// the `206` must repeat the exact same validator of the same kind (`ETag` vs
/// `Last-Modified`), matching `ranged.rs`'s strict rule.
fn ensure_same_archive(response: &Response, validator: Option<&str>) -> Result<(), RemoteZipError> {
    if validator.is_some() && response.status().as_u16() == 200 {
        return Err(RemoteZipError::ArchiveChanged);
    }
    ensure_partial_content(response)?;
    let response_etag = header_str(response.headers(), ETAG);
    let response_lm = header_str(response.headers(), LAST_MODIFIED);
    if response_validator_mismatch(validator, response_etag.as_deref(), response_lm.as_deref())
        || response_validator_missing(validator, response_etag.as_deref(), response_lm.as_deref())
    {
        return Err(RemoteZipError::ArchiveChanged);
    }
    Ok(())
}

fn validate_content_range(
    value: &str,
    expected_start: u64,
    expected_end: u64,
    expected_total: Option<u64>,
) -> Result<(), RemoteZipError> {
    let (start, end, total) =
        parse_content_range_bounds(value).ok_or(RemoteZipError::InvalidContentRange)?;
    if start != expected_start || end != expected_end {
        return Err(RemoteZipError::ContentRangeMismatch {
            expected_start,
            expected_end,
        });
    }
    // LG-R12-002: a numeric total that disagrees with the tail's total means the bytes no
    // longer come from the inspected archive (the validator-less splice). A `*` total
    // cannot be compared and keeps the previous behaviour.
    if let (Some(expected), Some(actual)) = (expected_total, total)
        && expected != actual
    {
        return Err(RemoteZipError::ArchiveChanged);
    }
    Ok(())
}

fn ensure_body_len(expected: u64, actual: usize) -> Result<(), RemoteZipError> {
    if actual as u64 == expected {
        Ok(())
    } else {
        Err(RemoteZipError::BodyLengthMismatch {
            expected,
            actual: actual as u64,
        })
    }
}

/// The last bytes of a remote archive and what identifies the version they came from.
struct ArchiveTail {
    offset: u64,
    bytes: Vec<u8>,
    validator: Option<String>,
    /// Numeric `Content-Range` total of the tail response, when the server sent one.
    total: Option<u64>,
}

/// Statuses of a server that serves ranges but not the suffix form `bytes=-N`. The storage
/// behind GitHub release assets (Azure Blob) answers `501 Unsupported client range`.
fn is_suffix_range_refusal(status: u16) -> bool {
    matches!(status, 400 | 416 | 501)
}

fn response_validator(response: &Response) -> Option<String> {
    strong_validator(
        header_str(response.headers(), ETAG).as_deref(),
        header_str(response.headers(), LAST_MODIFIED).as_deref(),
        header_str(response.headers(), DATE).as_deref(),
    )
}

fn content_range_of(response: &Response) -> Result<(u64, u64, Option<u64>), RemoteZipError> {
    response
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(parse_content_range_bounds)
        .ok_or(RemoteZipError::InvalidContentRange)
}

/// Anchors a suffix-range (`bytes=-N`) tail response at the end of the
/// file, exactly like the explicit-window fallback below constructs it:
/// a numeric total is required and `end + 1 == total`. The window may be
/// shorter than requested (LG-R22: servers that cap a range response,
/// e.g. at 64 KiB, still deliver an anchored tail the EOCD search can
/// use; a missing central directory is fetched explicitly afterwards),
/// but never longer than requested, never before the last
/// `TAIL_FETCH_BYTES`, and never too short to hold an EOCD record.
/// Without this a server could answer the suffix request with any earlier
/// window and the EOCD search would run over bytes that are not the tail.
/// Returns the expected body length.
fn validate_suffix_tail_range(
    offset: u64,
    end: u64,
    total: Option<u64>,
) -> Result<u64, RemoteZipError> {
    let Some(total) = total else {
        return Err(RemoteZipError::InvalidContentRange);
    };
    let window = end.checked_sub(offset).and_then(|span| span.checked_add(1));
    let Some(window) = window else {
        return Err(RemoteZipError::InvalidContentRange);
    };
    if total == 0
        || end.checked_add(1) != Some(total)
        || window > TAIL_FETCH_BYTES.min(total)
        || offset < total.saturating_sub(TAIL_FETCH_BYTES)
        || (window < 22 && window != total)
    {
        return Err(RemoteZipError::InvalidContentRange);
    }
    Ok(window)
}

/// Fetches the tail window: with one suffix request, or, where the server refuses that form,
/// by learning the size from a one-byte range and naming the window explicitly.
async fn fetch_tail(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    cancel: &watch::Receiver<()>,
) -> Result<ArchiveTail, RemoteZipError> {
    let request = |range: String, validator: Option<String>| async move {
        send_range_request(
            client,
            url,
            extra_headers,
            range,
            validator.as_deref(),
            ZIP_HEADER_TIMEOUT,
            cancel,
        )
        .await
    };

    let suffix = request(format!("bytes=-{TAIL_FETCH_BYTES}"), None).await?;
    let suffix_status = suffix.status().as_u16();
    // LG-R22: a suffix answer that cannot be anchored — refused status,
    // `200` (range ignored for the suffix form only), a `*` total, or a
    // window that is not the file tail — falls back to the explicit
    // probe+window path instead of failing the inspection outright.
    // Servers differ here (Azure 501, `*` totals, suffix-blind CDNs);
    // the explicit window is anchored by construction, so the fallback
    // does not weaken the anti-splice check. Other statuses (401/403/
    // 404/5xx) are definitive and never retried as a probe.
    let suffix_anchor = if suffix_status == 206 {
        content_range_of(&suffix)
            .ok()
            .and_then(|(offset, end, total)| {
                validate_suffix_tail_range(offset, end, total)
                    .ok()
                    .map(|_| (offset, end, total))
            })
    } else {
        None
    };
    let (response, offset, end, validator, total) = if suffix_anchor.is_none()
        && (is_suffix_range_refusal(suffix_status) || suffix_status == 200 || suffix_status == 206)
    {
        let probe = request("bytes=0-0".to_string(), None).await?;
        ensure_partial_content(&probe)?;
        let validator = response_validator(&probe);
        let (_, _, total) = content_range_of(&probe)?;
        drop(probe);

        // Without a numeric total the explicit window cannot be named; the suffix form
        // above already failed, so there is no usable fallback for this server.
        let Some(total) = total else {
            return Err(RemoteZipError::InvalidContentRange);
        };
        let offset = total.saturating_sub(TAIL_FETCH_BYTES);
        let end = total.saturating_sub(1);
        let tail = request(format!("bytes={offset}-{end}"), validator.clone()).await?;
        ensure_same_archive(&tail, validator.as_deref())?;
        let (got_offset, got_end, got_total) = content_range_of(&tail)?;
        // Azure Blob ignores a stale `If-Range`, so the size is checked as well.
        if got_total.is_some_and(|t| t != total) {
            return Err(RemoteZipError::ArchiveChanged);
        }
        if (got_offset, got_end) != (offset, end) {
            return Err(RemoteZipError::ContentRangeMismatch {
                expected_start: offset,
                expected_end: end,
            });
        }
        (tail, offset, end, validator, Some(total))
    } else if let Some((offset, end, total)) = suffix_anchor {
        let validator = response_validator(&suffix);
        (suffix, offset, end, validator, total)
    } else {
        // Definitive non-206 status (401/403/404/5xx): no probe retry.
        return Err(RemoteZipError::RangeUnsupported(suffix_status));
    };

    let expected = end.saturating_sub(offset).saturating_add(1);
    if expected > TAIL_FETCH_BYTES {
        return Err(RemoteZipError::InvalidContentRange);
    }
    let bytes = read_response_body(response, expected, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(expected, bytes.len())?;
    Ok(ArchiveTail {
        offset,
        bytes,
        validator,
        total,
    })
}

/// Inspects a remote ZIP archive's file list using a few small HTTP Range requests.
pub async fn inspect_remote_zip(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    cancel: &watch::Receiver<()>,
) -> Result<RemoteZipIndex, RemoteZipError> {
    let ArchiveTail {
        offset: tail_offset,
        bytes: tail_bytes,
        validator,
        total,
    } = fetch_tail(client, url, extra_headers, cancel).await?;

    let (cd_offset, cd_size, declared_entries) = match locate_central_dir(&tail_bytes, tail_offset)?
    {
        CentralDirLookup::Bounds {
            cd_offset,
            cd_size,
            declared_entries,
        } => (cd_offset, cd_size, declared_entries),
        CentralDirLookup::Zip64EocdAt(zip64_offset) => {
            let record_end = zip64_offset
                .checked_add(56)
                .ok_or(RemoteZipError::MalformedCentralDirectory)?;
            if record_end > tail_offset.saturating_add(tail_bytes.len() as u64) {
                return Err(RemoteZipError::MalformedCentralDirectory);
            }
            let expected_end = record_end - 1;
            let resp_z64 = send_range_request(
                client,
                url,
                extra_headers,
                format!("bytes={zip64_offset}-{expected_end}"),
                validator.as_deref(),
                ZIP_HEADER_TIMEOUT,
                cancel,
            )
            .await?;
            ensure_same_archive(&resp_z64, validator.as_deref())?;
            let cr_z64 = resp_z64
                .headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .ok_or(RemoteZipError::InvalidContentRange)?;
            validate_content_range(cr_z64, zip64_offset, expected_end, total)?;
            let record_bytes = read_response_body(resp_z64, 56, ZIP_BODY_TIMEOUT, cancel).await?;
            ensure_body_len(56, record_bytes.len())?;
            parse_zip64_eocd_record(&record_bytes)?
        }
    };
    if cd_size == 0 {
        // An empty central directory is only valid for a declared-empty
        // archive; declared entries with no directory bytes are malformed.
        if declared_entries != 0 {
            return Err(RemoteZipError::MalformedCentralDirectory);
        }
        return Ok(RemoteZipIndex {
            entries: Vec::new(),
            validator,
            total_bytes: total,
        });
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or(RemoteZipError::MalformedCentralDirectory)?;

    if cd_offset >= tail_offset && cd_end <= tail_offset.saturating_add(tail_bytes.len() as u64) {
        let rel_start = (cd_offset - tail_offset) as usize;
        let rel_end = rel_start + cd_size as usize;
        let entries = parse_entries_from_central_dir_declared(
            &tail_bytes[rel_start..rel_end],
            declared_entries,
        )?;
        return Ok(RemoteZipIndex {
            entries,
            validator,
            total_bytes: total,
        });
    }

    let expected_end = cd_end.saturating_sub(1);
    let resp2 = send_range_request(
        client,
        url,
        extra_headers,
        format!("bytes={cd_offset}-{expected_end}"),
        validator.as_deref(),
        ZIP_HEADER_TIMEOUT,
        cancel,
    )
    .await?;
    ensure_same_archive(&resp2, validator.as_deref())?;
    let cr2 = resp2
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or(RemoteZipError::InvalidContentRange)?;
    validate_content_range(cr2, cd_offset, expected_end, total)?;
    let cd_bytes = read_response_body(resp2, cd_size, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(cd_size, cd_bytes.len())?;
    let entries = parse_entries_from_central_dir_declared(&cd_bytes, declared_entries)?;
    Ok(RemoteZipIndex {
        entries,
        validator,
        total_bytes: total,
    })
}

fn echoed_validator(response: &Response, expected: &str) -> Option<String> {
    let expected = expected.trim();
    let header = if expected.starts_with('"') || expected.starts_with("W/\"") {
        ETAG
    } else {
        LAST_MODIFIED
    };
    header_str(response.headers(), header)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

/// Whether a one-byte tail probe still describes the cached archive (PREVCACHE-001).
/// A differing validator or numeric total means changed. With a cached validator, the
/// probe must echo the same validator (a bare `206` without a matching validator cannot
/// prove an `If-Range`-ignoring server kept the same archive). With no cached validator,
/// the probed numeric total must confirm the cached one; a `*` total cannot.
fn revalidation_unchanged(
    cached_validator: Option<&str>,
    cached_total: Option<u64>,
    probed_validator: Option<&str>,
    probed_total: Option<u64>,
) -> bool {
    if let (Some(cached), Some(probed)) = (cached_total, probed_total)
        && cached != probed
    {
        return false;
    }
    if let Some(cached) = cached_validator {
        return probed_validator == Some(cached);
    }
    cached_total.is_some() && probed_total == cached_total
}

/// Cheaply revalidates a cached [`RemoteZipIndex`] with ONE tail range fetch: the last
/// byte (`bytes=-1`) carrying the cached validator as `If-Range` when present. Returns
/// the (possibly refreshed) validator/total on `Ok`; `ArchiveChanged` (or any probe
/// failure) tells the caller to run a full [`inspect_remote_zip`] instead. Splice-safe
/// gate: with neither a cached validator nor a numeric total there is nothing to
/// compare, so this always fails and the caller must inspect fully.
pub async fn revalidate_remote_zip(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    cancel: &watch::Receiver<()>,
    cached_validator: Option<&str>,
    cached_total: Option<u64>,
) -> Result<(Option<String>, Option<u64>), RemoteZipError> {
    if cached_validator.is_none() && cached_total.is_none() {
        return Err(RemoteZipError::ArchiveChanged);
    }
    let resp = send_range_request(
        client,
        url,
        extra_headers,
        "bytes=-1".to_string(),
        cached_validator,
        ZIP_HEADER_TIMEOUT,
        cancel,
    )
    .await?;
    ensure_same_archive(&resp, cached_validator)?;
    let (start, end, total) = content_range_of(&resp)?;
    if end != start {
        return Err(RemoteZipError::InvalidContentRange);
    }
    // Suffix-range anchoring, like `fetch_tail`: a numeric total must place
    // this one byte at the very end of the file, not anywhere inside it.
    if total.is_some_and(|total| end.checked_add(1) != Some(total)) {
        return Err(RemoteZipError::InvalidContentRange);
    }
    let validator = match cached_validator {
        Some(expected) => echoed_validator(&resp, expected),
        None => response_validator(&resp),
    };
    if !revalidation_unchanged(cached_validator, cached_total, validator.as_deref(), total) {
        return Err(RemoteZipError::ArchiveChanged);
    }
    let body = read_response_body(resp, 1, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(1, body.len())?;
    Ok((
        validator.or_else(|| cached_validator.map(str::to_string)),
        total.or(cached_total),
    ))
}

/// Byte offset of the entry payload relative to the start of its Local File Header.
pub fn local_payload_offset(local_header: &[u8], entry_name: &str) -> Result<u64, RemoteZipError> {
    if local_header.len() < LOCAL_HEADER_LEN || &local_header[0..4] != LOCAL_HEADER_SIG {
        return Err(RemoteZipError::MalformedLocalHeader(entry_name.to_string()));
    }
    let name_len = u64::from(
        read_u16_le(local_header, 26)
            .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry_name.to_string()))?,
    );
    let extra_len = u64::from(
        read_u16_le(local_header, 28)
            .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry_name.to_string()))?,
    );
    Ok(LOCAL_HEADER_LEN as u64 + name_len + extra_len)
}

/// Cross-checks a Local File Header against its Central Directory entry:
/// name, compression method and general-purpose flags must agree, or the
/// archive is inconsistent and the payload must not be interpreted under
/// the CD entry's identity (CRC alone does not bind the name/method).
fn validate_local_header(
    entry: &RemoteZipEntry,
    local_header: &[u8],
    local_name: &[u8],
) -> Result<(), RemoteZipError> {
    let malformed = || RemoteZipError::MalformedLocalHeader(entry.name.clone());
    if local_header.len() < LOCAL_HEADER_LEN || &local_header[0..4] != LOCAL_HEADER_SIG {
        return Err(malformed());
    }
    let local_flags = read_u16_le(local_header, 6).ok_or_else(malformed)?;
    let local_method = read_u16_le(local_header, 8).ok_or_else(malformed)?;
    if local_flags != entry.flags || local_method != entry.method {
        return Err(malformed());
    }
    if decode_zip_name(local_name, local_flags) != entry.name {
        return Err(malformed());
    }
    Ok(())
}

/// Decompresses one entry's payload (`stored` or `deflate`) with the advertised size as the cap.
/// Test-only: production extraction streams entries instead of buffering them
/// whole; this buffered form exists for the unit tests below.
#[cfg(test)]
pub fn decompress_entry(
    entry: &RemoteZipEntry,
    compressed: &[u8],
) -> Result<Vec<u8>, RemoteZipError> {
    if entry.flags & FLAG_ENCRYPTED != 0 {
        return Err(RemoteZipError::EncryptedEntry(entry.name.clone()));
    }
    if entry.uncompressed_size > MAX_SELECTIVE_ENTRY_BYTES {
        return Err(RemoteZipError::EntryTooLarge(
            entry.name.clone(),
            entry.uncompressed_size,
        ));
    }

    let mut out = Vec::with_capacity(
        usize::try_from(entry.uncompressed_size)
            .unwrap_or(0)
            .min(8 * 1024 * 1024),
    );
    match entry.method {
        METHOD_STORED => {
            if compressed.len() as u64 != entry.compressed_size {
                return Err(RemoteZipError::EntrySizeMismatch(
                    entry.name.clone(),
                    entry.compressed_size,
                    compressed.len() as u64,
                ));
            }
            out.extend_from_slice(compressed);
        }
        METHOD_DEFLATE => {
            let mut decoder = flate2::read::DeflateDecoder::new(compressed);
            let mut limited = (&mut decoder).take(entry.uncompressed_size.saturating_add(1));
            limited.read_to_end(&mut out)?;
            if decoder.total_in() != compressed.len() as u64
                || compressed.len() as u64 != entry.compressed_size
            {
                return Err(RemoteZipError::EntrySizeMismatch(
                    entry.name.clone(),
                    entry.compressed_size,
                    decoder.total_in(),
                ));
            }
            if out.len() as u64 > entry.uncompressed_size {
                return Err(RemoteZipError::EntrySizeMismatch(
                    entry.name.clone(),
                    entry.uncompressed_size,
                    out.len() as u64,
                ));
            }
        }
        other => return Err(RemoteZipError::UnsupportedCompression(other)),
    }

    if out.len() as u64 != entry.uncompressed_size {
        return Err(RemoteZipError::EntrySizeMismatch(
            entry.name.clone(),
            entry.uncompressed_size,
            out.len() as u64,
        ));
    }
    let mut crc = flate2::Crc::new();
    crc.update(&out);
    if crc.sum() != entry.crc32 {
        return Err(RemoteZipError::CrcMismatch {
            name: entry.name.clone(),
            expected: entry.crc32,
            actual: crc.sum(),
        });
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
async fn fetch_range(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    start: u64,
    end_inclusive: u64,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<u8>, RemoteZipError> {
    let resp = send_range_request(
        client,
        url,
        extra_headers,
        format!("bytes={start}-{end_inclusive}"),
        validator,
        ZIP_HEADER_TIMEOUT,
        cancel,
    )
    .await?;
    ensure_same_archive(&resp, validator)?;
    let header = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or(RemoteZipError::InvalidContentRange)?;
    validate_content_range(header, start, end_inclusive, expected_total)?;
    let expected = end_inclusive.saturating_sub(start).saturating_add(1);
    let body = read_response_body(resp, expected, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(expected, body.len())?;
    Ok(body)
}

/// Opens the ranged response for one entry's compressed payload and returns it together with the
/// exact number of payload bytes the server must deliver.
async fn open_entry_payload(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<(Response, u64), RemoteZipError> {
    if entry.flags & FLAG_ENCRYPTED != 0 {
        return Err(RemoteZipError::EncryptedEntry(entry.name.clone()));
    }
    if entry.compressed_size > MAX_SELECTIVE_ENTRY_BYTES {
        return Err(RemoteZipError::EntryTooLarge(
            entry.name.clone(),
            entry.compressed_size,
        ));
    }

    let start = probe_entry_local_header(
        client,
        url,
        extra_headers,
        entry,
        validator,
        expected_total,
        cancel,
    )
    .await?;
    if entry.compressed_size == 0 {
        return Err(RemoteZipError::MalformedLocalHeader(entry.name.clone()));
    }
    let end = start
        .checked_add(entry.compressed_size - 1)
        .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
    if let Some(total) = expected_total
        && end >= total
    {
        return Err(RemoteZipError::MalformedLocalHeader(entry.name.clone()));
    }
    let expected = end.saturating_sub(start).saturating_add(1);

    let resp = send_range_request(
        client,
        url,
        extra_headers,
        format!("bytes={start}-{end}"),
        validator,
        ZIP_HEADER_TIMEOUT,
        cancel,
    )
    .await?;
    ensure_same_archive(&resp, validator)?;
    let header = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or(RemoteZipError::InvalidContentRange)?;
    validate_content_range(header, start, end, expected_total)?;
    Ok((resp, expected))
}

/// Fetches and cross-validates the entry's Local File Header (name, method,
/// flags against the Central Directory) and returns the payload start.
/// Empty entries go through this probe too: a zero-length entry must not
/// publish without proving the archive still holds that entry at that
/// offset under the inspected identity.
#[allow(clippy::too_many_arguments)]
async fn probe_entry_local_header(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<u64, RemoteZipError> {
    let header_end = entry
        .local_header_offset
        .checked_add(LOCAL_HEADER_LEN as u64 - 1)
        .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
    let header = fetch_range(
        client,
        url,
        extra_headers,
        entry.local_header_offset,
        header_end,
        validator,
        expected_total,
        cancel,
    )
    .await?;
    if header.len() < LOCAL_HEADER_LEN {
        return Err(RemoteZipError::MalformedLocalHeader(entry.name.clone()));
    }
    let payload_offset = local_payload_offset(&header, &entry.name)?;
    let local_name_len = u64::from(
        read_u16_le(&header, 26)
            .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?,
    );
    let local_name = if local_name_len == 0 {
        Vec::new()
    } else {
        let name_start = entry
            .local_header_offset
            .checked_add(LOCAL_HEADER_LEN as u64)
            .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
        let name_end = name_start
            .checked_add(local_name_len - 1)
            .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
        fetch_range(
            client,
            url,
            extra_headers,
            name_start,
            name_end,
            validator,
            expected_total,
            cancel,
        )
        .await?
    };
    validate_local_header(entry, &header, &local_name)?;
    entry
        .local_header_offset
        .checked_add(payload_offset)
        .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))
}

/// Fetches only one entry's compressed payload via two small HTTP Range requests.
/// Test-only: production extraction streams through its own ranged reader.
#[cfg(test)]
pub async fn fetch_entry_compressed(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<u8>, RemoteZipError> {
    if entry.compressed_size == 0 {
        if entry.flags & FLAG_ENCRYPTED != 0 {
            return Err(RemoteZipError::EncryptedEntry(entry.name.clone()));
        }
        return Ok(Vec::new());
    }
    let (response, expected) = open_entry_payload(
        client,
        url,
        extra_headers,
        entry,
        validator,
        expected_total,
        cancel,
    )
    .await?;
    let body = read_response_body(response, expected, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(expected, body.len())?;
    Ok(body)
}

/// Where selected entries are written, and the Mark-of-the-Web each of them receives.
#[derive(Debug, Clone, Copy)]
pub struct ExtractDestination<'a> {
    pub root: &'a Path,
    /// Trusted base the destination root is built below (the configured download
    /// folder). Never itself checked — it may legitimately be a junction — but
    /// every component of `root` strictly below it (stem folder, subfolder) must
    /// be reparse-free before anything is written (LG-R20-001).
    pub trusted_base: &'a Path,
    pub zone: Option<&'a ZoneMark>,
}

/// A bounded bridge from the async HTTP stream to the blocking extraction thread. Backpressure
/// comes from the channel capacity, so peak memory stays at a few chunks instead of the whole
/// compressed and uncompressed entry.
struct ChannelReader {
    rx: mpsc::Receiver<Result<Bytes, RemoteZipError>>,
    pending: Bytes,
    pos: usize,
    terminal: Option<RemoteZipError>,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<Result<Bytes, RemoteZipError>>) -> Self {
        Self {
            rx,
            pending: Bytes::new(),
            pos: 0,
            terminal: None,
        }
    }

    fn take_terminal(&mut self) -> Option<RemoteZipError> {
        self.terminal.take()
    }

    /// Drains any remaining channel messages after a decoder hits its logical
    /// end so a terminal stream error (such as `BodyLengthMismatch`) sent after
    /// the last payload chunk is not silently discarded.
    fn drain_for_terminal(&mut self) -> Option<RemoteZipError> {
        if let Some(err) = self.terminal.take() {
            return Some(err);
        }
        while let Some(msg) = self.rx.blocking_recv() {
            if let Err(err) = msg {
                return Some(err);
            }
        }
        None
    }
}

impl Read for ChannelReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        loop {
            if self.pos < self.pending.len() {
                let available = self.pending.len() - self.pos;
                let take = available.min(out.len());
                out[..take].copy_from_slice(&self.pending[self.pos..self.pos + take]);
                self.pos += take;
                return Ok(take);
            }
            self.pending = Bytes::new();
            self.pos = 0;
            match self.rx.blocking_recv() {
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.pending = chunk;
                }
                Some(Err(err)) => {
                    self.terminal = Some(err);
                    return Err(std::io::Error::other("remote ZIP stream aborted"));
                }
                None => return Ok(0),
            }
        }
    }
}

fn copy_stored<R: Read, W: Write>(
    entry: &RemoteZipEntry,
    reader: &mut R,
    file: &mut W,
) -> Result<u32, RemoteZipError> {
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    let mut crc = flate2::Crc::new();
    loop {
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > entry.uncompressed_size {
            return Err(RemoteZipError::EntrySizeMismatch(
                entry.name.clone(),
                entry.uncompressed_size,
                total,
            ));
        }
        crc.update(&buf[..read]);
        file.write_all(&buf[..read])?;
    }
    if total != entry.uncompressed_size || total != entry.compressed_size {
        return Err(RemoteZipError::EntrySizeMismatch(
            entry.name.clone(),
            entry.uncompressed_size,
            total,
        ));
    }
    Ok(crc.sum())
}

fn copy_deflated<R: Read, W: Write>(
    entry: &RemoteZipEntry,
    reader: &mut R,
    file: &mut W,
) -> Result<u32, RemoteZipError> {
    let mut decoder = flate2::read::DeflateDecoder::new(reader);
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    let mut crc = flate2::Crc::new();
    loop {
        let read = decoder.read(&mut buf)?;
        if read == 0 {
            break;
        }
        total = total.saturating_add(read as u64);
        if total > entry.uncompressed_size {
            return Err(RemoteZipError::EntrySizeMismatch(
                entry.name.clone(),
                entry.uncompressed_size,
                total,
            ));
        }
        crc.update(&buf[..read]);
        file.write_all(&buf[..read])?;
    }
    if total != entry.uncompressed_size {
        return Err(RemoteZipError::EntrySizeMismatch(
            entry.name.clone(),
            entry.uncompressed_size,
            total,
        ));
    }
    // Deflate trailing: bytes past the deflate stream end inside the
    // declared compressed payload are not part of the entry; accepting
    // them would let a spliced payload hide behind a matching CRC.
    if decoder.total_in() != entry.compressed_size {
        return Err(RemoteZipError::EntrySizeMismatch(
            entry.name.clone(),
            entry.compressed_size,
            decoder.total_in(),
        ));
    }
    Ok(crc.sum())
}

/// Outcome of a whole selective-extraction batch (LG-R21-002): the paths
/// newly written in this run, plus how many selected entries were skipped
/// because a file with matching size + CRC-32 was already present at the
/// target (no fetch, no ` (1)` duplicate).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZipExtractionOutcome {
    pub written: Vec<PathBuf>,
    pub skipped_existing: usize,
    /// Files (written or skipped-existing) whose Mark-of-the-Web could not
    /// be applied best-effort; surfaced in the success notice.
    pub motw_failures: usize,
}

/// Per-entry outcome inside the batch loop (LG-R21-002); the bool is the
/// best-effort MOTW warning for that entry.
enum PlannedEntryOutcome {
    Written(PathBuf, bool),
    SkippedExisting(PathBuf, bool),
}

/// LG-R21-002 pre-fetch skip probe (blocking; run via `spawn_blocking`):
/// true only when `target` is a regular, non-reparse file below a
/// reparse-free destination whose size equals the entry's uncompressed size
/// and whose streamed CRC-32 (read capped at `uncompressed_size + 1` bytes)
/// equals the entry's. Any doubt — missing file, wrong size, different
/// content, I/O error, cancel — returns false and the normal fetch+claim
/// path runs, so a same-size/different-content file is never skipped.
/// `None` = no skip; `Some(motw_failed)` = skip, with the MOTW warning
/// flag. A skipped existing file gets the Mark-of-the-Web (re-)applied
/// through its verified handle first — CRC match alone must not leave an
/// unmarked file looking extracted-and-marked.
fn existing_file_matches_entry(
    dest_root: &Path,
    trusted_base: &Path,
    target: &Path,
    entry: &RemoteZipEntry,
    zone: Option<&ZoneMark>,
    cancel: &watch::Receiver<()>,
) -> Option<bool> {
    if entry.is_dir || entry.is_symlink || entry.is_non_file {
        return None;
    }
    if !dest_root_reparse_free(trusted_base, dest_root)
        || !ancestors_reparse_free(dest_root, target)
        || is_reparse_or_symlink(target)
    {
        return None;
    }
    let Ok(meta) = target.symlink_metadata() else {
        return None;
    };
    if !meta.is_file() || meta.len() != entry.uncompressed_size {
        return None;
    }
    let Ok(mut file) = fs::File::open(target) else {
        return None;
    };
    if !verify_handle_inside_root(&file, dest_root) {
        return None;
    }
    let mut crc = flate2::Crc::new();
    let mut buf = [0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        if cancel_requested(cancel) {
            return None;
        }
        match file.read(&mut buf) {
            Ok(0) => break,
            Ok(read) => {
                total = total.saturating_add(read as u64);
                if total > entry.uncompressed_size {
                    return None;
                }
                crc.update(&buf[..read]);
            }
            Err(_) => return None,
        }
    }
    if total != entry.uncompressed_size || crc.sum() != entry.crc32 {
        return None;
    }
    // Skip CRC/MOTW: re-apply the mark through the verified handle. A
    // fail-closed MOTW error means no skip — the normal path then surfaces
    // the error instead of silently keeping an unmarked executable.
    let motw_failed = match zone {
        Some(zone) => match apply_motw_with_retry(target, &target.display().to_string(), || {
            zone.apply_to_file(&file, target)
        }) {
            Ok(applied) => !applied,
            Err(_) => return None,
        },
        None => false,
    };
    Some(motw_failed)
}

static ENTRY_TMP_SEQ: AtomicU64 = AtomicU64::new(1);

fn entry_temp_path(target: &Path) -> PathBuf {
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "entry".to_string());
    let seq = ENTRY_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    target.with_file_name(format!("{file_name}.tmp.{}.{seq}", std::process::id()))
}

/// Atomically claims a free target name by creating a 0-byte placeholder with
/// 'create_new' (LG-008, same pattern as the final-target claim in 'task.rs').
/// 'AlreadyExists' — including a file created while the entry was streaming in —
/// deduplicates to the next free name instead of overwriting anything.
fn claim_write_target(
    parent: &Path,
    target: &Path,
    dest_root: &Path,
) -> Result<(PathBuf, Option<crate::io::atomic_fs::FileIdentity>), RemoteZipError> {
    let mut candidate = target.to_path_buf();
    for _ in 0..1000 {
        match create_new_delete_capable(&candidate) {
            Ok(file) => {
                // LG-R20-002: verify the placeholder handle really landed below
                // `dest_root` before returning it for the publish rename; a
                // parent swapped during streaming must not let the rename land
                // outside. On mismatch delete through the handle itself.
                if !verify_handle_inside_root(&file, dest_root) {
                    let _ = delete_file_via_handle(&file);
                    return Err(RemoteZipError::Write(
                        candidate,
                        "claim placeholder resolves outside the destination folder; refusing to publish through it"
                            .to_string(),
                    ));
                }
                let identity = crate::io::atomic_fs::handle_identity(&file);
                return Ok((candidate, identity));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                candidate = match candidate.file_name() {
                    Some(name) => deduplicate_path(parent, &name.to_string_lossy()),
                    None => break,
                };
            }
            Err(err) => {
                return Err(RemoteZipError::Write(
                    candidate,
                    format!("could not claim the target file: {err}"),
                ));
            }
        }
    }
    Err(RemoteZipError::Write(
        target.to_path_buf(),
        "could not find a free file name for the extracted entry".to_string(),
    ))
}

/// Writes one entry from the bounded stream to a unique sibling `.tmp`, verifies size and CRC-32
/// incrementally, marks it, and only then publishes it with the transient-lock rename retry.
/// The final name is claimed atomically ('create_new') at publish time (LG-008), so a
/// file created during the stream is preserved instead of being overwritten.
/// The blocking thread owns deduplication so the UI/runtime never touches the target filesystem.
fn write_entry_from_stream(
    entry: &RemoteZipEntry,
    dest_root: &Path,
    trusted_base: &Path,
    target: PathBuf,
    zone: Option<&ZoneMark>,
    rx: mpsc::Receiver<Result<Bytes, RemoteZipError>>,
    cancel: &watch::Receiver<()>,
) -> Result<(PathBuf, bool), RemoteZipError> {
    let parent = target
        .parent()
        .ok_or_else(|| RemoteZipError::Write(target.clone(), "missing parent".to_string()))?;
    // LG-R20-003: cancel first at this gate, then the reparse checks — a cancel
    // that landed before this entry starts wins over the destination checks
    // below (the closure re-checks again before the temp file is created).
    if cancel_requested(cancel) {
        return Err(RemoteZipError::Cancelled);
    }
    // LG-R20-001: the destination root itself (stem/subfolder below the trusted
    // download folder) is reparse-checked per entry; `create_dir_all_checked`
    // below stops AT `dest_root` and never checks it.
    if !dest_root_reparse_free(trusted_base, dest_root) {
        return Err(RemoteZipError::Write(
            target.clone(),
            "destination folder contains a symbolic link or junction; refusing to write through it"
                .to_string(),
        ));
    }
    // Checked creation (same helper as local archives): a junction planted
    // inside the destination must not redirect the writes outside the root.
    crate::core::archive::create_dir_all_checked(dest_root, parent)
        .map_err(|err| RemoteZipError::Write(target.clone(), err))?;
    // LG-008: deliberately no 'exists()' deduplication here — that check raced the
    // stream below and the final rename could overwrite a file created in the
    // meantime. The final name is claimed atomically at publish time instead.
    let mut tmp = entry_temp_path(&target);
    let mut claimed: Option<(PathBuf, Option<crate::io::atomic_fs::FileIdentity>)> = None;
    let mut tmp_identity: Option<crate::io::atomic_fs::FileIdentity> = None;
    let mut motw_failed = false;

    let outcome = (|| -> Result<(), RemoteZipError> {
        // LG-R20-003: a cancel that landed before this entry starts must not
        // publish anything — bail before the temp file is even created (the
        // zero-length shortcuts below have no streaming await to notice it).
        if cancel_requested(cancel) {
            return Err(RemoteZipError::Cancelled);
        }
        // LG-027: create the temp file exclusively; a pre-planted symlink at the predictable
        // tmp name fails closed by retrying under a fresh sequence number, never by
        // following/truncating the planted target.
        let mut file = None;
        for _ in 0..100 {
            match create_new_delete_capable(&tmp) {
                Ok(created) => {
                    // A junction swapped in after `create_dir_all_checked` must not
                    // redirect the stream outside the destination root: verify the
                    // created handle's final path before writing a single byte, and
                    // delete through the handle itself on mismatch.
                    if !verify_handle_inside_root(&created, dest_root) {
                        let _ = delete_file_via_handle(&created);
                        return Err(RemoteZipError::Write(
                            tmp.clone(),
                            "entry temp file resolves outside the destination folder; refusing to write through it"
                                .to_string(),
                        ));
                    }
                    file = Some(created);
                    break;
                }
                Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
                    tmp = entry_temp_path(&target);
                }
                Err(err) => return Err(err.into()),
            }
        }
        let Some(mut file) = file else {
            return Err(RemoteZipError::Write(
                tmp.clone(),
                "could not create a unique temp file".to_string(),
            ));
        };
        tmp_identity = crate::io::atomic_fs::handle_identity(&file);
        let mut reader = ChannelReader::new(rx);
        // Buffer the streamed writes (256 KiB) so the copy loops do not issue a
        // syscall per 64 KiB chunk; flushed below before the existing
        // flush/sync_data/MotW/rename order.
        let mut buffered_file = BufWriter::with_capacity(256 * 1024, &mut file);
        let crc = if entry.compressed_size == 0 && entry.uncompressed_size == 0 {
            // Empty deflate streams are valid ZIP entries; do not feed the decoder a zero-length
            // stream it may reject. LG-R20-003: this shortcut never reads the
            // stream, so a cancel landing after the entry started must fail
            // here instead of publishing the empty file.
            if cancel_requested(cancel) {
                Err(RemoteZipError::Cancelled)
            } else {
                Ok(0)
            }
        } else {
            match entry.method {
                METHOD_STORED => copy_stored(entry, &mut reader, &mut buffered_file),
                METHOD_DEFLATE => copy_deflated(entry, &mut reader, &mut buffered_file),
                other => Err(RemoteZipError::UnsupportedCompression(other)),
            }
        };
        let terminal = if crc.is_ok() {
            reader.drain_for_terminal()
        } else {
            reader.take_terminal()
        };
        if let Some(terminal) = terminal {
            return Err(terminal);
        }
        let actual = crc?;
        if actual != entry.crc32 {
            return Err(RemoteZipError::CrcMismatch {
                name: entry.name.clone(),
                expected: entry.crc32,
                actual,
            });
        }
        buffered_file.flush()?;
        drop(buffered_file);
        file.flush()?;
        file.sync_data()?;
        // LG-R20-003 publish gate: cancel first, then the reparse re-checks.
        if cancel_requested(cancel) {
            return Err(RemoteZipError::Cancelled);
        }
        // LG-R20-002: the stream handle is dropped and everything from here is
        // path-based (MotW, claim, rename), so re-run the ancestor re-check and
        // the dest-root check immediately before publishing: a parent swapped
        // for a junction during streaming must not redirect the publish.
        if !dest_root_reparse_free(trusted_base, dest_root)
            || !ancestors_reparse_free(dest_root, &tmp)
        {
            return Err(RemoteZipError::Write(
                target.clone(),
                "extraction path contains a symbolic link or junction; refusing to publish through it"
                    .to_string(),
            ));
        }
        // Mark before the rename, so a crash cannot publish an unmarked file. A failure is
        // logged (LG-022), not fatal for non-executables; executables fail closed.
        if let Some(zone) = zone {
            motw_failed = !apply_motw_with_retry(&target, &tmp.display().to_string(), || {
                zone.apply_to_file(&file, &tmp)
            })
            .map_err(|msg| RemoteZipError::Write(target.clone(), msg))?;
        }
        // LG-R20-003: last cancel gate before anything becomes visible — a
        // cancel that landed while streaming/flushing/MotW must not publish.
        if cancel_requested(cancel) {
            return Err(RemoteZipError::Cancelled);
        }
        drop(file);
        // LG-008: claim the final name atomically ('create_new' placeholder) at publish
        // time. A file created at the target while streaming exists by now, so the
        // claim deduplicates around it; the rename only ever replaces our own
        // placeholder, never a foreign file.
        let (claimed_path, claimed_identity) = claim_write_target(parent, &target, dest_root)?;
        claimed = Some((claimed_path.clone(), claimed_identity));
        // Publish handle-identity: both names must still be the file
        // objects we created (tmp + placeholder). A swap of either name
        // after the claim must not let the rename publish a foreign tmp
        // or overwrite a foreign file at the claimed name.
        let identity_ok = |path: &Path, identity: Option<crate::io::atomic_fs::FileIdentity>| {
            identity.is_none_or(|identity| {
                crate::io::atomic_fs::path_identity_no_reparse(path) == Some(identity)
            })
        };
        if !identity_ok(&tmp, tmp_identity) || !identity_ok(&claimed_path, claimed_identity) {
            return Err(RemoteZipError::Write(
                claimed_path.clone(),
                "entry temp or claim file changed identity before publish; refusing to publish"
                    .to_string(),
            ));
        }
        rename_with_retry(&tmp, &claimed_path)
            .map_err(|err| RemoteZipError::Write(claimed_path.clone(), err.to_string()))?;
        Ok(())
    })();

    if outcome.is_err() {
        // Cleanup by identity: only the tmp/placeholder file objects this
        // call created are deleted; a swapped-in foreign file at either
        // name survives.
        match tmp_identity {
            Some(identity) => {
                crate::io::atomic_fs::delete_path_if_identity(&tmp, identity);
            }
            None => {
                let _ = fs::remove_file(&tmp);
            }
        }
        if let Some((path, identity)) = &claimed {
            match identity {
                Some(identity) => {
                    crate::io::atomic_fs::delete_path_if_identity(path, *identity);
                }
                None => {
                    let _ = fs::remove_file(path);
                }
            }
        }
        return outcome.map(|()| (target, motw_failed));
    }
    Ok((claimed.map(|(path, _)| path).unwrap_or(target), motw_failed))
}

async fn stream_entry_payload(
    response: Response,
    expected_len: u64,
    body_timeout: Duration,
    cancel: &watch::Receiver<()>,
    tx: mpsc::Sender<Result<Bytes, RemoteZipError>>,
) {
    if let Some(declared) = response
        .headers()
        .get(CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        && declared > expected_len
    {
        let _ = tx
            .send(Err(RemoteZipError::BodyLengthMismatch {
                expected: expected_len,
                actual: declared,
            }))
            .await;
        return;
    }

    let mut response = response;
    let chunk_tx = tx.clone();
    let read = with_cancel(cancel, async {
        // Idle timeout per chunk, like `read_response_body` (LG-003).
        let mut sent = 0u64;
        loop {
            let chunk = match tokio::time::timeout(body_timeout, response.chunk()).await {
                Ok(Ok(chunk)) => chunk,
                Ok(Err(err)) => return Err(RemoteZipError::Http(err)),
                Err(_) => return Err(RemoteZipError::Timeout("HTTP response body")),
            };
            let Some(chunk) = chunk else { break };
            if chunk.is_empty() {
                continue;
            }
            sent = sent.saturating_add(chunk.len() as u64);
            if sent > expected_len {
                return Err(RemoteZipError::BodyLengthMismatch {
                    expected: expected_len,
                    actual: sent,
                });
            }
            // `chunk` is already a `Bytes`; forward it zero-copy (no `to_vec`).
            if chunk_tx.send(Ok(chunk)).await.is_err() {
                return Err(RemoteZipError::Cancelled);
            }
        }
        if sent != expected_len {
            return Err(RemoteZipError::BodyLengthMismatch {
                expected: expected_len,
                actual: sent,
            });
        }
        Ok(())
    })
    .await;

    if let Err(err) = read {
        let _ = tx.send(Err(err)).await;
    }
}

/// Extracts one selected entry into `destination`, sanitizing its relative path for Windows.
#[allow(clippy::too_many_arguments)]
pub async fn extract_entry(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    destination: ExtractDestination<'_>,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<PathBuf, RemoteZipError> {
    match extract_entry_planned(
        client,
        url,
        extra_headers,
        entry,
        None,
        destination,
        validator,
        expected_total,
        cancel,
    )
    .await?
    {
        PlannedEntryOutcome::Written(path, _) | PlannedEntryOutcome::SkippedExisting(path, _) => {
            Ok(path)
        }
    }
}

/// Like [`extract_entry`], but the relative target name is `display_path` when
/// given (LG-R19-001: the previewed, deduped path) instead of the raw archive
/// name. The name still goes through `safe_archive_target` validation with the
/// real destination root, and the publish-time claim loop still dedups around
/// pre-existing destination files — the documented residual shift.
#[allow(clippy::too_many_arguments)]
async fn extract_entry_planned(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    display_path: Option<&str>,
    destination: ExtractDestination<'_>,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<PlannedEntryOutcome, RemoteZipError> {
    let ExtractDestination {
        root: dest_root,
        trusted_base,
        zone,
    } = destination;
    // LG-R20-001: refuse before any network fetch/write when the destination
    // root below the trusted base is a reparse point.
    if !dest_root_reparse_free(trusted_base, dest_root) {
        return Err(RemoteZipError::Write(
            dest_root.to_path_buf(),
            "destination folder contains a symbolic link or junction; refusing to write through it"
                .to_string(),
        ));
    }
    if entry.is_symlink {
        return Err(RemoteZipError::SymlinkEntry(entry.name.clone()));
    }
    if entry.is_non_file || entry.is_dir {
        return Err(RemoteZipError::UnsafeEntryPath(entry.name.clone()));
    }
    if !crate::core::archive::entry_expansion_plausible(
        entry.uncompressed_size,
        Some(entry.compressed_size),
    ) {
        return Err(RemoteZipError::EntryTooLarge(
            entry.name.clone(),
            entry.uncompressed_size,
        ));
    }
    let target_name = display_path.unwrap_or(entry.name.as_str());
    let target = safe_archive_target(dest_root, Path::new(target_name))
        .ok_or_else(|| RemoteZipError::UnsafeEntryPath(entry.name.clone()))?;
    if entry.flags & FLAG_ENCRYPTED != 0 {
        return Err(RemoteZipError::EncryptedEntry(entry.name.clone()));
    }
    if entry.compressed_size > MAX_SELECTIVE_ENTRY_BYTES
        || entry.uncompressed_size > MAX_SELECTIVE_ENTRY_BYTES
    {
        let too_large = entry.compressed_size.max(entry.uncompressed_size);
        return Err(RemoteZipError::EntryTooLarge(entry.name.clone(), too_large));
    }
    if !matches!(entry.method, METHOD_STORED | METHOD_DEFLATE) {
        return Err(RemoteZipError::UnsupportedCompression(entry.method));
    }
    // LG-R20-003: never spawn the writer (let alone publish) for an entry that
    // starts after the cancel — the `compressed_size == 0` shortcut below
    // would otherwise publish a zero-length file without any network await.
    if cancel_requested(cancel) {
        return Err(RemoteZipError::Cancelled);
    }

    // LG-R21-002: retry-after-partial skip, BEFORE any network fetch — a
    // re-extract of the same selection finds the already-published file at
    // `target` and, when size+CRC match, skips the fetch entirely instead of
    // downloading a silent ` (1)` duplicate via the publish-time claim.
    // The CRC probe streams the local file on a blocking thread; any doubt
    // (incl. different content at the same size) falls through to the fetch.
    let skip_probe = {
        let owned_root = dest_root.to_path_buf();
        let owned_base = trusted_base.to_path_buf();
        let owned_target = target.clone();
        let owned_probe_entry = entry.clone();
        let owned_zone = zone.cloned();
        let probe_cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            existing_file_matches_entry(
                &owned_root,
                &owned_base,
                &owned_target,
                &owned_probe_entry,
                owned_zone.as_ref(),
                &probe_cancel,
            )
        })
    };
    let already_present = skip_probe
        .await
        .map_err(|err| RemoteZipError::Io(std::io::Error::other(err.to_string())))?;
    if let Some(motw_failed) = already_present {
        if cancel_requested(cancel) {
            return Err(RemoteZipError::Cancelled);
        }
        return Ok(PlannedEntryOutcome::SkippedExisting(target, motw_failed));
    }

    // Leer-Entry-Probe: a zero-compressed entry still proves its local
    // header under the inspected identity before anything is published,
    // and its declared size/CRC must actually be empty.
    if entry.compressed_size == 0 {
        if entry.uncompressed_size != 0 || entry.crc32 != 0 {
            return Err(RemoteZipError::EntrySizeMismatch(
                entry.name.clone(),
                0,
                entry.uncompressed_size,
            ));
        }
        probe_entry_local_header(
            client,
            url,
            extra_headers,
            entry,
            validator,
            expected_total,
            cancel,
        )
        .await?;
    }

    // Depth 16 (was 4): keeps the producer/network ahead of the blocking writer
    // without unbounded buffering — `send().await` still blocks when full, so
    // backpressure (and the peak-memory bound) is unchanged.
    let (tx, rx) = mpsc::channel(16);
    let owned_entry = entry.clone();
    let owned_zone = zone.cloned();
    let owned_dest_root = dest_root.to_path_buf();
    let writer_cancel = cancel.clone();
    let owned_trusted_base = trusted_base.to_path_buf();
    let blocking = tokio::task::spawn_blocking(move || {
        write_entry_from_stream(
            &owned_entry,
            &owned_dest_root,
            &owned_trusted_base,
            target,
            owned_zone.as_ref(),
            rx,
            &writer_cancel,
        )
    });

    if entry.compressed_size == 0 {
        // LG-R20-003: re-check at the shortcut itself — a cancel that landed
        // while the writer was spawning must surface as a terminal stream
        // error (the writer aborts and removes its temp file) instead of the
        // EOF `drop(tx)` that would let it publish the empty entry.
        if cancel_requested(cancel) {
            let _ = tx.send(Err(RemoteZipError::Cancelled)).await;
        }
        drop(tx);
    } else {
        match open_entry_payload(
            client,
            url,
            extra_headers,
            entry,
            validator,
            expected_total,
            cancel,
        )
        .await
        {
            Ok((response, expected)) => {
                stream_entry_payload(response, expected, ZIP_BODY_TIMEOUT, cancel, tx).await;
            }
            Err(err) => {
                let _ = tx.send(Err(err)).await;
            }
        }
    }

    let (path, motw_failed) = blocking
        .await
        .map_err(|err| RemoteZipError::Io(std::io::Error::other(err.to_string())))??;
    Ok(PlannedEntryOutcome::Written(path, motw_failed))
}

/// Enforces the total uncompressed-size budget across all selected entries.
fn check_extraction_budget(entries: &[RemoteZipEntry], limit: u64) -> Result<(), RemoteZipError> {
    let mut total = 0u64;
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        total = total
            .checked_add(entry.uncompressed_size)
            .filter(|sum| *sum <= limit)
            .ok_or(RemoteZipError::ExtractionBudgetExceeded(limit))?;
    }
    Ok(())
}

/// Extracts every selected (non-directory) entry and returns the written paths.
/// Targets are re-derived from the raw archive names; prefer
/// [`extract_entries_with_display_paths`] for preview-driven extraction
/// (LG-R19-001), where the previewed dedup fate is the faithful target.
#[allow(clippy::too_many_arguments)]
pub async fn extract_entries(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entries: &[RemoteZipEntry],
    destination: ExtractDestination<'_>,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<ZipExtractionOutcome, RemoteZipError> {
    let planned: Vec<(&RemoteZipEntry, Option<&str>)> =
        entries.iter().map(|entry| (entry, None)).collect();
    extract_planned_entries(
        client,
        url,
        extra_headers,
        &planned,
        destination,
        validator,
        expected_total,
        cancel,
    )
    .await
}

/// Extracts preview-selected entries at their previewed display paths
/// (LG-R19-001): each pair's second element is the [`PreviewEntryInfo::display_path`]
/// computed over ALL accepted entries, so deselecting an earlier duplicate
/// still lands the survivor at its previewed (possibly suffixed) name. Paths
/// are re-validated via `safe_archive_target`, and the publish-time claim loop
/// may still shift a name when the destination pre-exists (documented residual).
#[allow(clippy::too_many_arguments)]
pub async fn extract_entries_with_display_paths(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entries: &[(RemoteZipEntry, Arc<str>)],
    destination: ExtractDestination<'_>,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<ZipExtractionOutcome, RemoteZipError> {
    let planned: Vec<(&RemoteZipEntry, Option<&str>)> = entries
        .iter()
        .map(|(entry, display_path)| (entry, Some(&**display_path)))
        .collect();
    extract_planned_entries(
        client,
        url,
        extra_headers,
        &planned,
        destination,
        validator,
        expected_total,
        cancel,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn extract_planned_entries(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    planned: &[(&RemoteZipEntry, Option<&str>)],
    destination: ExtractDestination<'_>,
    validator: Option<&str>,
    expected_total: Option<u64>,
    cancel: &watch::Receiver<()>,
) -> Result<ZipExtractionOutcome, RemoteZipError> {
    let entries: Vec<RemoteZipEntry> = planned.iter().map(|(entry, _)| (*entry).clone()).collect();
    check_extraction_budget(&entries, MAX_SELECTIVE_TOTAL_BYTES)?;
    // LG-R20-001: batch-start check so a reparse destination root refuses the
    // whole extraction (nothing written) before the first entry is fetched.
    // Components below the trusted base include the stem folder and any
    // rule subfolder the caller joined under it.
    if !dest_root_reparse_free(destination.trusted_base, destination.root) {
        return Err(RemoteZipError::Write(
            destination.root.to_path_buf(),
            "destination folder contains a symbolic link or junction; refusing to write through it"
                .to_string(),
        ));
    }
    let mut written = Vec::new();
    let mut skipped_existing = 0usize;
    let mut motw_failures = 0usize;
    for (entry, display_path) in planned.iter().filter(|(entry, _)| !entry.is_dir) {
        // LG-R20-003: re-check the cancel watch before every entry. Entries
        // reached only via the zero-length shortcuts (and the writer's
        // both-zero shortcut) have no await that would notice a cancel, so
        // without this a post-cancel remainder would still publish files.
        if cancel_requested(cancel) {
            return Err(cancelled_outcome(
                written.len(),
                destination.root,
                skipped_existing,
            ));
        }
        let extracted = extract_entry_planned(
            client,
            url,
            extra_headers,
            entry,
            *display_path,
            destination,
            validator,
            expected_total,
            cancel,
        )
        .await;
        match extracted {
            Ok(PlannedEntryOutcome::Written(path, motw_failed)) => {
                motw_failures = motw_failures.saturating_add(usize::from(motw_failed));
                written.push(path);
            }
            // LG-R21-002: already published by an earlier (partial) run — counted,
            // not re-fetched, and not listed as newly written.
            Ok(PlannedEntryOutcome::SkippedExisting(_, motw_failed)) => {
                motw_failures = motw_failures.saturating_add(usize::from(motw_failed));
                skipped_existing = skipped_existing.saturating_add(1);
            }
            Err(cause) if written.is_empty() && skipped_existing == 0 => return Err(cause),
            // Earlier files passed their checks and stay; the caller has to hear about them.
            Err(cause) => {
                return Err(RemoteZipError::PartialExtraction {
                    kept: written.len(),
                    skipped_existing,
                    folder: destination.root.to_path_buf(),
                    cause: Box::new(cause),
                });
            }
        }
    }
    Ok(ZipExtractionOutcome {
        written,
        skipped_existing,
        motw_failures,
    })
}

#[cfg(test)]
mod tests;

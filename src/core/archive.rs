//! Bounded, traversal-safe archive extraction for `.zip` / `.tar.gz` / `.tar`.

use std::fs::{self, File, OpenOptions};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use flate2::read::MultiGzDecoder;
use tar::Archive;

use crate::core::filename::sanitize_windows_filename;
use crate::io::atomic_fs::write_zone_identifier_for_file;

/// Mark-of-the-Web origin copied onto every extracted file. Without it, an `.exe`, script or
/// Office file inside a downloaded archive would lose the SmartScreen / Protected View warning
/// that the archive itself carries (the same propagation Windows Explorer performs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneMark {
    pub referrer: Option<String>,
    pub host_url: Option<String>,
}

impl ZoneMark {
    /// RB-11: marks the file via an already open handle, so a path swap after the
    /// exclusive create cannot redirect the stream to another file object.
    pub(in crate::core) fn apply_to_file(&self, file: &File, path: &Path) -> Result<(), String> {
        write_zone_identifier_for_file(
            file,
            path,
            self.referrer.as_deref(),
            self.host_url.as_deref(),
        )
    }
}

/// Outcome of one auto-extraction. `skipped_entries` counts entries that were
/// deliberately not written (links, unsafe/invalid names, non-file types):
/// the extraction published a folder, but it is not a complete copy of the
/// archive, so callers must surface the count and must not recycle the
/// original archive as if everything had landed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::core) struct ExtractOutcome {
    pub(in crate::core) extracted: bool,
    pub(in crate::core) skipped_entries: usize,
    /// Published extraction folder + its identity, so the row can record
    /// exactly what it created (remove-with-delete cleans it up, identity
    /// checked, instead of leaving extract rests behind).
    pub(in crate::core) dest_root: Option<PathBuf>,
    pub(in crate::core) dest_identity: Option<crate::io::atomic_fs::FileIdentity>,
    /// Files whose Mark-of-the-Web could not be applied (non-fatal
    /// extensions / ADS-impossible volumes). Surfaced to the user instead
    /// of only the diag log, so an unmarked extraction never looks marked.
    pub(in crate::core) motw_failures: usize,
}

/// `true` when a missing Mark-of-the-Web must fail closed for `path`:
/// executable/script extensions (see `is_executable_extension`) plus
/// active-content and container formats whose opener would otherwise lose
/// the SmartScreen / Protected View / MOTW-propagation warning the archive
/// or download itself carries — HTML/SVG (script in the browser), Office
/// and OpenDocument files (macros, external links, Protected View),
/// archives and app-installer packages (nested payloads inherit the mark
/// only when the container carries it). Dot-only names (`.html`) count,
/// mirroring `is_executable_extension`.
fn motw_fail_closed_extension(path: &Path) -> bool {
    if crate::io::atomic_fs::is_executable_extension(path) {
        return true;
    }
    let ext = match path
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
    {
        Some(ext) => ext,
        None => {
            let Some(name) = path.file_name().map(|n| n.to_string_lossy()) else {
                return false;
            };
            let Some(suffix) = name.strip_prefix('.') else {
                return false;
            };
            if suffix.contains('.') {
                return false;
            }
            suffix.to_ascii_lowercase()
        }
    };
    matches!(
        ext.as_str(),
        // Browser active content.
        "html" | "htm" | "shtml" | "xhtml" | "mhtml" | "mht" | "svg" | "xsl" | "xslt"
        // Office / OpenDocument / rich-text active content.
        | "doc" | "docx" | "dot" | "xls" | "xlsx" | "xlt" | "ppt" | "pptx" | "pot" | "pps"
        | "ppsx" | "rtf" | "odt" | "ods" | "odp" | "one" | "pub"
        // Containers / installers whose payloads rely on MOTW propagation.
        | "zip" | "cab" | "rar" | "7z" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst"
        | "appinstaller"
    )
}

/// Whether a persistent Mark-of-the-Web failure for `ext_path` is fatal:
/// fail-closed extensions on a volume that can carry named streams.
/// `ads_impossible` (FAT32/exFAT) downgrades every extension to
/// best-effort-with-log; see `apply_motw_with_retry`.
fn motw_failure_is_fatal(ext_path: &Path, ads_impossible: bool) -> bool {
    motw_fail_closed_extension(ext_path) && !ads_impossible
}

/// Applies Mark-of-the-Web once, retrying once after 100 ms for transient
/// AV/indexer locks. Executable and active-content extensions (checked
/// against `ext_path`, see [`motw_fail_closed_extension`]) fail closed;
/// other files log via `diag` and succeed so non-NTFS targets keep
/// working. Call only from a blocking thread.
/// Returns `Ok(true)` when the mark was applied, `Ok(false)` when it was
/// skipped best-effort (caller counts/surfaces the warning), `Err` when a
/// fail-closed extension could not be marked.
pub(in crate::core) fn apply_motw_with_retry<F>(
    ext_path: &Path,
    log_label: &str,
    mut apply: F,
) -> Result<bool, String>
where
    F: FnMut() -> Result<(), String>,
{
    let first_err = match apply() {
        Ok(()) => return Ok(true),
        Err(err) => err,
    };
    // LG-R22: on a volume that cannot carry named streams at all
    // (FAT32/exFAT download folder) no retry can ever succeed, so
    // failing closed would block every executable/Office/container
    // download and extraction on that volume permanently. There the
    // mark is best-effort by necessity (AGENTS.md) and the miss is
    // logged, never silent. Check this before the retry sleep: on such
    // a volume every extracted file would otherwise burn the 100 ms
    // retry delay (50,000 files = up to 5,000 s of pure sleep).
    // Unknown/supporting volumes keep the fail-closed rule (transient
    // AV locks, tampering).
    if crate::io::atomic_fs::volume_supports_named_streams(ext_path) == Some(false) {
        crate::io::diag::note(&format!(
            "Mark-of-the-Web skipped for {log_label} (volume has no named streams): {first_err}"
        ));
        return Ok(false);
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    if let Err(err) = apply() {
        if motw_failure_is_fatal(ext_path, false) {
            return Err(format!("Mark-of-the-Web could not be applied: {err}"));
        }
        crate::io::diag::note(&format!(
            "Mark-of-the-Web skipped for {log_label} after retry: {err}"
        ));
        return Ok(false);
    }
    Ok(true)
}

/// Returns `true` when `path` is a symbolic link or (on Windows) any NTFS
/// reparse point such as a directory junction.
pub(in crate::core) fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = path.symlink_metadata() else {
        return false;
    };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// `true` when no existing component of `path` strictly below `root` is a symbolic link
/// or reparse point. Re-checked immediately before an exclusive create so a junction
/// swapped in during extraction narrows to the smallest possible window; the handle
/// final-path check in [`verify_handle_inside_root`] closes the rest of the race.
/// Fails closed when the walk leaves the `root` prefix without reaching `root` itself:
/// callers build targets by pushing components onto `dest_root`
/// (`safe_archive_target`), so the normal path reaches `root` exactly, and any other
/// termination means the path is not represented below `root` at all.
pub(in crate::core) fn ancestors_reparse_free(root: &Path, path: &Path) -> bool {
    // The root itself is checked too: a staging/destination root swapped
    // for a junction after creation must not pass just because the walk
    // stops AT the root (the handle final-path check canonicalizes the
    // root, so it would happily verify files inside the junction target).
    if is_reparse_or_symlink(root) {
        return false;
    }
    let Some(mut current) = path.parent().map(Path::to_path_buf) else {
        return false;
    };
    loop {
        if current == *root {
            return true;
        }
        if is_reparse_or_symlink(&current) {
            return false;
        }
        match current.parent() {
            Some(parent) if parent.starts_with(root) => current = parent.to_path_buf(),
            _ => return false,
        }
    }
}

/// Successive paths of every component of `dest_root` strictly below `trusted_base`
/// (inclusive of `dest_root` itself), or `None` when `dest_root` is not at-or-below
/// `trusted_base` (including a `..`/root component in the relative part). Pure
/// component arithmetic: no filesystem access, so preview/composition callers and
/// tests can reason about the checked set without touching disk.
pub(in crate::core) fn dest_root_components_below(
    trusted_base: &Path,
    dest_root: &Path,
) -> Option<Vec<PathBuf>> {
    let rel = dest_root.strip_prefix(trusted_base).ok()?;
    let mut current = trusted_base.to_path_buf();
    let mut out = Vec::new();
    for comp in rel.components() {
        let Component::Normal(part) = comp else {
            return None;
        };
        current.push(part);
        out.push(current.clone());
    }
    Some(out)
}

/// `true` when no component of `dest_root` strictly below the trusted base is a
/// symbolic link or reparse point (LG-R20-001). `trusted_base` itself is trusted
/// and never checked (it may legitimately be a junction); everything the remote
/// extraction builds below it — the per-archive stem folder and any subfolder —
/// is. Fails closed when `dest_root` is not below `trusted_base`. Non-existent
/// components are not reparse points (creation below them is checked separately
/// by [`create_dir_all_checked`]/[`ancestors_reparse_free`]).
pub(in crate::core) fn dest_root_reparse_free(trusted_base: &Path, dest_root: &Path) -> bool {
    match dest_root_components_below(trusted_base, dest_root) {
        Some(components) => !components.iter().any(|path| is_reparse_or_symlink(path)),
        None => false,
    }
}

/// UTF-16 code-unit count of `path`, the unit of [`MAX_ARCHIVE_TARGET_UNITS`].
pub(crate) fn path_utf16_len(path: &Path) -> usize {
    path.to_string_lossy().encode_utf16().count()
}

/// Creates `path` exclusively, with `DELETE` access as well as write access on Windows,
/// so a file that turns out to have landed outside the destination root can be deleted
/// through its own handle instead of by path.
pub(in crate::core) fn create_new_delete_capable(path: &Path) -> std::io::Result<File> {
    let mut opts = OpenOptions::new();
    opts.create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::{DELETE, FILE_GENERIC_WRITE};
        opts.access_mode(FILE_GENERIC_WRITE.0 | DELETE.0);
    }
    // std rejects create_new without write/append access even when access_mode
    // already carries FILE_GENERIC_WRITE, so set the write flag unconditionally.
    opts.write(true);
    opts.open(path)
}

/// Deletes the file behind an open handle through the handle itself
/// (`FileDispositionInfo`, the `ipc.rs` discard idiom), so removing a file that landed
/// outside the destination root never follows a swapped path. Best effort: a failure
/// leaves the still-empty file to the staging cleanup.
pub(in crate::core) fn delete_file_via_handle(file: &File) -> bool {
    crate::io::atomic_fs::delete_file_via_handle(file)
}

/// Verifies that the file behind `file` really lives below `root`: compares the handle's
/// final (junction-resolved) path against the root's canonical path, so a junction
/// swapped in between the ancestor check and the exclusive create cannot redirect the
/// writes that follow. Fails closed when the final path cannot be read. On non-Windows
/// there is no handle final-path source, so the check trusts the immediate ancestor
/// re-check in [`ancestors_reparse_free`] instead (full closure there would need
/// handle-relative opens).
pub(in crate::core) fn verify_handle_inside_root(file: &File, root: &Path) -> bool {
    if is_reparse_or_symlink(root) {
        return false;
    }
    #[cfg(windows)]
    let inside = crate::io::atomic_fs::final_path_inside_root(file, root);
    #[cfg(not(windows))]
    let inside = {
        let _ = (file, root);
        true
    };
    inside
}

#[cfg(windows)]
fn verify_handle_inside_root_windows(file: &File, root: &Path) -> bool {
    let Some(final_file) = crate::io::win32_file::final_path_of(file) else {
        return false;
    };
    let Ok(final_root) = fs::canonicalize(root) else {
        return false;
    };
    // NTFS case-fold (not plain lowercase: ς/σ and ſ/S alias on disk) and a
    // strip_prefix boundary check, so a fold that changes byte length
    // (ſ -> s) can never slice mid-character.
    let root_text = crate::core::filename::ntfs_casefold_key(
        final_root.to_string_lossy().trim_end_matches('\\'),
    );
    let file_text = crate::core::filename::ntfs_casefold_key(&final_file);
    file_text
        .strip_prefix(&root_text)
        .is_some_and(|rest| rest.starts_with('\\'))
}

/// Creates `path` for an extracted entry and marks it before any byte is written, so a file
/// left behind by a failed extraction is still marked. The file is created exclusively
/// (`create_new`, LG-027): a pre-existing target — planted file or symlink — fails closed
/// instead of being truncated or followed. The ancestors are re-checked immediately before
/// the create and the created handle's final path is verified below `root` before anything
/// touches the file, so a junction swapped in during extraction cannot redirect the write.
/// A Mark-of-the-Web failure is logged, not fatal: non-NTFS targets cannot carry ADS at all.
/// Returns the created file plus whether its Mark-of-the-Web was skipped
/// best-effort (counted into the outcome warning, never silent).
fn create_extracted_file(
    path: &Path,
    root: &Path,
    zone: Option<&ZoneMark>,
) -> Result<(File, bool), String> {
    if !ancestors_reparse_free(root, path) {
        return Err(
            "extraction path contains a symbolic link; refusing to write through it".to_string(),
        );
    }
    let file = create_new_delete_capable(path).map_err(|err| {
        if err.kind() == std::io::ErrorKind::AlreadyExists {
            format!(
                "extraction target already exists (refusing to overwrite): {}",
                path.display()
            )
        } else {
            err.to_string()
        }
    })?;
    if !verify_handle_inside_root(&file, root) {
        let _ = delete_file_via_handle(&file);
        return Err(
            "extraction target resolves outside the destination folder; refusing to write through it"
                .to_string(),
        );
    }
    let mut motw_failed = false;
    if let Some(zone) = zone {
        motw_failed = !apply_motw_with_retry(path, &path.display().to_string(), || {
            zone.apply_to_file(&file, path)
        })?;
    }
    Ok((file, motw_failed))
}

/// Per-entry uncompressed cap and decompression-ratio cap, on top of the
/// total budget: one entry may not claim/write more than 4 GiB, and an
/// entry expanding beyond 200:1 (past a 10 MiB floor + 1 MiB slack for
/// small highly-compressible files) is a decompression bomb, not a file.
pub(in crate::core) const MAX_ENTRY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_EXPANSION_RATIO: u64 = 200;

pub(in crate::core) fn entry_expansion_plausible(
    uncompressed: u64,
    compressed: Option<u64>,
) -> bool {
    if uncompressed > MAX_ENTRY_BYTES {
        return false;
    }
    match compressed {
        Some(compressed) if uncompressed > 10 * 1024 * 1024 => {
            uncompressed
                <= compressed
                    .saturating_mul(MAX_EXPANSION_RATIO)
                    .saturating_add(1024 * 1024)
        }
        _ => true,
    }
}

/// Counts one extraction produced: skipped entries, MOTW warnings, and
/// files actually written (zero files = empty/non-file archive, which must
/// not publish an empty folder or get the original recycled).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct ExtractCounts {
    skipped: usize,
    motw_failures: usize,
    files: usize,
}

/// First of `<name>`, `<name> (1)`, `<name> (2)` ... below `parent` whose name is not taken
/// yet (a broken symlink counts as taken), so extraction never writes into (and overwrites
/// files of) an existing folder. Fails closed if every candidate is already taken (LG-009).
pub(in crate::core) fn unique_dir(parent: &Path, name: &str) -> Result<PathBuf, String> {
    unique_dir_with_limit(parent, name, 10_000)
}

/// `true` when `path`'s name is taken: anything `symlink_metadata` can see
/// (a broken symlink included — `exists()` reports it as absent and would
/// hand the name out as free), plus any metadata error other than
/// not-found, which fails closed instead of guessing the name is free.
fn path_name_taken(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    }
}

fn unique_dir_with_limit(parent: &Path, name: &str, max_suffix: u32) -> Result<PathBuf, String> {
    let first = parent.join(name);
    if !path_name_taken(&first) {
        return Ok(first);
    }
    for idx in 1..max_suffix {
        let next = parent.join(format!("{name} ({idx})"));
        if !path_name_taken(&next) {
            return Ok(next);
        }
    }
    Err(format!(
        "no free extraction folder name available for '{name}'"
    ))
}

pub(in crate::core) fn is_supported_archive(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.ends_with(".zip")
        || name.ends_with(".tar.gz")
        || name.ends_with(".tgz")
        || name.ends_with(".tar")
}

/// Upper bound for a local ZIP64/normal central directory, applied before
/// `zip::ZipArchive::new` parses it: a crafted archive with a small declared
/// entry count but a huge declared CD size is rejected by size alone (LG-003).
pub(in crate::core) const MAX_LOCAL_ZIP_CD_BYTES: u64 = 32 * 1024 * 1024;

/// Limits for automatic archive extraction. Downloaded archives are untrusted input, so the
/// extractor refuses decompression bombs instead of filling the disk: at most `max_entries`
/// entries and `max_total_bytes` of written file data per archive.
#[derive(Clone, Copy, Debug)]
pub(in crate::core) struct ExtractLimits {
    pub(in crate::core) max_entries: usize,
    pub(in crate::core) max_total_bytes: u64,
}

pub(in crate::core) const DEFAULT_EXTRACT_LIMITS: ExtractLimits = ExtractLimits {
    max_entries: 50_000,
    max_total_bytes: 16 * 1024 * 1024 * 1024,
};

pub(in crate::core) fn archive_dest_root(archive_path: &Path) -> Result<PathBuf, String> {
    let file_name = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Match the supported suffixes case-insensitively (like `is_supported_archive`) but slice the
    // original name so the user's casing is preserved. `.tar.gz` must win over `.tar`/`.gz`.
    let lower = file_name.to_ascii_lowercase();
    let stem = [".tar.gz", ".tgz", ".tar", ".zip"]
        .iter()
        .find_map(|suffix| {
            lower
                .strip_suffix(suffix)
                .map(|base| file_name[..base.len()].to_string())
        })
        .unwrap_or_else(|| {
            archive_path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "extracted".to_string())
        });
    // Stem sanitize/CON: `CON.zip`, `.zip` (empty stem), trailing dots or
    // ADS colons must never become the destination folder name verbatim.
    let stem = if stem.trim().is_empty() {
        "extracted".to_string()
    } else {
        sanitize_windows_filename(stem.trim())
    };
    unique_dir(
        archive_path.parent().unwrap_or_else(|| Path::new(".")),
        &stem,
    )
}

/// Returns `path`, or the first `name (n).ext` sibling whose name is not taken yet (a broken
/// symlink counts as taken). Extraction uses
/// this before creating a file so two archive entries that sanitize to the same Windows name
/// (for example `CON` and `_CON`, or `a:b` and `a_b`) land under distinct targets instead of the
/// second silently overwriting the first.
fn unique_extracted_target(path: &Path) -> Option<PathBuf> {
    if !path_name_taken(path) {
        return Some(path.to_path_buf());
    }
    let file_name = path.file_name()?.to_string_lossy().into_owned();
    let (stem, ext) = match file_name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => (stem.to_string(), Some(ext.to_string())),
        _ => (file_name, None),
    };
    let parent = path.parent()?;
    for idx in 1..10_000u32 {
        let candidate_name = match &ext {
            Some(ext) => format!("{stem} ({idx}).{ext}"),
            None => format!("{stem} ({idx})"),
        };
        let candidate = parent.join(candidate_name);
        if !path_name_taken(&candidate) {
            return Some(candidate);
        }
    }
    None
}

pub(in crate::core) fn safe_relative_archive_path(rel: &Path) -> Option<PathBuf> {
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(part) => clean.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!clean.as_os_str().is_empty()).then_some(clean)
}

/// Maps a validated relative archive path below `dest_root`, sanitizing every component for
/// Windows. Traversal is already blocked, but entry names can still be device names (`CON`,
/// `NUL`) or alternate-data-stream syntax (`name:stream`); passing those to `File::create`
/// would open a device or an NTFS stream instead of a file below the destination.
/// Caps for one extracted target path. Per-component names are already capped by
/// `sanitize_windows_filename`, but an untrusted archive could still nest thousands of
/// components into a tree that Explorer and other tools cannot manage or delete, even
/// with `longPathAware`. The total is counted in UTF-16 code units (the NTFS/Win32 unit)
/// over the full destination path, separators included.
const MAX_ARCHIVE_TARGET_UNITS: usize = 1024;
const MAX_ARCHIVE_TARGET_DEPTH: usize = 64;

pub(in crate::core) fn safe_archive_target(dest_root: &Path, rel: &Path) -> Option<PathBuf> {
    safe_archive_target_with_prefix_len(dest_root, rel, path_utf16_len(dest_root))
}

/// Same traversal/depth validation as [`safe_archive_target`], but the length cap
/// starts counting at `prefix_len` UTF-16 units instead of `dest_root`'s own
/// length (LG-R20-003). The remote-ZIP preview validates against an empty root
/// (so display paths stay relative) while still refusing entries that would
/// exceed the cap once the real destination root's length is counted.
pub(in crate::core) fn safe_archive_target_with_prefix_len(
    dest_root: &Path,
    rel: &Path,
    prefix_len: usize,
) -> Option<PathBuf> {
    let clean = safe_relative_archive_path(rel)?;
    let mut out = dest_root.to_path_buf();
    let mut units = prefix_len;
    let mut depth = 0usize;
    for comp in clean.components() {
        if let Component::Normal(part) = comp {
            depth += 1;
            if depth > MAX_ARCHIVE_TARGET_DEPTH {
                return None;
            }
            let name = sanitize_windows_filename(&part.to_string_lossy());
            units = units
                .saturating_add(1)
                .saturating_add(name.encode_utf16().count());
            if units > MAX_ARCHIVE_TARGET_UNITS {
                return None;
            }
            out.push(name);
        }
    }
    (depth > 0).then_some(out)
}

/// Copies one archive entry into `writer`, aborting once the remaining extraction budget is
/// exhausted. Accounting uses bytes actually written, so a lying entry header cannot bypass it.
/// `scratch` is the caller's reused 256 KiB copy buffer (P-13 size; grown here if a caller
/// passes a smaller one), so the extraction loops allocate it once, not once per entry.
pub(in crate::core) fn copy_entry_bounded<R: std::io::Read, W: std::io::Write>(
    reader: R,
    writer: &mut W,
    remaining: &mut u64,
    entry_name: &str,
    cancelled: &AtomicBool,
    scratch: &mut Vec<u8>,
) -> Result<(), String> {
    // Manual chunked copy (instead of `io::copy`) so a cancel request is honoured between
    // chunks instead of only after the whole entry lands (LG-011).
    let mut limited = reader.take(remaining.saturating_add(1));
    let mut written: u64 = 0;
    if scratch.len() < 256 * 1024 {
        scratch.resize(256 * 1024, 0);
    }
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err("extraction cancelled".to_string());
        }
        let n = limited.read(scratch).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        // Check the overage before writing: only the in-budget prefix of an over-budget
        // chunk lands; the excess is rejected without being written at all.
        let budget_left = *remaining - written;
        let fits = (n as u64).min(budget_left) as usize;
        if fits > 0 {
            writer
                .write_all(&scratch[..fits])
                .map_err(|e| e.to_string())?;
            written = written.saturating_add(fits as u64);
        }
        if (n as u64) > budget_left {
            return Err(format!(
                "archive entry '{entry_name}' exceeds the extraction size limit"
            ));
        }
    }
    *remaining -= written;
    Ok(())
}

#[cfg(test)]
fn extract_tar_reader<R: std::io::Read>(
    reader: R,
    dest_root: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<usize, String> {
    Ok(extract_tar_reader_counted(reader, dest_root, limits, zone, cancelled, None)?.skipped)
}

/// Budget for the whole decompressed TAR stream (headers, PAX/GNU
/// longname records, skipped-entry payloads and file data together).
/// The per-entry and written-bytes budgets alone do not bound this
/// stream: the `tar` crate decompresses skipped entries while seeking
/// to the next header and reads PAX/longname records fully into RAM
/// before LeanGet ever sees the entry, so a crafted `.tar.gz` could
/// force unbounded decompression/RAM use with entries that are never
/// written. The cap mirrors the written-bytes limits (total budget
/// plus per-entry header overhead, and the 200:1 expansion ratio with
/// the same 10 MiB floor as `entry_expansion_plausible`) so legitimate
/// archives are unaffected.
fn tar_stream_budget(limits: ExtractLimits, compressed_len: Option<u64>) -> u64 {
    let header_overhead = (limits.max_entries as u64).saturating_mul(2048);
    let total_cap = limits.max_total_bytes.saturating_add(header_overhead);
    match compressed_len {
        Some(compressed) => {
            let ratio_cap = compressed
                .saturating_mul(MAX_EXPANSION_RATIO)
                .max(10 * 1024 * 1024)
                .saturating_add(1024 * 1024)
                .saturating_add(header_overhead);
            total_cap.min(ratio_cap)
        }
        None => total_cap,
    }
}

/// Reader wrapper enforcing [`tar_stream_budget`] and cooperative
/// cancellation on every read from the (decompressed) TAR stream,
/// including reads the `tar` crate performs internally to skip
/// entries or load PAX/longname records.
struct BoundedTarReader<'a, R> {
    inner: R,
    remaining: u64,
    cancelled: &'a AtomicBool,
}

impl<R: Read> Read for BoundedTarReader<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Interrupted,
                "extraction cancelled",
            ));
        }
        if buf.is_empty() {
            return Ok(0);
        }
        // Once the budget is spent, probe a single byte so an
        // over-budget stream is detected instead of looking like a
        // clean EOF (an exactly-budget-sized stream still ends cleanly).
        let cap = if self.remaining == 0 {
            1
        } else {
            usize::try_from(self.remaining)
                .unwrap_or(usize::MAX)
                .min(buf.len())
        };
        let n = self.inner.read(&mut buf[..cap])?;
        if n as u64 > self.remaining {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "archive decompressed stream exceeds the extraction size limit",
            ));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}

fn extract_tar_reader_counted<R: std::io::Read>(
    reader: R,
    dest_root: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
    compressed_len: Option<u64>,
) -> Result<ExtractCounts, String> {
    let reader = BoundedTarReader {
        inner: reader,
        remaining: tar_stream_budget(limits, compressed_len),
        cancelled,
    };
    let mut archive = Archive::new(reader);
    let mut counts = ExtractCounts::default();
    let mut skipped_entries = 0usize;
    let entries = archive.entries().map_err(|e| e.to_string())?;
    let mut entry_count = 0usize;
    let mut remaining = limits.max_total_bytes;
    // One reused copy buffer for the whole extraction (was allocated per entry).
    let mut copy_scratch = vec![0u8; 256 * 1024];
    for entry_res in entries {
        if cancelled.load(Ordering::Relaxed) {
            return Err("extraction cancelled".to_string());
        }
        let mut entry = entry_res.map_err(|e| e.to_string())?;
        entry_count = entry_count.saturating_add(1);
        if entry_count > limits.max_entries {
            return Err(format!(
                "archive has more than {} entries",
                limits.max_entries
            ));
        }
        let etype = entry.header().entry_type();
        if etype.is_symlink() || etype.is_hard_link() {
            skipped_entries = skipped_entries.saturating_add(1);
            continue;
        }
        // An entry whose name is not valid UTF-8 / not a safe relative path
        // is skipped, not fatal -- but it is counted, so the result is never
        // reported (or recycled) as a complete extraction.
        let Ok(rel) = entry.path().map(|p| p.into_owned()) else {
            skipped_entries = skipped_entries.saturating_add(1);
            continue;
        };
        let Some(out_path) = safe_archive_target(dest_root, &rel) else {
            skipped_entries = skipped_entries.saturating_add(1);
            continue;
        };
        if etype.is_dir() {
            create_dir_all_checked(dest_root, &out_path)?;
        } else if etype.is_file() {
            if let Some(parent) = out_path.parent() {
                create_dir_all_checked(dest_root, parent)?;
            }
            let target = unique_extracted_target(&out_path).ok_or_else(|| {
                format!(
                    "archive entry '{}' has no free target name",
                    rel.to_string_lossy()
                )
            })?;
            // Per-entry cap from the header, enforced again on bytes
            // actually written via the capped remaining budget below.
            let declared = entry.header().size().unwrap_or(u64::MAX);
            if !entry_expansion_plausible(declared, None) {
                return Err(format!(
                    "archive entry '{}' exceeds the per-entry size limit",
                    rel.to_string_lossy()
                ));
            }
            let (mut out_file, motw_failed) = create_extracted_file(&target, dest_root, zone)?;
            counts.motw_failures = counts
                .motw_failures
                .saturating_add(usize::from(motw_failed));
            let mut entry_remaining = remaining.min(MAX_ENTRY_BYTES);
            let entry_budget_start = entry_remaining;
            {
                let mut out_buf = BufWriter::with_capacity(256 * 1024, &mut out_file);
                copy_entry_bounded(
                    &mut entry,
                    &mut out_buf,
                    &mut entry_remaining,
                    &rel.to_string_lossy(),
                    cancelled,
                    &mut copy_scratch,
                )?;
                out_buf.flush().map_err(|e| e.to_string())?;
            }
            remaining -= entry_budget_start - entry_remaining;
            // Durability: sync before the staging folder is published (and
            // before the original archive may be recycled).
            out_file.sync_data().map_err(|e| e.to_string())?;
            counts.files = counts.files.saturating_add(1);
            // Cumulative gzip expansion ratio (tar.gz): written bytes vs
            // the compressed archive length.
            let written_total = limits.max_total_bytes - remaining;
            if written_total > 10 * 1024 * 1024
                && compressed_len.is_some_and(|compressed| {
                    written_total
                        > compressed
                            .saturating_mul(MAX_EXPANSION_RATIO)
                            .saturating_add(1024 * 1024)
                })
            {
                return Err("archive expands beyond the decompression-ratio limit".to_string());
            }
        } else {
            // Device/FIFO/other non-file types are never materialised.
            skipped_entries = skipped_entries.saturating_add(1);
        }
    }
    counts.skipped = skipped_entries;
    Ok(counts)
}

/// Suffix of the staging folder extraction writes into before it is renamed to the final
/// destination.
const EXTRACT_STAGING_SUFFIX: &str = ".leanget-extracting";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

/// Creates a fresh staging folder for `dest_root` exclusively (`create_dir`,
/// never `create_dir_all` on an existing path). The name carries pid, a
/// process-local sequence and a nanosecond timestamp, and an already-existing
/// candidate is retried under a new name instead of being reused or deleted:
/// a user folder that happens to be called `<name>.leanget-extracting` (or a
/// leftover from a crashed run) is therefore never recursively removed by a
/// later extraction. Only the folder this call created is ever cleaned up.
fn create_extract_staging_dir(
    dest_root: &Path,
) -> Result<(PathBuf, Option<crate::io::atomic_fs::FileIdentity>), String> {
    let name = dest_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "extracted".to_string());
    for _ in 0..100 {
        let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let candidate = dest_root.with_file_name(format!(
            "{name}{EXTRACT_STAGING_SUFFIX}.{}.{seq}.{nanos}",
            std::process::id()
        ));
        match fs::create_dir(&candidate) {
            Ok(()) => {
                let identity = crate::io::atomic_fs::path_identity_no_reparse(&candidate);
                return Ok((candidate, identity));
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err.to_string()),
        }
    }
    Err("could not create a unique extraction staging folder".to_string())
}

/// Extracts `.zip`, `.tar.gz`, `.tgz`, or `.tar` into `<stem>/`, rejecting traversal or link
/// entries and enforcing [`DEFAULT_EXTRACT_LIMITS`].
/// `zone`, when set, is written as Mark-of-the-Web onto every extracted file.
#[cfg(test)]
pub(in crate::core) fn extract_archive_safely(
    archive_path: &Path,
    zone: Option<&ZoneMark>,
) -> Result<ExtractOutcome, String> {
    extract_archive_with_limits(archive_path, DEFAULT_EXTRACT_LIMITS, zone)
}

/// Like [`extract_archive_safely`], but aborts with a "cancelled" error as soon as
/// `cancelled` is set (checked per entry and per copied chunk, LG-011). The staging
/// folder is removed on cancel exactly like on any other extraction failure, so no
/// half-extracted files are ever published.
#[cfg(test)]
pub(in crate::core) fn extract_archive_safely_cancellable(
    archive_path: &Path,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<ExtractOutcome, String> {
    extract_archive_with_limits_cancellable(archive_path, DEFAULT_EXTRACT_LIMITS, zone, cancelled)
}

/// Handle-bound extraction (R10 P2-1): extracts from the already-open `archive_file` —
/// the same handle the SHA-256 verdict was computed through — instead of reopening
/// `archive_path`. The path only supplies the format suffix and destination derivation;
/// every archive byte comes from the handle, rewound to the start first.
pub(in crate::core) fn extract_archive_safely_cancellable_from_file(
    archive_path: &Path,
    archive_file: File,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<ExtractOutcome, String> {
    extract_archive_from_file_with_limits(
        archive_path,
        archive_file,
        DEFAULT_EXTRACT_LIMITS,
        zone,
        cancelled,
    )
}

#[cfg(test)]
pub(in crate::core) fn extract_archive_with_limits(
    archive_path: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
) -> Result<ExtractOutcome, String> {
    extract_archive_with_limits_cancellable(archive_path, limits, zone, &AtomicBool::new(false))
}

/// Creates `path` (at-or-below the staging `root`) only if no existing
/// component between them is a symbolic link or reparse point: a junction
/// swapped in during extraction must not redirect the writes that follow.
pub(crate) fn create_dir_all_checked(root: &Path, path: &Path) -> Result<(), String> {
    if is_reparse_or_symlink(root) {
        return Err("extraction root is a symbolic link; refusing to write through it".to_string());
    }
    let mut current = path.to_path_buf();
    loop {
        if current == *root {
            break;
        }
        if is_reparse_or_symlink(&current) {
            return Err(
                "extraction path contains a symbolic link; refusing to write through it"
                    .to_string(),
            );
        }
        match current.parent() {
            Some(parent) if parent.starts_with(root) => current = parent.to_path_buf(),
            _ => break,
        }
    }
    fs::create_dir_all(path).map_err(|e| e.to_string())
}

/// Removes the extraction staging directory only when it still is the
/// folder this extraction created (`identity` captured at creation): a
/// swapped-in junction/symlink is unlinked itself, a swapped-in foreign
/// real folder is left untouched and logged — recursive delete by path
/// alone would destroy whatever now sits at the staging name.
fn remove_staging_dir(staging: &Path, identity: Option<crate::io::atomic_fs::FileIdentity>) {
    if is_reparse_or_symlink(staging) {
        if fs::remove_dir(staging).is_err() {
            let _ = fs::remove_file(staging);
        }
        return;
    }
    if let Some(identity) = identity
        && crate::io::atomic_fs::path_identity_no_reparse(staging) != Some(identity)
    {
        crate::io::diag::note(&format!(
            "extraction staging folder {} changed identity; leaving it in place instead of deleting a foreign folder",
            staging.display()
        ));
        return;
    }
    let _ = fs::remove_dir_all(staging);
}

/// Deletes a previously published extraction folder only when it still
/// is the exact directory object extraction created (identity captured
/// at publish): a swapped/foreign folder at that name is kept and logged.
pub(in crate::core) fn remove_extracted_dir_verified(dir: &Path, identity: Option<[u32; 3]>) {
    if is_reparse_or_symlink(dir) {
        crate::io::diag::note(&format!(
            "refusing to delete extracted folder {}: it is a symlink or reparse point; keeping it",
            dir.display()
        ));
        return;
    }
    let expected = identity.map(|[a, b, c]| (a, b, c));
    if expected.is_some_and(|expected| {
        crate::io::atomic_fs::path_identity_no_reparse(dir) != Some(expected)
    }) {
        crate::io::diag::note(&format!(
            "refusing to delete extracted folder {}: it changed identity since extraction; keeping it",
            dir.display()
        ));
        return;
    }
    if let Err(err) = fs::remove_dir_all(dir)
        && err.kind() != std::io::ErrorKind::NotFound
    {
        crate::io::diag::note(&format!(
            "failed to delete extracted folder {}: {err}",
            dir.display()
        ));
    }
}

/// Opens a downloaded archive once, read-only, for hashing and then extraction (R10 P2-1):
/// the same handle must serve both steps so a path swap between the SHA-256 verdict and
/// extraction cannot substitute different bytes. On Windows the open binds the final
/// component with `FILE_FLAG_OPEN_REPARSE_POINT` (symlink/junction refused; cloud
/// placeholders re-opened only after the handle proves the same volume+file-index
/// identity, mirroring `atomic_fs::open_read_no_reparse`), requests only
/// `FILE_SHARE_READ` (other writers/deleters are denied while the handle is held), and
/// verifies the handle's final path stays below the archive's parent folder. The
/// final-path check is self-contained here (same rule the extraction-target checks use)
/// so this opener does not depend on target-verification helpers from other slices.
/// Off Windows this is a plain read open.
pub(in crate::core) fn open_downloaded_archive_handle(path: &Path) -> std::io::Result<File> {
    #[cfg(windows)]
    {
        open_downloaded_archive_handle_windows(path)
    }
    #[cfg(not(windows))]
    {
        File::open(path)
    }
}

#[cfg(windows)]
fn open_downloaded_archive_handle_windows(path: &Path) -> std::io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;

    const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
    const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
    const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
    let refuse_link = || {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "archive path is a symbolic link or junction; refusing to follow it",
        )
    };
    let open = |open_reparse: bool| {
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true)
            .share_mode(windows::Win32::Storage::FileSystem::FILE_SHARE_READ.0);
        if open_reparse {
            opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        opts.open(path)
    };
    let verify_inside_parent = |handle_file: &File| -> std::io::Result<()> {
        // P21 unified with fixF (R12): one fail-closed, separator-boundary
        // final-path check (`verify_handle_inside_root_windows`) serves both
        // callers; here the root is the archive's parent folder (falling back
        // to "." when the path has no non-empty parent, as the deleted
        // `verify_archive_handle_inside_parent` duplicate did).
        let root = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        if verify_handle_inside_root_windows(handle_file, root) {
            Ok(())
        } else {
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "archive handle resolves outside its parent folder; refusing to use it",
            ))
        }
    };

    let file = open(true)?;
    let attributes = crate::io::win32_file::file_attributes_of(&file)?;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT == 0 {
        verify_inside_parent(&file)?;
        return Ok(file);
    }
    let tag = crate::io::win32_file::reparse_tag_of(&file)?;
    if tag == IO_REPARSE_TAG_SYMLINK || tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    if !is_cloud_archive_tag(tag) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "archive path is an unsupported reparse point; refusing to follow it",
        ));
    }
    let first_id = crate::io::win32_file::file_id_of(&file)?;
    drop(file);
    let reopened = open(false)?;
    if crate::io::win32_file::file_id_of(&reopened)? != first_id {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "archive path changed identity while opening; refusing to follow it",
        ));
    }
    let reopened_tag = crate::io::win32_file::reparse_tag_of(&reopened)?;
    if reopened_tag == IO_REPARSE_TAG_SYMLINK || reopened_tag == IO_REPARSE_TAG_MOUNT_POINT {
        return Err(refuse_link());
    }
    verify_inside_parent(&reopened)?;
    Ok(reopened)
}

/// Microsoft cloud-filter reparse tags (`IO_REPARSE_TAG_CLOUD*`): masking bits 12-15
/// classifies every documented cloud tag (same rule as `atomic_fs`).
#[cfg(windows)]
fn is_cloud_archive_tag(tag: u32) -> bool {
    tag & 0xFFFF_0FFF == 0x9000_001A
}

#[cfg(test)]
fn extract_archive_with_limits_cancellable(
    archive_path: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<ExtractOutcome, String> {
    if !is_supported_archive(archive_path) {
        return Ok(ExtractOutcome::default());
    }
    // Path-based entry (tests and legacy callers): open once through the verified
    // handle helper, then extract from that handle exactly like the hash-bound path.
    let file = open_downloaded_archive_handle(archive_path).map_err(|e| e.to_string())?;
    extract_archive_from_file_with_limits(archive_path, file, limits, zone, cancelled)
}

fn extract_archive_from_file_with_limits(
    archive_path: &Path,
    mut archive_file: File,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<ExtractOutcome, String> {
    if !is_supported_archive(archive_path) {
        return Ok(ExtractOutcome::default());
    }
    // The verdict hash consumed the handle to EOF; extraction always starts at 0.
    archive_file
        .seek(SeekFrom::Start(0))
        .map_err(|e| e.to_string())?;

    let dest_root = archive_dest_root(archive_path)?;
    // Exclusive creation is the ownership proof: cleanup below only ever
    // removes this freshly created folder, never a pre-existing one.
    let (staging, staging_identity) = create_extract_staging_dir(&dest_root)?;
    let counts = match extract_into_file(
        archive_path,
        archive_file,
        &staging,
        limits,
        zone,
        cancelled,
    ) {
        Ok(counts) => counts,
        Err(err) => {
            remove_staging_dir(&staging, staging_identity);
            return Err(err);
        }
    };
    // Empty / non-file-only archive: publishing an empty folder would let
    // the caller recycle the only copy. Fail honestly, keep the archive.
    if counts.files == 0 {
        remove_staging_dir(&staging, staging_identity);
        return Err(format!(
            "archive contains no extractable files ({} entr{} skipped)",
            counts.skipped,
            if counts.skipped == 1 { "y" } else { "ies" }
        ));
    }
    // Publish identity: the staging path must still be the folder we
    // created, not a junction/foreign folder swapped in during extraction.
    if is_reparse_or_symlink(&staging)
        || staging_identity.is_some_and(|identity| {
            crate::io::atomic_fs::path_identity_no_reparse(&staging) != Some(identity)
        })
    {
        remove_staging_dir(&staging, staging_identity);
        return Err(
            "extraction staging folder changed identity; refusing to publish it".to_string(),
        );
    }
    // WHY: Defender or the indexer can briefly hold freshly extracted files, so publish with the
    // same transient-lock retry used for every other network-derived rename.
    if let Err(err) = crate::io::atomic_fs::rename_with_retry(&staging, &dest_root) {
        remove_staging_dir(&staging, staging_identity);
        return Err(err.to_string());
    }
    Ok(ExtractOutcome {
        extracted: true,
        skipped_entries: counts.skipped,
        dest_identity: crate::io::atomic_fs::path_identity_no_reparse(&dest_root),
        dest_root: Some(dest_root),
        motw_failures: counts.motw_failures,
    })
}

/// Entry-count / central-directory-size precheck from the EOCD record before
/// the zip crate parses the whole central directory into memory (LG-003).
///
/// A real EOCD ends exactly at EOF (22 + comment length); a signature planted
/// mid-tail is not one. When neither 16/32-bit field carries the ZIP64
/// sentinel, both are validated directly. When either field IS a sentinel,
/// the real values live in the ZIP64 EOCD Record, located via the ZIP64 EOCD
/// Locator immediately preceding the EOCD: a valid small ZIP64 archive (real
/// count far below the sentinel) passes, while a sentinel without a locator,
/// a truncated/out-of-bounds record, or real values over the limits fail
/// closed. Fail-closed throughout: no EOCD in the tail window, an unreadable
/// tail, multi-disk fields, or a central directory whose declared
/// offset+size does not end at or before the EOCD (ZIP64 record) are all
/// rejected here instead of being handed to the parser on trust.
fn precheck_zip_eocd(file: &mut File, max_entries: usize, max_cd_bytes: u64) -> Result<(), String> {
    use std::io::{Read, Seek, SeekFrom};

    let u16_at = |slice: &[u8], at: usize| -> Option<u16> {
        slice
            .get(at..at + 2)
            .map(|b| u16::from_le_bytes([b[0], b[1]]))
    };
    let u32_at = |slice: &[u8], at: usize| -> Option<u32> {
        slice
            .get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let u64_at = |slice: &[u8], at: usize| -> Option<u64> {
        slice
            .get(at..at + 8)
            .map(|b| u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    };

    let file_len = file.metadata().map_err(|e| e.to_string())?.len();
    let tail_len = file_len.min(65_557);
    if tail_len < 22 {
        return Err("archive is too small to be a ZIP file".to_string());
    }
    let tail_start = file_len - tail_len;
    file.seek(SeekFrom::Start(tail_start))
        .map_err(|e| format!("archive tail could not be read: {e}"))?;
    let mut tail = vec![0u8; tail_len as usize];
    file.read_exact(&mut tail)
        .map_err(|e| format!("archive tail could not be read: {e}"))?;

    let mut pos = tail.len() - 22;
    let eocd_pos = loop {
        let comment_len = u16_at(&tail, pos + 20).unwrap_or(u16::MAX);
        let eocd_here = tail.get(pos..pos + 4) == Some(&[0x50, 0x4B, 0x05, 0x06][..])
            && pos + 22 + usize::from(comment_len) == tail.len();
        if eocd_here {
            break Some(pos);
        }
        if pos == 0 {
            break None;
        }
        pos -= 1;
    };
    let Some(pos) = eocd_pos else {
        return Err("archive has no ZIP end-of-central-directory record".to_string());
    };
    let eocd_abs = tail_start + pos as u64;
    let (Some(disk_number), Some(cd_start_disk), Some(entries_this_disk)) = (
        u16_at(&tail, pos + 4),
        u16_at(&tail, pos + 6),
        u16_at(&tail, pos + 8),
    ) else {
        return Err("archive end-of-central-directory record is truncated".to_string());
    };
    let (Some(entries_16), Some(cd_size_32), Some(cd_offset_32)) = (
        u16_at(&tail, pos + 10),
        u32_at(&tail, pos + 12),
        u32_at(&tail, pos + 16),
    ) else {
        return Err("archive end-of-central-directory record is truncated".to_string());
    };
    let needs_zip64 = entries_16 == u16::MAX || cd_size_32 == u32::MAX || cd_offset_32 == u32::MAX;

    if !needs_zip64 {
        // Caps first (LG-003): an over-limit count/size is rejected by that
        // alone, before the structural multi-disk/bounds checks below.
        if usize::from(entries_16) > max_entries {
            return Err(format!(
                "archive has {entries_16} entries; limit is {max_entries}"
            ));
        }
        if u64::from(cd_size_32) > max_cd_bytes {
            return Err(format!(
                "archive central directory is {cd_size_32} bytes; limit is {max_cd_bytes} bytes"
            ));
        }
        if disk_number != 0 || cd_start_disk != 0 || entries_this_disk != entries_16 {
            return Err("multi-disk ZIP archives are not supported".to_string());
        }
        // Bounds: the declared central directory must lie inside the file
        // and end at or before the EOCD record itself.
        let cd_end = u64::from(cd_offset_32)
            .checked_add(u64::from(cd_size_32))
            .ok_or_else(|| "archive central directory bounds overflow".to_string())?;
        if cd_end > eocd_abs {
            return Err("archive central directory extends past its end record".to_string());
        }
        return Ok(());
    }

    // ZIP64 sentinel in at least one field: the real values are in the ZIP64
    // EOCD Record, reachable only through its locator directly before the EOCD.
    // The locator is addressed by absolute file offset: with a near-max-size
    // archive comment it can sit before the tail window (review P3-1).
    let Some(locator_abs) = (tail_start + pos as u64).checked_sub(20) else {
        return Err("archive uses ZIP64 sentinels without a ZIP64 locator".to_string());
    };
    let mut locator_bytes = [0u8; 20];
    if locator_abs >= tail_start {
        let start = (locator_abs - tail_start) as usize;
        let Some(locator_slice) = tail.get(start..start + 20) else {
            return Err("archive uses ZIP64 sentinels without a ZIP64 locator".to_string());
        };
        locator_bytes.copy_from_slice(locator_slice);
    } else if file.seek(SeekFrom::Start(locator_abs)).is_err()
        || file.read_exact(&mut locator_bytes).is_err()
    {
        return Err("archive ZIP64 locator could not be read".to_string());
    }
    if locator_bytes.get(..4) != Some(&[0x50, 0x4B, 0x06, 0x07][..]) {
        return Err("archive uses ZIP64 sentinels without a ZIP64 locator".to_string());
    }
    let Some(zip64_offset) = u64_at(&locator_bytes, 8) else {
        return Err("archive has a truncated ZIP64 locator".to_string());
    };
    let Some(record_end) = zip64_offset.checked_add(56) else {
        return Err("archive ZIP64 record offset overflows".to_string());
    };
    if record_end > file_len {
        return Err("archive ZIP64 record extends past the end of the file".to_string());
    }
    let mut record = [0u8; 56];
    if zip64_offset >= tail_start {
        let start = (zip64_offset - tail_start) as usize;
        let Some(record_slice) = tail.get(start..start + 56) else {
            return Err("archive ZIP64 record is outside the readable tail".to_string());
        };
        record.copy_from_slice(record_slice);
    } else {
        if file.seek(SeekFrom::Start(zip64_offset)).is_err() {
            return Err("archive ZIP64 record could not be read".to_string());
        }
        if file.read_exact(&mut record).is_err() {
            return Err("archive ZIP64 record could not be read".to_string());
        }
    }
    if record.get(..4) != Some(&[0x50, 0x4B, 0x06, 0x06][..]) {
        return Err("archive ZIP64 record has an invalid signature".to_string());
    }
    let (Some(entries_64), Some(cd_size_64), Some(cd_offset_64)) = (
        u64_at(&record, 32),
        u64_at(&record, 40),
        u64_at(&record, 48),
    ) else {
        return Err("archive ZIP64 record is truncated".to_string());
    };
    // Caps first (LG-003), as in the non-ZIP64 branch above: an over-limit
    // count/size is rejected by that alone.
    if entries_64 > max_entries as u64 {
        return Err(format!(
            "archive has {entries_64} entries; limit is {max_entries}"
        ));
    }
    if cd_size_64 > max_cd_bytes {
        return Err(format!(
            "archive central directory is {cd_size_64} bytes; limit is {max_cd_bytes} bytes"
        ));
    }
    // Bounds + multi-disk: record size field, disk fields, entries on this
    // disk, and CD offset+size ending at or before the ZIP64 record.
    let record_size = u64_at(&record, 4).unwrap_or(0);
    let zip64_disk = u32_at(&record, 16).unwrap_or(1);
    let zip64_cd_disk = u32_at(&record, 20).unwrap_or(1);
    let entries_this_disk_64 = u64_at(&record, 24).unwrap_or(u64::MAX);
    if record_size < 44
        || zip64_disk != 0
        || zip64_cd_disk != 0
        || entries_this_disk_64 != entries_64
        || record_end > locator_abs
    {
        return Err("archive ZIP64 record is malformed or multi-disk".to_string());
    }
    let cd_end_64 = cd_offset_64
        .checked_add(cd_size_64)
        .ok_or_else(|| "archive central directory bounds overflow".to_string())?;
    if cd_end_64 > zip64_offset {
        return Err("archive central directory extends past its ZIP64 record".to_string());
    }
    // Non-sentinel EOCD fields must agree with the ZIP64 record.
    if (entries_16 != u16::MAX && u64::from(entries_16) != entries_64)
        || (cd_size_32 != u32::MAX && u64::from(cd_size_32) != cd_size_64)
        || (cd_offset_32 != u32::MAX && u64::from(cd_offset_32) != cd_offset_64)
    {
        return Err("archive ZIP64 and end records disagree".to_string());
    }
    Ok(())
}

fn extract_into_file(
    archive_path: &Path,
    mut file: File,
    dest_root: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<ExtractCounts, String> {
    // Re-checked at entry (the caller checked before creating it): if the
    // staging path was swapped for a junction since, refuse to write through it.
    if is_reparse_or_symlink(dest_root) {
        return Err(
            "extraction staging path is a symbolic link; refusing to extract through it"
                .to_string(),
        );
    }
    let lower = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();

    if lower.ends_with(".zip") {
        // P-13: open the archive once, run the EOCD precheck on that handle, rewind and hand a
        // buffered reader to the zip crate (previously the file was opened twice and read
        // unbuffered).
        // Entry-count / CD-size precheck from the EOCD (and ZIP64) record
        // before the zip crate parses the whole central directory (LG-003).
        precheck_zip_eocd(&mut file, limits.max_entries, MAX_LOCAL_ZIP_CD_BYTES)?;
        file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
        let buffered = BufReader::with_capacity(256 * 1024, file);
        let mut archive = zip::ZipArchive::new(buffered).map_err(|e| e.to_string())?;
        if archive.len() > limits.max_entries {
            return Err(format!(
                "archive has {} entries; limit is {}",
                archive.len(),
                limits.max_entries
            ));
        }
        fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
        let mut remaining = limits.max_total_bytes;
        let mut counts = ExtractCounts::default();
        let mut skipped_entries = 0usize;
        // One reused copy buffer for the whole extraction (was allocated per entry).
        let mut copy_scratch = vec![0u8; 256 * 1024];

        for idx in 0..archive.len() {
            if cancelled.load(Ordering::Relaxed) {
                return Err("extraction cancelled".to_string());
            }
            let mut entry = archive.by_index(idx).map_err(|e| e.to_string())?;
            if entry.is_symlink() {
                skipped_entries = skipped_entries.saturating_add(1);
                continue;
            }
            // zip 9's enclosed_name() rejects Windows-invalid components outright (device
            // names, ADS colons); safe_archive_target below sanitizes those instead of
            // dropping the entry, and rejects traversal/absolute paths itself — so feed it
            // the raw entry name and let our validation decide.
            let Ok(raw_name) = entry.name().map(|n| n.into_owned()) else {
                skipped_entries = skipped_entries.saturating_add(1);
                continue;
            };
            let Some(out_path) = safe_archive_target(dest_root, Path::new(&raw_name)) else {
                skipped_entries = skipped_entries.saturating_add(1);
                continue;
            };
            if entry.is_dir() {
                create_dir_all_checked(dest_root, &out_path)?;
                continue;
            }
            // Non-file entries (FIFO/device/socket unix types) are counted
            // as skipped, never materialised as regular files.
            if let Some(mode) = entry.unix_mode()
                && mode & 0o170000 != 0
                && mode & 0o170000 != 0o100000
            {
                skipped_entries = skipped_entries.saturating_add(1);
                continue;
            }
            if !entry_expansion_plausible(entry.size(), Some(entry.compressed_size())) {
                return Err(format!(
                    "archive entry '{raw_name}' exceeds the per-entry size or decompression-ratio limit"
                ));
            }
            if let Some(parent) = out_path.parent() {
                create_dir_all_checked(dest_root, parent)?;
            }
            let target = unique_extracted_target(&out_path)
                .ok_or_else(|| format!("archive entry '{}' has no free target name", raw_name))?;
            let (mut out_file, motw_failed) = create_extracted_file(&target, dest_root, zone)?;
            counts.motw_failures = counts
                .motw_failures
                .saturating_add(usize::from(motw_failed));
            let mut entry_remaining = remaining.min(MAX_ENTRY_BYTES);
            let entry_budget_start = entry_remaining;
            {
                let mut out_buf = BufWriter::with_capacity(256 * 1024, &mut out_file);
                copy_entry_bounded(
                    &mut entry,
                    &mut out_buf,
                    &mut entry_remaining,
                    &raw_name,
                    cancelled,
                    &mut copy_scratch,
                )?;
                out_buf.flush().map_err(|e| e.to_string())?;
            }
            remaining -= entry_budget_start - entry_remaining;
            out_file.sync_data().map_err(|e| e.to_string())?;
            counts.files = counts.files.saturating_add(1);
        }
        counts.skipped = skipped_entries;
        return Ok(counts);
    }

    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
        // Multi-member gzip is valid gzip: a plain GzDecoder would silently
        // stop after the first member and drop later TAR entries. P-13: buffered reads.
        let compressed_len = file.metadata().map(|m| m.len()).ok();
        let buffered = BufReader::with_capacity(256 * 1024, file);
        return extract_tar_reader_counted(
            MultiGzDecoder::new(buffered),
            dest_root,
            limits,
            zone,
            cancelled,
            compressed_len,
        );
    }

    if lower.ends_with(".tar") {
        fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
        let buffered = BufReader::with_capacity(256 * 1024, file);
        return extract_tar_reader_counted(buffered, dest_root, limits, zone, cancelled, None);
    }

    Ok(ExtractCounts::default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::*;
    use std::fs;

    #[test]
    fn handle_bound_extraction_reads_opened_bytes_not_swapped_path() {
        // R10 P2-1: extraction must consume the already-open handle (the one the hash
        // verdict described), never reopen the path. A plain open is used here because
        // its default sharing permits the path swap on every platform; the verified
        // opener's deny-write/delete sharing is covered by the Windows test below.
        let dir = fresh_dir("handle_bound_extract");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(&zip_path, &[("a.txt", b"original")], &[]);
        let handle = File::open(&zip_path).expect("open archive");

        let swapped = dir.join("swapped.zip");
        write_test_zip(&swapped, &[("a.txt", b"swapped")], &[]);
        fs::remove_file(&zip_path).expect("swap out original");
        fs::rename(&swapped, &zip_path).expect("swap in replacement");

        let outcome = extract_archive_safely_cancellable_from_file(
            &zip_path,
            handle,
            None,
            &AtomicBool::new(false),
        )
        .expect("extract via handle");
        assert!(outcome.extracted);
        assert_eq!(
            fs::read(dir.join("bundle").join("a.txt")).expect("read extracted"),
            b"original",
            "extraction must yield the opened handle's bytes, not the swapped path's"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    /// Measurement harness for MED-4 (R12 stretch): wall time of the sha256
    /// verdict hash plus extraction on a synthetic zip fixture, so a PC-side
    /// run can attribute hash-vs-extract cost before any optimization.
    /// Patterned (highly compressible) payload: timings cover the pipeline
    /// mechanics, not deflate's worst case.
    /// LG-R13-001: mirrors the production handle path in `task.rs`
    /// (`post_process`): the archive is opened once via
    /// `open_downloaded_archive_handle`, hashed through that handle, and
    /// extracted from the same handle (which rewinds it to 0) via
    /// `extract_archive_safely_cancellable_from_file` — no path-based
    /// reopen for either step.
    /// Run with: cargo test --release --lib measure_hash_extract_cost -- --ignored --nocapture
    #[test]
    #[ignore = "measurement harness; run with --ignored --nocapture"]
    fn measure_hash_extract_cost() {
        let dir = fresh_dir("hash_extract_measure");
        for (files, bytes_each) in [(4usize, 256 * 1024usize), (16, 1024 * 1024)] {
            let owned: Vec<(String, Vec<u8>)> = (0..files)
                .map(|i| {
                    let mut data = vec![0u8; bytes_each];
                    for (j, b) in data.iter_mut().enumerate() {
                        *b = ((i * 31 + j * 7) % 251) as u8;
                    }
                    (format!("entry-{i}.bin"), data)
                })
                .collect();
            let refs: Vec<(&str, &[u8])> = owned
                .iter()
                .map(|(name, data)| (name.as_str(), data.as_slice()))
                .collect();
            let zip_path = dir.join(format!("bundle-{files}x{bytes_each}.zip"));
            write_test_zip(&zip_path, &refs, &[]);
            let zip_bytes = fs::metadata(&zip_path).expect("zip metadata").len();

            // Production path (task.rs post_process): open once, hash through
            // the handle, then extract from the same handle (the extraction
            // entry rewinds it to the start, as in production).
            let hash_start = std::time::Instant::now();
            let mut handle =
                open_downloaded_archive_handle(&zip_path).expect("open zip once for hash");
            let (hash, _bytes) = crate::core::hash::compute_sha256_hex_from_reader(&mut handle)
                .expect("hash zip through handle");
            let hash_elapsed = hash_start.elapsed();

            let extract_start = std::time::Instant::now();
            let outcome = extract_archive_safely_cancellable_from_file(
                &zip_path,
                handle,
                None,
                &AtomicBool::new(false),
            )
            .expect("extract zip from hash handle");
            let extract_elapsed = extract_start.elapsed();

            assert!(outcome.extracted, "synthetic zip must extract");
            assert_eq!(hash.len(), 64, "sha256 hex digest");
            println!(
                "MED-4 measure: entries={files} bytes_each={bytes_each} zip_bytes={zip_bytes} \
                 hash={hash_elapsed:?} extract={extract_elapsed:?} total={:?}",
                hash_elapsed + extract_elapsed
            );
            let _ = fs::remove_file(&zip_path);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn downloaded_archive_handle_refuses_symlink_and_denies_writers() {
        // R10 P2-1 (Windows-only semantics; compile-verified on Windows): the verified
        // opener refuses a symlinked archive path outright and holds the file with
        // FILE_SHARE_READ only, so a second writer is denied while the handle lives.
        let dir = fresh_dir("archive_handle_link");
        let target = dir.join("real.zip");
        write_test_zip(&target, &[("a.txt", b"real")], &[]);
        let link = dir.join("link.zip");
        std::os::windows::fs::symlink_file(&target, &link).expect("plant symlink");

        assert!(
            open_downloaded_archive_handle(&link).is_err(),
            "symlinked archive path must be refused"
        );

        let handle = open_downloaded_archive_handle(&target).expect("open real archive");
        let writer = std::fs::OpenOptions::new().write(true).open(&target);
        assert!(
            writer.is_err(),
            "second writer must be denied while the archive handle is held"
        );
        drop(handle);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn safe_tar_gz_extraction_rejects_traversal_and_extracts_valid_files() {
        let dir = fresh_dir("tar_extract");
        let archive_path = dir.join("bundle.tar.gz");
        {
            let file = File::create(&archive_path).expect("create");
            let enc = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut builder = tar::Builder::new(enc);
            let data = b"hello tar";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, "sub/hello.txt", &data[..])
                .expect("append valid");
            builder.finish().expect("finish");
        }

        assert!(
            extract_archive_safely(&archive_path, None)
                .expect("extract")
                .extracted
        );
        assert_eq!(
            fs::read_to_string(dir.join("bundle").join("sub").join("hello.txt")).expect("read"),
            "hello tar"
        );
        assert!(safe_relative_archive_path(Path::new("../escape.txt")).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_entry_names_are_sanitized_below_the_destination() {
        let dest = Path::new(r"C:\downloads\bundle");
        for (raw, expected) in [
            ("CON", "_CON"),
            ("sub/NUL.txt", r"sub\_NUL.txt"),
            ("name:ads", "name_ads"),
            ("trailing. ", "trailing"),
            ("ok.txt", "ok.txt"),
        ] {
            let target = safe_archive_target(dest, Path::new(raw)).expect("safe target");
            let rel = target.strip_prefix(dest).expect("below destination");
            assert_eq!(rel.to_string_lossy(), expected, "entry {raw:?}");
        }
        assert!(safe_archive_target(dest, Path::new("../escape")).is_none());
        assert!(safe_archive_target(dest, Path::new(r"..\escape")).is_none());
    }

    #[test]
    fn archive_target_total_path_and_depth_are_capped() {
        let dest = Path::new(r"C:\downloads\bundle");
        // Depth cap: 64 components pass, 65 are refused.
        let at_depth = vec!["d"; MAX_ARCHIVE_TARGET_DEPTH].join("/");
        assert!(safe_archive_target(dest, Path::new(&at_depth)).is_some());
        let over_depth = vec!["d"; MAX_ARCHIVE_TARGET_DEPTH + 1].join("/");
        assert!(safe_archive_target(dest, Path::new(&over_depth)).is_none());
        // Total-length cap: individually legal components (each capped at 200
        // UTF-16 units by the sanitizer) still cannot stack past the total.
        let long = vec!["a".repeat(200); 6].join("/");
        assert!(safe_archive_target(dest, Path::new(&long)).is_none());
        let fits = vec!["a".repeat(200); 4].join("/");
        assert!(safe_archive_target(dest, Path::new(&fits)).is_some());
    }

    // LG-R20-001: the checked set is exactly the components strictly below the
    // trusted base (base itself trusted/unchecked, dest_root inclusive).
    #[test]
    fn dest_root_components_below_trusted_base_are_exact() {
        let base = Path::new(r"C:\downloads");
        let root = base.join("stem").join("sub");
        assert_eq!(
            dest_root_components_below(base, &root),
            Some(vec![base.join("stem"), root.clone()])
        );
        assert_eq!(dest_root_components_below(base, base), Some(vec![]));
        assert!(dest_root_components_below(base, Path::new(r"C:\other\stem")).is_none());
        assert!(dest_root_components_below(base, &base.join("..").join("stem")).is_none());
        // Non-existent components are not reparse points; a root outside the
        // trusted base fails closed.
        assert!(dest_root_reparse_free(base, &root));
        assert!(!dest_root_reparse_free(Path::new(r"C:\other"), &root));
    }

    #[cfg(unix)]
    #[test]
    fn a_symlinked_dest_root_component_below_the_base_is_refused() {
        let dir = fresh_dir("ziproot_stem");
        let base = dir.join("base");
        let outside = dir.join("outside");
        std::fs::create_dir_all(&base).expect("base");
        std::fs::create_dir_all(&outside).expect("outside");
        std::os::unix::fs::symlink(&outside, base.join("stem")).expect("stem link");
        assert!(!dest_root_reparse_free(&base, &base.join("stem")));
        assert!(!dest_root_reparse_free(
            &base,
            &base.join("stem").join("sub")
        ));
        assert!(dest_root_reparse_free(&base, &base.join("plain")));
        // LG-R20-002 helper seam: a parent swapped for a link mid-stream makes
        // the publish-phase ancestor re-check fail (file path => parent included).
        let root = base.join("plain");
        std::fs::create_dir_all(&root).expect("root");
        std::os::unix::fs::symlink(&outside, root.join("linkdir")).expect("linkdir");
        assert!(!ancestors_reparse_free(
            &root,
            &root.join("linkdir").join("f.txt")
        ));
        assert!(ancestors_reparse_free(&root, &root.join("f.txt")));
        let _ = std::fs::remove_file(base.join("stem"));
        let _ = std::fs::remove_file(root.join("linkdir"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_extraction_skips_links_sanitizes_names_and_enforces_limits() {
        let dir = fresh_dir("archive_limits");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(
            &zip_path,
            &[
                ("a.txt", b"aaaa"),
                ("CON", b"device"),
                ("sub/NUL.txt", b"nul"),
            ],
            &[("link.txt", "a.txt")],
        );

        assert!(
            extract_archive_with_limits(
                &zip_path,
                ExtractLimits {
                    max_entries: 10,
                    max_total_bytes: 1024,
                },
                None,
            )
            .expect("control extraction")
            .extracted
        );
        let root = dir.join("bundle");
        assert_eq!(fs::read(root.join("a.txt")).expect("a.txt"), b"aaaa");
        assert_eq!(
            fs::read(root.join("_CON")).expect("sanitized device"),
            b"device"
        );
        assert_eq!(
            fs::read(root.join("sub").join("_NUL.txt")).expect("sanitized nul"),
            b"nul"
        );
        assert!(
            !root.join("link.txt").exists(),
            "zip symlink entries must be skipped"
        );

        let entry_limited = extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 1,
                max_total_bytes: 1024,
            },
            None,
        );
        assert!(entry_limited.is_err(), "entry cap must reject the archive");

        let _ = fs::remove_dir_all(&root);
        let size_limited = extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 10,
                max_total_bytes: 5,
            },
            None,
        );
        assert!(size_limited.is_err(), "size cap must reject the archive");

        let _ = fs::remove_dir_all(&dir);
    }

    /// Rewrite a small normal ZIP into a ZIP64-shaped one: EOCD fields carry
    /// the 0xFFFF/0xFFFFFFFF sentinels while the real entry count lives in a
    /// valid ZIP64 EOCD Record + Locator inserted before the EOCD (LG-003).
    fn zip64_patched(bytes: &[u8], entries_64: u64) -> Vec<u8> {
        let eocd = bytes.len() - 22;
        assert_eq!(&bytes[eocd..eocd + 4], b"PK\x05\x06");
        let cd_size = u32::from_le_bytes(bytes[eocd + 12..eocd + 16].try_into().expect("cd size"));
        let cd_offset =
            u32::from_le_bytes(bytes[eocd + 16..eocd + 20].try_into().expect("cd offset"));
        let mut record = vec![0u8; 56];
        record[0..4].copy_from_slice(b"PK\x06\x06");
        record[4..12].copy_from_slice(&44u64.to_le_bytes());
        record[12..14].copy_from_slice(&45u16.to_le_bytes());
        record[14..16].copy_from_slice(&45u16.to_le_bytes());
        record[24..32].copy_from_slice(&entries_64.to_le_bytes());
        record[32..40].copy_from_slice(&entries_64.to_le_bytes());
        record[40..48].copy_from_slice(&u64::from(cd_size).to_le_bytes());
        record[48..56].copy_from_slice(&u64::from(cd_offset).to_le_bytes());
        let mut locator = vec![0u8; 20];
        locator[0..4].copy_from_slice(b"PK\x06\x07");
        locator[8..16].copy_from_slice(&(eocd as u64).to_le_bytes());
        locator[16..20].copy_from_slice(&1u32.to_le_bytes());
        let mut eocd_mut = bytes[eocd..].to_vec();
        eocd_mut[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
        eocd_mut[12..16].copy_from_slice(&u32::MAX.to_le_bytes());
        eocd_mut[16..20].copy_from_slice(&u32::MAX.to_le_bytes());
        let mut out = bytes[..eocd].to_vec();
        out.extend_from_slice(&record);
        out.extend_from_slice(&locator);
        out.extend_from_slice(&eocd_mut);
        out
    }

    fn eocd_only(entries_16: u16, cd_size_32: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 22];
        bytes[0..4].copy_from_slice(b"PK\x05\x06");
        bytes[10..12].copy_from_slice(&entries_16.to_le_bytes());
        bytes[12..16].copy_from_slice(&cd_size_32.to_le_bytes());
        bytes
    }

    #[test]
    fn zip64_with_ffff_sentinel_and_small_entry_count_extracts_cleanly() {
        let dir = fresh_dir("zip64_small");
        let plain_path = dir.join("plain.zip");
        write_test_zip(&plain_path, &[("a.txt", b"aaaa"), ("b.txt", b"bbbb")], &[]);
        let patched = zip64_patched(&fs::read(&plain_path).expect("read zip"), 2);
        let zip_path = dir.join("bundle64.zip");
        fs::write(&zip_path, &patched).expect("write patched zip");

        let mut precheck_file = File::open(&zip_path).expect("open patched");
        assert!(
            precheck_zip_eocd(&mut precheck_file, 10, MAX_LOCAL_ZIP_CD_BYTES).is_ok(),
            "0xFFFF sentinel with a valid ZIP64 locator/record and small real count must pass"
        );
        assert!(
            extract_archive_with_limits(
                &zip_path,
                ExtractLimits {
                    max_entries: 10,
                    max_total_bytes: 1024,
                },
                None,
            )
            .expect("extract patched zip64")
            .extracted
        );
        let root = dir.join("bundle64");
        assert_eq!(fs::read(root.join("a.txt")).expect("a.txt"), b"aaaa");
        assert_eq!(fs::read(root.join("b.txt")).expect("b.txt"), b"bbbb");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip64_with_entry_count_over_limit_is_rejected_by_precheck() {
        let dir = fresh_dir("zip64_over");
        let plain_path = dir.join("plain.zip");
        write_test_zip(&plain_path, &[("a.txt", b"aaaa")], &[]);
        let patched = zip64_patched(&fs::read(&plain_path).expect("read zip"), 100);
        let zip_path = dir.join("over.zip");
        fs::write(&zip_path, &patched).expect("write patched zip");

        let err = extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 10,
                max_total_bytes: 1024,
            },
            None,
        )
        .expect_err("real ZIP64 count above the cap must be rejected by the precheck");
        assert!(err.contains("100 entries"), "unexpected error: {err}");
        let mut precheck_file = File::open(&zip_path).expect("open patched");
        assert!(
            precheck_zip_eocd(&mut precheck_file, 10, MAX_LOCAL_ZIP_CD_BYTES).is_err(),
            "real ZIP64 count 100 must fail the precheck at limit 10"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_with_oversized_central_directory_is_rejected_by_precheck() {
        let dir = fresh_dir("zip_precheck_cd");
        // Declared count 1, but a 64 MiB central directory (cap is 32 MiB).
        let oversized_cd = dir.join("oversized.zip");
        fs::write(&oversized_cd, eocd_only(1, 64 * 1024 * 1024)).expect("write crafted");
        let mut file = File::open(&oversized_cd).expect("open crafted");
        let err = precheck_zip_eocd(&mut file, 10, MAX_LOCAL_ZIP_CD_BYTES)
            .expect_err("cd_size above the cap must be rejected before ZipArchive::new");
        assert!(err.contains("central directory"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip64_sentinel_without_locator_is_rejected_without_panicking() {
        let dir = fresh_dir("zip_precheck_bare");
        // 0xFFFF sentinel with no ZIP64 locator in front of the EOCD.
        let bare_sentinel = dir.join("bare.zip");
        fs::write(&bare_sentinel, eocd_only(u16::MAX, 0)).expect("write sentinel");
        let mut file = File::open(&bare_sentinel).expect("open sentinel");
        let err = precheck_zip_eocd(&mut file, 10, MAX_LOCAL_ZIP_CD_BYTES)
            .expect_err("bare sentinel without locator must be rejected cleanly");
        assert!(err.contains("ZIP64 locator"), "unexpected error: {err}");
        let _ = fs::remove_dir_all(&dir);
    }

    // A folder that merely carries the staging suffix may be the user's own:
    // extraction stages under a fresh exclusive name and must never
    // recursively delete the pre-existing folder.
    #[test]
    fn a_preexisting_staging_named_folder_is_never_deleted() {
        let dir = fresh_dir("archive_staging");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(&zip_path, &[("inner.txt", b"complete payload")], &[]);
        let user_folder = dir.join("bundle.leanget-extracting");
        fs::create_dir_all(&user_folder).expect("user folder");
        fs::write(user_folder.join("inner.txt"), b"user data").expect("user file");

        let outcome = extract_archive_safely(&zip_path, None).expect("extract");
        assert!(outcome.extracted);
        assert_eq!(outcome.skipped_entries, 0);
        assert_eq!(
            fs::read(dir.join("bundle").join("inner.txt")).expect("clean file"),
            b"complete payload"
        );
        assert_eq!(
            fs::read(user_folder.join("inner.txt")).expect("user file survives"),
            b"user data",
            "a pre-existing staging-named folder is not ours to delete"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn skipped_entries_are_counted_instead_of_reported_as_complete() {
        let dir = fresh_dir("archive_skipped");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(
            &zip_path,
            &[("a.txt", b"aaaa"), ("../escape.txt", b"nope")],
            &[("link.txt", "a.txt")],
        );
        let outcome = extract_archive_safely(&zip_path, None).expect("extract");
        assert!(outcome.extracted);
        assert_eq!(
            outcome.skipped_entries, 2,
            "symlink + traversal entries must be counted as skipped"
        );
        assert!(dir.join("bundle").join("a.txt").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn multi_member_gzip_tar_extracts_every_member() {
        // One TAR stream split across two gzip members: a plain GzDecoder
        // stops after the first member and silently drops the rest.
        let dir = fresh_dir("archive_multi_gz");
        let archive_path = dir.join("bundle.tar.gz");
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            for (name, data) in [("first.txt", &b"one"[..]), ("second.txt", &b"two"[..])] {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_cksum();
                builder
                    .append_data(&mut header, name, data)
                    .expect("append");
            }
            builder.finish().expect("finish tar");
        }
        let gzip_member = |chunk: &[u8]| {
            let mut gz = Vec::new();
            let mut enc = flate2::write::GzEncoder::new(&mut gz, flate2::Compression::default());
            use std::io::Write as _;
            enc.write_all(chunk).expect("gzip write");
            enc.finish().expect("gzip finish");
            gz
        };
        let split = tar_bytes.len() / 2;
        let mut bytes = gzip_member(&tar_bytes[..split]);
        bytes.extend(gzip_member(&tar_bytes[split..]));
        fs::write(&archive_path, bytes).expect("write archive");

        let outcome = extract_archive_safely(&archive_path, None).expect("extract");
        assert!(outcome.extracted);
        assert_eq!(outcome.skipped_entries, 0);
        assert_eq!(
            fs::read(dir.join("bundle").join("first.txt")).expect("first"),
            b"one"
        );
        assert_eq!(
            fs::read(dir.join("bundle").join("second.txt")).expect("second"),
            b"two",
            "the second gzip member must not be silently dropped"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_failed_extraction_leaves_neither_a_staging_nor_a_destination_folder() {
        let dir = fresh_dir("archive_staging_err");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(&zip_path, &[("a.txt", b"aaaa")], &[]);

        let failed = extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 10,
                max_total_bytes: 2,
            },
            None,
        );
        assert!(failed.is_err(), "size cap must reject the archive");
        assert!(!dir.join("bundle").exists(), "no partial destination");
        assert!(
            !dir.join("bundle.leanget-extracting").exists(),
            "no staging folder"
        );
        let leftovers: Vec<_> = fs::read_dir(&dir)
            .expect("read dir")
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .contains(".leanget-extracting")
            })
            .collect();
        assert!(leftovers.is_empty(), "no staging leftovers: {leftovers:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tar_extraction_enforces_the_size_limit() {
        let dir = fresh_dir("tar_limits");
        let mut builder = tar::Builder::new(Vec::new());
        let data = b"0123456789";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.txt", &data[..])
            .expect("append");
        let bytes = builder.into_inner().expect("finish tar");

        let dest = dir.join("out");
        fs::create_dir_all(&dest).expect("mkdir");
        assert!(
            extract_tar_reader(
                &bytes[..],
                &dest,
                ExtractLimits {
                    max_entries: 10,
                    max_total_bytes: 5,
                },
                None,
                &AtomicBool::new(false),
            )
            .is_err(),
            "size cap must reject the oversized tar entry"
        );

        let _ = fs::remove_dir_all(&dest);
        fs::create_dir_all(&dest).expect("mkdir");
        assert!(
            extract_tar_reader(
                &bytes[..],
                &dest,
                ExtractLimits {
                    max_entries: 10,
                    max_total_bytes: 1024,
                },
                None,
                &AtomicBool::new(false),
            )
            .is_ok(),
            "control extraction succeeds"
        );
        assert_eq!(fs::read(dest.join("big.txt")).expect("read"), data.to_vec());
        let _ = fs::remove_dir_all(&dir);
    }

    // P3: an over-budget chunk is rejected without writing the excess — only the
    // in-budget prefix lands, and a rejected entry consumes no budget.
    #[test]
    fn bounded_copy_rejects_an_over_budget_chunk_without_writing_it() {
        let data = b"0123456789";
        let mut remaining = 5u64;
        let mut written: Vec<u8> = Vec::new();
        let err = copy_entry_bounded(
            &data[..],
            &mut written,
            &mut remaining,
            "big.txt",
            &AtomicBool::new(false),
            &mut Vec::new(),
        )
        .expect_err("over-budget entry must be rejected");
        assert!(err.contains("exceeds the extraction size limit"), "{err}");
        assert_eq!(written, b"01234", "only the in-budget prefix may land");
        assert_eq!(remaining, 5, "a rejected entry must not consume budget");

        let mut remaining = 10u64;
        let mut written: Vec<u8> = Vec::new();
        copy_entry_bounded(
            &data[..],
            &mut written,
            &mut remaining,
            "big.txt",
            &AtomicBool::new(false),
            &mut Vec::new(),
        )
        .expect("in-budget copy");
        assert_eq!(written, data);
        assert_eq!(remaining, 0);
    }

    // P3: the tar loop polls the cancel flag per entry, so a preset cancel aborts
    // before the entry file is even created (dir/link/skip-only tars included).
    #[test]
    fn tar_cancellation_aborts_before_creating_the_entry_file() {
        let dir = fresh_dir("tar_cancel_early");
        let mut builder = tar::Builder::new(Vec::new());
        let data = b"0123456789";
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, "big.txt", &data[..])
            .expect("append");
        let bytes = builder.into_inner().expect("finish tar");

        let dest = dir.join("out");
        fs::create_dir_all(&dest).expect("mkdir");
        let err = extract_tar_reader(
            &bytes[..],
            &dest,
            ExtractLimits {
                max_entries: 10,
                max_total_bytes: 1024,
            },
            None,
            &AtomicBool::new(true),
        )
        .expect_err("preset cancel flag must abort the tar loop");
        assert!(err.contains("cancelled"), "{err}");
        assert!(
            !dest.join("big.txt").exists(),
            "no entry file may be created once cancelled"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // P2 junction TOCTOU: a junction planted below the destination root is refused by
    // the ancestor re-check, and a handle created through a junction (bypassing the
    // check) fails the final-path verification and is deleted through its handle.
    #[cfg(windows)]
    #[test]
    fn extracted_file_creation_refuses_a_planted_junction() {
        let dir = fresh_dir("archive_junction");
        let victim = dir.join("victim");
        fs::create_dir_all(&victim).expect("victim dir");
        let root = dir.join("root");
        fs::create_dir_all(&root).expect("root dir");
        std::os::windows::fs::symlink_dir(&victim, root.join("link")).expect("plant junction");

        let refused = create_extracted_file(&root.join("link").join("evil.txt"), &root, None);
        assert!(refused.is_err(), "junction target must be refused");
        assert!(
            !victim.join("evil.txt").exists(),
            "nothing may be written through the junction"
        );

        // Bypass the ancestor check the way a swap between check and create would:
        // the created handle's final path resolves outside the root, so verification
        // fails and the just-created file is deleted through its handle.
        let escaped = create_new_delete_capable(&root.join("link").join("escaped.txt"))
            .expect("create through junction");
        assert!(!verify_handle_inside_root(&escaped, &root));
        assert!(delete_file_via_handle(&escaped));
        drop(escaped);
        assert!(
            !victim.join("escaped.txt").exists(),
            "the escaped file must be deleted through its handle"
        );

        // Control: a regular file below the root verifies inside it.
        let (inside, _) = create_extracted_file(&root.join("ok.txt"), &root, None).expect("create");
        assert!(verify_handle_inside_root(&inside, &root));

        let _ = fs::remove_dir_all(&dir);
    }

    // LG-027: extracted files are created exclusively. A pre-existing target (planted file
    // or symlink) must fail closed instead of being truncated/followed.
    #[test]
    fn create_extracted_file_refuses_an_existing_target() {
        let dir = fresh_dir("archive_create_new");
        let target = dir.join("victim.txt");
        fs::write(&target, b"user data").expect("seed");

        let result = create_extracted_file(&target, &dir, None);
        assert!(result.is_err(), "existing target must be refused");
        assert_eq!(
            fs::read(&target).expect("user file"),
            b"user data",
            "the existing file must stay untouched"
        );

        let fresh = dir.join("fresh.txt");
        assert!(create_extracted_file(&fresh, &dir, None).is_ok());
        assert!(fresh.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    // LG-011: a cancelled extraction fails and publishes nothing (staging is removed).
    #[test]
    fn cancelled_extraction_publishes_nothing() {
        let dir = fresh_dir("archive_cancel");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(&zip_path, &[("a.txt", b"hi")], &[]);

        let cancelled = AtomicBool::new(true);
        let err = extract_archive_safely_cancellable(&zip_path, None, &cancelled)
            .expect_err("preset cancel flag must abort extraction");
        assert!(err.contains("cancelled"), "{err}");
        assert!(
            !dir.join("bundle").exists(),
            "no published folder may remain"
        );

        let _ = fs::remove_dir_all(&dir);
    }

    fn zone_stream(path: &Path) -> Option<String> {
        let mut ads = path.as_os_str().to_os_string();
        ads.push(":Zone.Identifier");
        fs::read_to_string(PathBuf::from(ads)).ok()
    }

    // Security regression: files extracted from a downloaded archive must carry the archive's
    // Mark-of-the-Web, otherwise an `.exe` inside a ZIP runs without a SmartScreen prompt.
    #[test]
    fn extracted_files_inherit_mark_of_the_web() {
        let dir = fresh_dir("archive_motw");
        let zip_path = dir.join("tools.zip");
        write_test_zip(
            &zip_path,
            &[("setup.exe", b"MZ"), ("doc/readme.txt", b"hi")],
            &[],
        );
        let zone = ZoneMark {
            referrer: Some("https://example.com/page".to_string()),
            host_url: Some("https://example.com/tools.zip".to_string()),
        };

        assert!(
            extract_archive_safely(&zip_path, Some(&zone))
                .expect("extract")
                .extracted
        );
        for rel in ["setup.exe", r"doc\readme.txt"] {
            let stream = zone_stream(&dir.join("tools").join(rel)).expect("zone stream written");
            assert!(stream.contains("ZoneId=3"), "{rel}: {stream}");
            // HostUrl is origin-only: URL paths can carry per-download tokens that
            // must not be persisted into the Mark-of-the-Web stream.
            assert!(
                stream.contains("HostUrl=https://example.com\r\n"),
                "{rel}: {stream}"
            );
        }

        // Control: without a zone (MOTW disabled in settings) nothing is written.
        let plain = dir.join("plain.zip");
        write_test_zip(&plain, &[("a.txt", b"a")], &[]);
        assert!(
            extract_archive_safely(&plain, None)
                .expect("extract plain")
                .extracted
        );
        assert_eq!(zone_stream(&dir.join("plain").join("a.txt")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    // Security regression: extraction must not write into an existing folder of the same name
    // and silently replace the user's files there.
    #[test]
    fn extraction_never_overwrites_an_existing_folder() {
        let dir = fresh_dir("archive_no_overwrite");
        let existing = dir.join("photos");
        fs::create_dir_all(&existing).expect("mkdir");
        fs::write(existing.join("a.txt"), b"user data").expect("seed");
        let zip_path = dir.join("photos.zip");
        write_test_zip(&zip_path, &[("a.txt", b"from archive")], &[]);

        assert!(
            extract_archive_safely(&zip_path, None)
                .expect("extract")
                .extracted
        );
        assert_eq!(
            fs::read(existing.join("a.txt")).expect("user file"),
            b"user data"
        );
        assert_eq!(
            fs::read(dir.join("photos (1)").join("a.txt")).expect("extracted copy"),
            b"from archive"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // R-01: two entries that sanitize to the same Windows name must not overwrite each other.
    // A single-letter colon name (`a:b`) is a Windows drive prefix and is rejected before
    // sanitizing, so a two-letter colon name exercises the `:` -> `_` collision instead.
    #[test]
    fn colliding_sanitized_entry_names_land_under_distinct_targets() {
        let dir = fresh_dir("archive_name_collision");
        let zip_path = dir.join("collide.zip");
        write_test_zip(
            &zip_path,
            &[
                ("CON", b"device-con"),
                ("_CON", b"device-underscore"),
                ("ab:cd", b"colon"),
                ("ab_cd", b"underscore"),
            ],
            &[],
        );

        assert!(
            extract_archive_safely(&zip_path, None)
                .expect("extract")
                .extracted
        );
        let root = dir.join("collide");
        assert_eq!(
            fs::read(root.join("_CON")).expect("CON target"),
            b"device-con"
        );
        assert_eq!(
            fs::read(root.join("_CON (1)")).expect("_CON target"),
            b"device-underscore"
        );
        assert_eq!(
            fs::read(root.join("ab_cd")).expect("colon target"),
            b"colon"
        );
        assert_eq!(
            fs::read(root.join("ab_cd (1)")).expect("underscore target"),
            b"underscore"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // R-04: archive extension stripping must be case-insensitive for every supported format.
    #[test]
    fn archive_dest_root_strips_supported_extensions_case_insensitively() {
        let dir = fresh_dir("archive_root_case");
        for (name, expected) in [
            ("bundle.zip", "bundle"),
            ("bundle.ZIP", "bundle"),
            ("bundle.tar.gz", "bundle"),
            ("bundle.TAR.GZ", "bundle"),
            ("bundle.Tar.Gz", "bundle"),
            ("bundle.tgz", "bundle"),
            ("bundle.TGZ", "bundle"),
            ("bundle.tar", "bundle"),
            ("bundle", "bundle"),
            ("bundle.txt", "bundle"),
        ] {
            let root = archive_dest_root(&dir.join(name)).expect("free root");
            assert_eq!(
                root.file_name().and_then(|n| n.to_str()),
                Some(expected),
                "name {name:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_dir_fails_closed_when_all_candidates_exist() {
        let dir = fresh_dir("unique_dir_exhaust");
        fs::create_dir_all(dir.join("bundle")).expect("base");
        fs::create_dir_all(dir.join("bundle (1)")).expect("first");
        fs::create_dir_all(dir.join("bundle (2)")).expect("second");
        let err = unique_dir_with_limit(&dir, "bundle", 3)
            .expect_err("exhausted candidates must fail closed");
        assert!(err.contains("no free extraction folder"), "{err}");
        assert_eq!(
            unique_dir_with_limit(&dir, "bundle", 4).expect("next free"),
            dir.join("bundle (3)")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn unique_names_treat_broken_symlinks_as_taken() {
        // `exists()` reports a broken symlink as absent; handing its name
        // out as free would let extraction write through/replace the link.
        let dir = fresh_dir("unique_broken_link");
        let missing = dir.join("no-such-target");
        let plant = |link: &Path| {
            #[cfg(unix)]
            std::os::unix::fs::symlink(&missing, link).expect("plant broken symlink");
            #[cfg(windows)]
            std::os::windows::fs::symlink_file(&missing, link).expect("plant broken symlink");
        };
        plant(&dir.join("bundle"));
        plant(&dir.join("bundle (1)"));
        assert_eq!(
            unique_dir(&dir, "bundle").expect("free dir"),
            dir.join("bundle (2)")
        );

        plant(&dir.join("a.txt"));
        plant(&dir.join("a (1).txt"));
        assert_eq!(
            unique_extracted_target(&dir.join("a.txt")).expect("free target"),
            dir.join("a (2).txt")
        );
        // Control: a genuinely free name is returned unchanged.
        assert_eq!(
            unique_extracted_target(&dir.join("free.txt")).expect("free target"),
            dir.join("free.txt")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    // RB-38: deterministic mutation harness over the archive extraction parsers. A fixed-seed
    // xorshift mutates valid ZIP and TAR seeds and requires that extraction always returns
    // (Ok or Err) without panicking and without publishing outside its own folder.
    #[test]
    fn extraction_survives_mutated_zip_and_tar_corpus() {
        struct Rng(u64);
        impl Rng {
            fn below(&mut self, n: usize) -> usize {
                let mut x = self.0;
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                self.0 = x;
                (x % n.max(1) as u64) as usize
            }
            fn byte(&mut self) -> u8 {
                self.below(256) as u8
            }
        }
        fn mutate(rng: &mut Rng, seed: &[u8]) -> Vec<u8> {
            let mut out = seed.to_vec();
            if out.is_empty() {
                out.push(rng.byte());
            }
            let steps = 1 + rng.below(6);
            for _ in 0..steps {
                match rng.below(5) {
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
                    _ if out.len() > 1 => {
                        let i = rng.below(out.len());
                        let j = rng.below(out.len());
                        out.swap(i, j);
                    }
                    _ => {}
                }
                if out.len() > 4096 {
                    out.truncate(4096);
                }
            }
            out
        }

        let base = fresh_dir("archive_fuzz");
        let seed_zip_path = base.join("seed.zip");
        write_test_zip(
            &seed_zip_path,
            &[("a.txt", b"hello"), ("sub/b.bin", b"payload")],
            &[],
        );
        let zip_seed = fs::read(&seed_zip_path).expect("zip seed");
        let mut tar_seed = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_seed);
            let data = b"hello tar";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_cksum();
            builder
                .append_data(&mut header, "sub/hello.txt", &data[..])
                .expect("append");
            builder.finish().expect("finish");
        }

        let limits = ExtractLimits {
            max_entries: 8,
            max_total_bytes: 4096,
        };
        let mut rng = Rng(0x38A2_C4E5_1234_5679);
        for i in 0..60usize {
            let work = base.join(format!("it_{i}"));
            fs::create_dir_all(&work).expect("work dir");
            let zip_bytes = mutate(&mut rng, &zip_seed);
            let zip_path = work.join("mutant.zip");
            fs::write(&zip_path, &zip_bytes).expect("write mutant zip");
            let _ = extract_archive_with_limits(&zip_path, limits, None);

            let tar_bytes = mutate(&mut rng, &tar_seed);
            let dest = work.join("tar_dest");
            fs::create_dir_all(&dest).expect("dest");
            let _ =
                extract_tar_reader(&tar_bytes[..], &dest, limits, None, &AtomicBool::new(false));

            let _ = fs::remove_dir_all(&work);
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn apply_motw_with_retry_retries_once_and_fails_closed_on_executables() {
        let mut attempts = 0usize;
        let res = apply_motw_with_retry(Path::new("notes.txt"), "notes.txt", || {
            attempts += 1;
            if attempts == 1 {
                Err("transient lock".to_string())
            } else {
                Ok(())
            }
        });
        assert_eq!(res, Ok(true));
        assert_eq!(attempts, 2);

        let mut exe_attempts = 0usize;
        let err = apply_motw_with_retry(Path::new("setup.exe"), "setup.exe", || {
            exe_attempts += 1;
            Err("ads unsupported".to_string())
        })
        .expect_err("executable must fail closed when MOTW fails");
        assert_eq!(exe_attempts, 2);
        assert!(err.contains("Mark-of-the-Web"), "unexpected error: {err}");

        let mut txt_attempts = 0usize;
        let res = apply_motw_with_retry(Path::new("readme.txt"), "readme.txt", || {
            txt_attempts += 1;
            Err("ads unsupported".to_string())
        });
        assert_eq!(res, Ok(false), "best-effort skip is reported, not hidden");
        assert_eq!(txt_attempts, 2);
    }

    #[test]
    fn motw_fails_closed_on_active_content_and_containers() {
        // Browser/Office active content and containers rely on the mark
        // for SmartScreen / Protected View / nested-payload propagation,
        // so a persistent MOTW failure must fail closed like executables.
        for name in [
            "page.html",
            "page.htm",
            "page.xhtml",
            "page.mhtml",
            "image.svg",
            "letter.docx",
            "sheet.xlsx",
            "slides.pptx",
            "legacy.doc",
            "legacy.xls",
            "legacy.ppt",
            "notes.rtf",
            "doc.odt",
            "bundle.zip",
            "bundle.cab",
            "bundle.7z",
            "setup.appinstaller",
            "PAGE.HTML",
            ".html",
        ] {
            assert!(
                motw_fail_closed_extension(Path::new(name)),
                "{name} must fail closed without Mark-of-the-Web"
            );
        }
        // The retry wrapper turns that classification into a hard error
        // (one representative per family; each call sleeps out the retry).
        for name in ["page.html", "letter.docx", "bundle.zip"] {
            let res =
                apply_motw_with_retry(Path::new(name), name, || Err("ads unsupported".to_string()));
            assert!(res.is_err(), "{name} MOTW failure must be fatal");
        }
        // Control: plain data stays best-effort (non-NTFS targets).
        for name in ["readme.txt", "image.png", "data.json", "song.mp3", "noext"] {
            assert!(
                !motw_fail_closed_extension(Path::new(name)),
                "{name} must stay best-effort"
            );
        }
    }

    #[test]
    fn motw_failure_is_best_effort_only_when_ads_impossible() {
        // FAT32/exFAT volume: even fail-closed extensions proceed (logged).
        for name in ["setup.exe", "page.html", "letter.docx", "bundle.zip"] {
            assert!(!motw_failure_is_fatal(Path::new(name), true), "{name}");
            assert!(motw_failure_is_fatal(Path::new(name), false), "{name}");
        }
        // Plain data never fails closed, on any volume.
        assert!(!motw_failure_is_fatal(Path::new("readme.txt"), false));
        assert!(!motw_failure_is_fatal(Path::new("readme.txt"), true));
    }

    #[test]
    fn expansion_ratio_and_per_entry_cap_are_enforced() {
        assert!(entry_expansion_plausible(1024, Some(10)));
        assert!(!entry_expansion_plausible(MAX_ENTRY_BYTES + 1, None));
        // 100 MiB from 100 KiB is a zip bomb shape.
        assert!(!entry_expansion_plausible(
            100 * 1024 * 1024,
            Some(100 * 1024)
        ));
        assert!(entry_expansion_plausible(
            100 * 1024 * 1024,
            Some(10 * 1024 * 1024)
        ));
    }

    #[test]
    fn archive_dest_root_sanitizes_reserved_and_empty_stems() {
        let dir = fresh_dir("dest_root_stem");
        let con = archive_dest_root(&dir.join("CON.zip")).expect("con root");
        assert_eq!(con.file_name().unwrap().to_string_lossy(), "_CON");
        let empty = archive_dest_root(&dir.join(".zip")).expect("empty root");
        assert_eq!(empty.file_name().unwrap().to_string_lossy(), "extracted");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn empty_archive_is_an_error_not_an_empty_publish() {
        let dir = fresh_dir("empty_archive");
        let zip_path = dir.join("empty.zip");
        write_test_zip(&zip_path, &[], &[]);
        let handle = File::open(&zip_path).expect("open");
        let result = extract_archive_safely_cancellable_from_file(
            &zip_path,
            handle,
            None,
            &AtomicBool::new(false),
        );
        assert!(result.is_err(), "empty archive must fail: {result:?}");
        assert!(!dir.join("empty").exists(), "no empty folder published");
        assert!(zip_path.exists(), "original kept");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn eocd_precheck_fails_closed_without_a_real_eocd() {
        let dir = fresh_dir("eocd_closed");
        for (name, bytes) in [
            ("tiny.zip", &b"PK"[..]),
            (
                "garbage.zip",
                &b"not a zip archive at all, just text padding...."[..],
            ),
        ] {
            let path = dir.join(name);
            fs::write(&path, bytes).expect("write");
            let mut file = File::open(&path).expect("open");
            assert!(
                precheck_zip_eocd(&mut file, 1000, 1024 * 1024).is_err(),
                "{name} must fail closed"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn remove_staging_dir_keeps_a_foreign_folder() {
        let dir = fresh_dir("staging_identity");
        let staging = dir.join("staging");
        fs::create_dir_all(&staging).expect("staging");
        fs::write(staging.join("keep.txt"), b"foreign").expect("keep");
        // Identity of a different folder: removal must refuse.
        let other = dir.join("other");
        fs::create_dir_all(&other).expect("other");
        let foreign_identity = crate::io::atomic_fs::path_identity_no_reparse(&other);
        remove_staging_dir(&staging, foreign_identity);
        assert!(staging.join("keep.txt").exists(), "foreign folder deleted");
        // Matching identity removes recursively.
        let own_identity = crate::io::atomic_fs::path_identity_no_reparse(&staging);
        remove_staging_dir(&staging, own_identity);
        assert!(!staging.exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn eocd_mutations_never_panic() {
        // Parser-fuzz invariant: mutated EOCD tails error or pass the
        // precheck, never panic.
        let dir = fresh_dir("eocd_fuzz");
        let zip_path = dir.join("seed.zip");
        write_test_zip(&zip_path, &[("a.txt", b"hello")], &[]);
        let seed = fs::read(&zip_path).expect("seed bytes");
        let mut state = 0x9e37_79b9u32;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state
        };
        for i in 0..200 {
            let mut mutated = seed.clone();
            for _ in 0..(next() % 8 + 1) {
                let pos = (next() as usize) % mutated.len();
                mutated[pos] = (next() % 256) as u8;
            }
            let path = dir.join(format!("mut{i}.zip"));
            fs::write(&path, &mutated).expect("write mutant");
            if let Ok(mut file) = File::open(&path) {
                let _ = precheck_zip_eocd(&mut file, 1000, 1024 * 1024);
            }
            let _ = fs::remove_file(&path);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn tar_stream_budget_bounds_skipped_and_pax_bytes() {
        // Tiny compressed archive: ratio cap with the 10 MiB floor plus
        // header overhead, far below the 16 GiB written-bytes budget, so
        // a crafted PAX record or skipped-entry payload cannot force
        // unbounded decompression/RAM use.
        let budget = tar_stream_budget(DEFAULT_EXTRACT_LIMITS, Some(1024));
        assert_eq!(
            budget,
            10 * 1024 * 1024 + 1024 * 1024 + 50_000 * 2048,
            "tiny archive stream budget"
        );
        // Plain .tar (no compressed length): total budget + overhead.
        assert_eq!(
            tar_stream_budget(DEFAULT_EXTRACT_LIMITS, None),
            DEFAULT_EXTRACT_LIMITS.max_total_bytes + 50_000 * 2048
        );
        // The reader errors once the budget is exceeded instead of
        // reporting a clean EOF, and honours cancellation per read.
        let cancelled = AtomicBool::new(false);
        let mut reader = BoundedTarReader {
            inner: std::io::Cursor::new(vec![7u8; 100]),
            remaining: 10,
            cancelled: &cancelled,
        };
        let mut buf = [0u8; 64];
        assert_eq!(reader.read(&mut buf).expect("in-budget read"), 10);
        assert!(reader.read(&mut buf).is_err(), "over-budget read must fail");
        cancelled.store(true, Ordering::Relaxed);
        let mut reader = BoundedTarReader {
            inner: std::io::Cursor::new(vec![7u8; 100]),
            remaining: 100,
            cancelled: &cancelled,
        };
        assert!(reader.read(&mut buf).is_err(), "cancelled read must fail");
    }

    #[test]
    fn tar_gz_skipped_entry_payload_counts_against_stream_budget() {
        // A skipped (symlink) entry with a large payload: the tar crate
        // decompresses it while seeking to the next entry. With a small
        // compressed length the stream budget must abort extraction
        // instead of decompressing without bound.
        let dir = fresh_dir("tar_gz_skip_budget");
        let dest = dir.join("out");
        fs::create_dir_all(&dest).expect("dest");
        let mut tar_bytes = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut tar_bytes);
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(4 * 1024 * 1024);
            header.set_cksum();
            builder
                .append_data(&mut header, "link", &vec![0u8; 4 * 1024 * 1024][..])
                .expect("append symlink entry");
            builder.finish().expect("finish tar");
        }
        let limits = ExtractLimits {
            max_entries: 10,
            max_total_bytes: 1024 * 1024,
        };
        let cancelled = AtomicBool::new(false);
        let err = extract_tar_reader_counted(
            std::io::Cursor::new(tar_bytes),
            &dest,
            limits,
            None,
            &cancelled,
            Some(1024),
        )
        .expect_err("skipped payload beyond the stream budget must abort");
        assert!(
            err.contains("decompressed stream exceeds"),
            "unexpected error: {err}"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}

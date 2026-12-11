//! Bounded, traversal-safe archive extraction for `.zip` / `.tar.gz` / `.tar`.

use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};
use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};

use flate2::read::GzDecoder;
use tar::Archive;

use crate::core::filename::sanitize_windows_filename;
use crate::io::atomic_fs::write_zone_identifier;

/// Mark-of-the-Web origin copied onto every extracted file. Without it, an `.exe`, script or
/// Office file inside a downloaded archive would lose the SmartScreen / Protected View warning
/// that the archive itself carries (the same propagation Windows Explorer performs).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ZoneMark {
    pub referrer: Option<String>,
    pub host_url: Option<String>,
}

impl ZoneMark {
    pub(in crate::core) fn apply(&self, path: &Path) -> Result<(), String> {
        write_zone_identifier(path, self.referrer.as_deref(), self.host_url.as_deref())
    }
}

/// Creates `path` for an extracted entry and marks it before any byte is written, so a file
/// left behind by a failed extraction is still marked. The file is created exclusively
/// (`create_new`, LG-027): a pre-existing target — planted file or symlink — fails closed
/// instead of being truncated or followed. A Mark-of-the-Web failure is logged, not fatal:
/// non-NTFS targets cannot carry ADS at all.
fn create_extracted_file(path: &Path, zone: Option<&ZoneMark>) -> Result<File, String> {
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(|err| {
            if err.kind() == std::io::ErrorKind::AlreadyExists {
                format!(
                    "extraction target already exists (refusing to overwrite): {}",
                    path.display()
                )
            } else {
                err.to_string()
            }
        })?;
    if let Some(zone) = zone
        && let Err(_err) = zone.apply(path)
    {
        // One retry: a transient AV/indexer lock on the fresh file is the
        // usual cause. Executable-looking entries fail closed instead of
        // landing unmarked; other files keep the logged best-effort path
        // (non-NTFS targets can never carry the stream).
        std::thread::sleep(std::time::Duration::from_millis(100));
        if let Err(err) = zone.apply(path) {
            let executable = path
                .extension()
                .map(|e| e.to_string_lossy().to_ascii_lowercase())
                .is_some_and(|e| {
                    matches!(
                        e.as_str(),
                        "exe" | "msi" | "msix" | "appx" | "jar" | "inf" | "cpl" | "msc" | "bat" | "cmd" | "ps1" | "scr" | "com" | "pif" | "reg"
                            | "hta" | "js" | "vbs" | "jse" | "wsf" | "wsh" | "lnk" | "dll"
                            | "sys" | "ocx" | "drv"
                    )
                });
            if executable {
                return Err(format!(
                    "Mark-of-the-Web could not be applied to {}: {err}",
                    path.display()
                ));
            }
            crate::io::diag::note(&format!(
                "Mark-of-the-Web skipped for extracted file {}: {err}",
                path.display()
            ));
        }
    }
    Ok(file)
}

/// First of `<name>`, `<name> (1)`, `<name> (2)` ... below `parent` that does not exist yet, so
/// extraction never writes into (and overwrites files of) an existing folder.
pub(in crate::core) fn unique_dir(parent: &Path, name: &str) -> PathBuf {
    let first = parent.join(name);
    if !first.exists() {
        return first;
    }
    for idx in 1..10_000u32 {
        let next = parent.join(format!("{name} ({idx})"));
        if !next.exists() {
            return next;
        }
    }
    parent.join(format!("{name} ({})", std::process::id()))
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

pub(in crate::core) fn archive_dest_root(archive_path: &Path) -> PathBuf {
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
    unique_dir(
        archive_path.parent().unwrap_or_else(|| Path::new(".")),
        &stem,
    )
}

/// Returns `path`, or the first `name (n).ext` sibling that does not exist yet. Extraction uses
/// this before creating a file so two archive entries that sanitize to the same Windows name
/// (for example `CON` and `_CON`, or `a:b` and `a_b`) land under distinct targets instead of the
/// second silently overwriting the first.
fn unique_extracted_target(path: &Path) -> Option<PathBuf> {
    if !path.exists() {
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
        if !candidate.exists() {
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
    let clean = safe_relative_archive_path(rel)?;
    let mut out = dest_root.to_path_buf();
    let mut units = out.to_string_lossy().encode_utf16().count();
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
pub(in crate::core) fn copy_entry_bounded<R: std::io::Read, W: std::io::Write>(
    reader: R,
    writer: &mut W,
    remaining: &mut u64,
    entry_name: &str,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    // Manual chunked copy (instead of `io::copy`) so a cancel request is honoured between
    // chunks instead of only after the whole entry lands (LG-011).
    let mut limited = reader.take(remaining.saturating_add(1));
    let mut written: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancelled.load(Ordering::SeqCst) {
            return Err("extraction cancelled".to_string());
        }
        let n = limited.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        writer.write_all(&buf[..n]).map_err(|e| e.to_string())?;
        written = written.saturating_add(n as u64);
    }
    if written > *remaining {
        return Err(format!(
            "archive entry '{entry_name}' exceeds the extraction size limit"
        ));
    }
    *remaining -= written;
    Ok(())
}

pub(in crate::core) fn extract_tar_reader<R: std::io::Read>(
    reader: R,
    dest_root: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    let mut archive = Archive::new(reader);
    let entries = archive.entries().map_err(|e| e.to_string())?;
    let mut entry_count = 0usize;
    let mut remaining = limits.max_total_bytes;
    for entry_res in entries {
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
            continue;
        }
        let rel = entry
            .path()
            .map_err(|e| e.to_string())?
            .into_owned();
        let Some(out_path) = safe_archive_target(dest_root, &rel) else {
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
            let mut out_file = create_extracted_file(&target, zone)?;
            copy_entry_bounded(
                &mut entry,
                &mut out_file,
                &mut remaining,
                &rel.to_string_lossy(),
                cancelled,
            )?;
        }
    }
    Ok(())
}

/// Suffix of the staging folder extraction writes into before it is renamed to the final
/// destination.
const EXTRACT_STAGING_SUFFIX: &str = ".leanget-extracting";

/// The staging folder for `dest_root`. A quit or crash during extraction leaves only this folder,
/// never a half-filled user-visible one.
fn extract_staging_root(dest_root: &Path) -> PathBuf {
    let name = dest_root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "extracted".to_string());
    dest_root.with_file_name(format!("{name}{EXTRACT_STAGING_SUFFIX}"))
}

/// Extracts `.zip`, `.tar.gz`, `.tgz`, or `.tar` into `<stem>/`, rejecting traversal or link
/// entries and enforcing [`DEFAULT_EXTRACT_LIMITS`].
/// `zone`, when set, is written as Mark-of-the-Web onto every extracted file.
#[cfg(test)]
pub(in crate::core) fn extract_archive_safely(
    archive_path: &Path,
    zone: Option<&ZoneMark>,
) -> Result<bool, String> {
    extract_archive_with_limits(archive_path, DEFAULT_EXTRACT_LIMITS, zone)
}

/// Like [`extract_archive_safely`], but aborts with a "cancelled" error as soon as
/// `cancelled` is set (checked per entry and per copied chunk, LG-011). The staging
/// folder is removed on cancel exactly like on any other extraction failure, so no
/// half-extracted files are ever published.
pub(in crate::core) fn extract_archive_safely_cancellable(
    archive_path: &Path,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<bool, String> {
    extract_archive_with_limits_cancellable(
        archive_path,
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
) -> Result<bool, String> {
    extract_archive_with_limits_cancellable(archive_path, limits, zone, &AtomicBool::new(false))
}

/// Creates `path` (at-or-below the staging `root`) only if no existing
/// component between them is a symbolic link: a junction swapped in during
/// extraction must not redirect the writes that follow.
pub(crate) fn create_dir_all_checked(root: &Path, path: &Path) -> Result<(), String> {
    let mut current = path.to_path_buf();
    loop {
        if current == *root {
            break;
        }
        if current
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false)
        {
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

/// Removes the extraction staging directory without ever following a
/// swapped-in junction: a link at the staging name is unlinked itself.
fn remove_staging_dir(staging: &Path) {
    let is_link = staging
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false);
    if is_link {
        let _ = fs::remove_file(staging);
    } else {
        let _ = fs::remove_dir_all(staging);
    }
}

fn extract_archive_with_limits_cancellable(
    archive_path: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<bool, String> {
    if !is_supported_archive(archive_path) {
        return Ok(false);
    }

    let dest_root = archive_dest_root(archive_path);
    let staging = extract_staging_root(&dest_root);
    // Only this function creates the staging name, so a leftover folder means an extraction was
    // cut short (quit, crash, power loss). The next attempt starts clean instead of mixing with
    // half-written files.
    if staging.symlink_metadata().is_ok() {
        // A pre-planted junction at the staging name must not redirect the
        // delete (or the extraction writes below) through the link: remove
        // the link itself, never through it.
        let is_link = staging
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false);
        if is_link {
            fs::remove_file(&staging).map_err(|e| e.to_string())?;
        } else {
            fs::remove_dir_all(&staging).map_err(|e| e.to_string())?;
        }
    }
    if let Err(err) = extract_into(archive_path, &staging, limits, zone, cancelled) {
        remove_staging_dir(&staging);
        return Err(err);
    }
    // WHY: Defender or the indexer can briefly hold freshly extracted files, so publish with the
    // same transient-lock retry used for every other network-derived rename.
    if let Err(err) = crate::io::atomic_fs::rename_with_retry(&staging, &dest_root) {
        remove_staging_dir(&staging);
        return Err(err.to_string());
    }
    Ok(true)
}

fn extract_into(
    archive_path: &Path,
    dest_root: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
    cancelled: &AtomicBool,
) -> Result<(), String> {
    // Re-checked at entry (the caller checked before creating it): if the
    // staging path was swapped for a junction since, refuse to write through it.
    if dest_root
        .symlink_metadata()
        .map(|m| m.file_type().is_symlink())
        .unwrap_or(false)
    {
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
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        // Entry-count precheck from the EOCD record before the zip crate
        // parses the whole central directory into memory: a crafted local
        // zip with a huge CD is rejected by its declared count first.
        {
            use std::io::{Read, Seek, SeekFrom};
            let mut tail_file = File::open(archive_path).map_err(|e| e.to_string())?;
            let file_len = tail_file.metadata().map(|m| m.len()).unwrap_or(0);
            let tail_len = file_len.min(65_557);
            if tail_len >= 22 {
                let _ = tail_file.seek(SeekFrom::End(-(tail_len as i64)));
                let mut tail = vec![0u8; tail_len as usize];
                if tail_file.read_exact(&mut tail).is_ok() {
                    let mut pos = tail.len() - 22;
                    loop {
                        // A real EOCD ends exactly at EOF (22 + comment
                        // length); a signature planted mid-tail is not one.
                        let eocd_here = tail[pos..pos + 4] == [0x50, 0x4B, 0x05, 0x06]
                            && pos + 22
                                + usize::from(u16::from_le_bytes([
                                    tail[pos + 20],
                                    tail[pos + 21],
                                ]))
                                == tail.len();
                        if eocd_here {
                            let count = u16::from_le_bytes([tail[pos + 10], tail[pos + 11]]);
                            // 0xFFFF is the ZIP64 sentinel: the real count is
                            // ≥ 0xFFFF, above any in-limit archive (the cap is
                            // 50k) — reject here instead of letting the zip
                            // crate parse the whole crafted central directory.
                            if count == 0xFFFF {
                                return Err(format!(
                                    "archive has ZIP64-scale entry count; limit is {}",
                                    limits.max_entries
                                ));
                            }
                            if usize::from(count) > limits.max_entries {
                                return Err(format!(
                                    "archive has {count} entries; limit is {}",
                                    limits.max_entries
                                ));
                            }
                            break;
                        }
                        if pos == 0 {
                            break;
                        }
                        pos -= 1;
                    }
                }
            }
        }
        let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        if archive.len() > limits.max_entries {
            return Err(format!(
                "archive has {} entries; limit is {}",
                archive.len(),
                limits.max_entries
            ));
        }
        fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
        let mut remaining = limits.max_total_bytes;

        for idx in 0..archive.len() {
            if cancelled.load(Ordering::SeqCst) {
                return Err("extraction cancelled".to_string());
            }
            let mut entry = archive.by_index(idx).map_err(|e| e.to_string())?;
            if entry.is_symlink() {
                continue;
            }
            // zip 9's enclosed_name() rejects Windows-invalid components outright (device
            // names, ADS colons); safe_archive_target below sanitizes those instead of
            // dropping the entry, and rejects traversal/absolute paths itself — so feed it
            // the raw entry name and let our validation decide.
            let Ok(raw_name) = entry.name().map(|n| n.into_owned()) else {
                continue;
            };
            let Some(out_path) = safe_archive_target(dest_root, Path::new(&raw_name)) else {
                continue;
            };
            if entry.is_dir() {
                create_dir_all_checked(dest_root, &out_path)?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                create_dir_all_checked(dest_root, parent)?;
            }
            let target = unique_extracted_target(&out_path).ok_or_else(|| {
                format!(
                    "archive entry '{}' has no free target name",
                    raw_name
                )
            })?;
            let mut out_file = create_extracted_file(&target, zone)?;
            copy_entry_bounded(
                &mut entry,
                &mut out_file,
                &mut remaining,
                &raw_name,
                cancelled,
            )?;
        }
        return Ok(());
    }

    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
        extract_tar_reader(GzDecoder::new(file), dest_root, limits, zone, cancelled)?;
        return Ok(());
    }

    if lower.ends_with(".tar") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        fs::create_dir_all(dest_root).map_err(|e| e.to_string())?;
        extract_tar_reader(file, dest_root, limits, zone, cancelled)?;
        return Ok(());
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::*;
    use std::fs;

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

        assert!(extract_archive_safely(&archive_path, None).expect("extract"));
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

    #[test]
    fn zip_extraction_skips_links_sanitizes_names_and_enforces_limits() {
        let dir = fresh_dir("archive_limits");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(
            &zip_path,
            &[("a.txt", b"aaaa"), ("CON", b"device"), ("sub/NUL.txt", b"nul")],
            &[("link.txt", "a.txt")],
        );

        assert!(extract_archive_with_limits(
            &zip_path,
            ExtractLimits {
                max_entries: 10,
                max_total_bytes: 1024,
            },
            None,
        )
        .expect("control extraction"));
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

    // A quit or crash in the middle of an extraction must not leave a half-filled folder next to
    // the archive: the work happens in a staging folder that the next attempt discards.
    #[test]
    fn a_leftover_staging_folder_is_replaced_by_a_clean_extraction() {
        let dir = fresh_dir("archive_staging");
        let zip_path = dir.join("bundle.zip");
        write_test_zip(&zip_path, &[("inner.txt", b"complete payload")], &[]);
        let staging = dir.join("bundle.leanget-extracting");
        fs::create_dir_all(&staging).expect("stale staging");
        fs::write(staging.join("inner.txt"), b"half written").expect("stale file");

        assert!(extract_archive_safely(&zip_path, None).expect("extract"));
        assert_eq!(
            fs::read(dir.join("bundle").join("inner.txt")).expect("clean file"),
            b"complete payload"
        );
        assert!(!staging.exists(), "the staging folder must not survive");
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

    // LG-027: extracted files are created exclusively. A pre-existing target (planted file
    // or symlink) must fail closed instead of being truncated/followed.
    #[test]
    fn create_extracted_file_refuses_an_existing_target() {
        let dir = fresh_dir("archive_create_new");
        let target = dir.join("victim.txt");
        fs::write(&target, b"user data").expect("seed");

        let result = create_extracted_file(&target, None);
        assert!(result.is_err(), "existing target must be refused");
        assert_eq!(
            fs::read(&target).expect("user file"),
            b"user data",
            "the existing file must stay untouched"
        );

        let fresh = dir.join("fresh.txt");
        assert!(create_extracted_file(&fresh, None).is_ok());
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
        assert!(!dir.join("bundle").exists(), "no published folder may remain");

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
        write_test_zip(&zip_path, &[("setup.exe", b"MZ"), ("doc/readme.txt", b"hi")], &[]);
        let zone = ZoneMark {
            referrer: Some("https://example.com/page".to_string()),
            host_url: Some("https://example.com/tools.zip".to_string()),
        };

        assert!(extract_archive_safely(&zip_path, Some(&zone)).expect("extract"));
        for rel in ["setup.exe", r"doc\readme.txt"] {
            let stream = zone_stream(&dir.join("tools").join(rel)).expect("zone stream written");
            assert!(stream.contains("ZoneId=3"), "{rel}: {stream}");
            // HostUrl is origin-only: URL paths can carry per-download tokens that
            // must not be persisted into the Mark-of-the-Web stream.
            assert!(stream.contains("HostUrl=https://example.com\r\n"), "{rel}: {stream}");
        }

        // Control: without a zone (MOTW disabled in settings) nothing is written.
        let plain = dir.join("plain.zip");
        write_test_zip(&plain, &[("a.txt", b"a")], &[]);
        assert!(extract_archive_safely(&plain, None).expect("extract plain"));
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

        assert!(extract_archive_safely(&zip_path, None).expect("extract"));
        assert_eq!(fs::read(existing.join("a.txt")).expect("user file"), b"user data");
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

        assert!(extract_archive_safely(&zip_path, None).expect("extract"));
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
            let root = archive_dest_root(&dir.join(name));
            assert_eq!(
                root.file_name().and_then(|n| n.to_str()),
                Some(expected),
                "name {name:?}"
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }
}

//! Bounded, traversal-safe archive extraction for `.zip` / `.tar.gz` / `.tar`.

use std::fs::{self, File};
use std::path::{Component, Path, PathBuf};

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
    pub(in crate::core) fn apply(&self, path: &Path) {
        write_zone_identifier(path, self.referrer.as_deref(), self.host_url.as_deref());
    }
}

/// Creates `path` for an extracted entry and marks it before any byte is written, so a file
/// left behind by a failed extraction is still marked.
fn create_extracted_file(path: &Path, zone: Option<&ZoneMark>) -> Result<File, String> {
    let file = File::create(path).map_err(|e| e.to_string())?;
    if let Some(zone) = zone {
        zone.apply(path);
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
    let lower = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = if let Some(stripped) = lower
        .strip_suffix(".tar.gz")
        .or_else(|| lower.strip_suffix(".TAR.GZ"))
    {
        stripped.to_string()
    } else {
        archive_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "extracted".to_string())
    };
    unique_dir(archive_path.parent().unwrap_or_else(|| Path::new(".")), &stem)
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
pub(in crate::core) fn safe_archive_target(dest_root: &Path, rel: &Path) -> Option<PathBuf> {
    let clean = safe_relative_archive_path(rel)?;
    let mut out = dest_root.to_path_buf();
    let mut pushed = false;
    for comp in clean.components() {
        if let Component::Normal(part) = comp {
            out.push(sanitize_windows_filename(&part.to_string_lossy()));
            pushed = true;
        }
    }
    pushed.then_some(out)
}

/// Copies one archive entry into `writer`, aborting once the remaining extraction budget is
/// exhausted. Accounting uses bytes actually written, so a lying entry header cannot bypass it.
pub(in crate::core) fn copy_entry_bounded<R: std::io::Read, W: std::io::Write>(
    reader: R,
    writer: &mut W,
    remaining: &mut u64,
    entry_name: &str,
) -> Result<(), String> {
    let mut limited = reader.take(remaining.saturating_add(1));
    let written = std::io::copy(&mut limited, writer).map_err(|e| e.to_string())?;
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
            fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
        } else if etype.is_file() {
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out_file = create_extracted_file(&out_path, zone)?;
            copy_entry_bounded(
                &mut entry,
                &mut out_file,
                &mut remaining,
                &rel.to_string_lossy(),
            )?;
        }
    }
    Ok(())
}

/// Extracts `.zip`, `.tar.gz`, `.tgz`, or `.tar` into `<stem>/`, rejecting traversal or link
/// entries and enforcing [`DEFAULT_EXTRACT_LIMITS`].
/// `zone`, when set, is written as Mark-of-the-Web onto every extracted file.
pub(in crate::core) fn extract_archive_safely(
    archive_path: &Path,
    zone: Option<&ZoneMark>,
) -> Result<bool, String> {
    extract_archive_with_limits(archive_path, DEFAULT_EXTRACT_LIMITS, zone)
}

pub(in crate::core) fn extract_archive_with_limits(
    archive_path: &Path,
    limits: ExtractLimits,
    zone: Option<&ZoneMark>,
) -> Result<bool, String> {
    let lower = archive_path
        .file_name()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let dest_root = archive_dest_root(archive_path);

    if lower.ends_with(".zip") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| e.to_string())?;
        if archive.len() > limits.max_entries {
            return Err(format!(
                "archive has {} entries; limit is {}",
                archive.len(),
                limits.max_entries
            ));
        }
        fs::create_dir_all(&dest_root).map_err(|e| e.to_string())?;
        let mut remaining = limits.max_total_bytes;

        for idx in 0..archive.len() {
            let mut entry = archive.by_index(idx).map_err(|e| e.to_string())?;
            if entry.is_symlink() {
                continue;
            }
            let Some(rel) = entry.enclosed_name() else {
                continue;
            };
            let Some(out_path) = safe_archive_target(&dest_root, &rel) else {
                continue;
            };
            if entry.is_dir() {
                fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
                continue;
            }
            if let Some(parent) = out_path.parent() {
                fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mut out_file = create_extracted_file(&out_path, zone)?;
            copy_entry_bounded(
                &mut entry,
                &mut out_file,
                &mut remaining,
                &rel.to_string_lossy(),
            )?;
        }
        return Ok(true);
    }

    if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        fs::create_dir_all(&dest_root).map_err(|e| e.to_string())?;
        extract_tar_reader(GzDecoder::new(file), &dest_root, limits, zone)?;
        return Ok(true);
    }

    if lower.ends_with(".tar") {
        let file = File::open(archive_path).map_err(|e| e.to_string())?;
        fs::create_dir_all(&dest_root).map_err(|e| e.to_string())?;
        extract_tar_reader(file, &dest_root, limits, zone)?;
        return Ok(true);
    }

    Ok(false)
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
            )
            .is_ok(),
            "control extraction succeeds"
        );
        assert_eq!(fs::read(dest.join("big.txt")).expect("read"), data.to_vec());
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
            assert!(stream.contains("HostUrl=https://example.com/tools.zip"), "{rel}: {stream}");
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
}

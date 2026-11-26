use std::collections::HashSet;
use std::path::{Path, PathBuf};

use url::Url;

const DEFAULT_FILENAME: &str = "download.bin";

const RESERVED_WINDOWS_NAMES: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Resolves the best candidate filename from `Content-Disposition` (RFC 5987 `filename*=`
/// then `filename=`), an optional caller hint, or the URL path, then sanitizes it for Windows.
pub fn resolve_filename(
    content_disposition: Option<&str>,
    raw_url: &str,
    hint: Option<&str>,
) -> String {
    if let Some(cd) = content_disposition
        && let Some(parsed) = parse_content_disposition(cd)
    {
        return sanitize_windows_filename(&parsed);
    }

    if let Some(h) = hint {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return sanitize_windows_filename(trimmed);
        }
    }

    if let Ok(parsed) = Url::parse(raw_url)
        && let Some(segments) = parsed.path_segments()
        && let Some(last) = segments.rev().find(|s| !s.is_empty())
    {
        let decoded = percent_decode_utf8(last);
        return sanitize_windows_filename(&decoded);
    }

    DEFAULT_FILENAME.to_string()
}

fn parse_content_disposition(header: &str) -> Option<String> {
    let mut filename_star: Option<String> = None;
    let mut filename_plain: Option<String> = None;

    for part in header.split(';') {
        let trimmed = part.trim();
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key_lower = key.trim().to_ascii_lowercase();
        let val_trimmed = val.trim();

        if key_lower == "filename*" {
            // RFC 5987: charset'lang'percent-encoded-value
            let unquoted = val_trimmed.trim_matches('"');
            let encoded = if let Some((_, rest)) = unquoted.split_once('\'') {
                if let Some((_, value_part)) = rest.split_once('\'') {
                    value_part
                } else {
                    rest
                }
            } else {
                unquoted
            };
            let decoded = percent_decode_utf8(encoded);
            if !decoded.trim().is_empty() {
                filename_star = Some(decoded);
            }
        } else if key_lower == "filename" {
            let unquoted = strip_matching_quotes(val_trimmed);
            if !unquoted.trim().is_empty() {
                filename_plain = Some(unquoted.to_string());
            }
        }
    }

    filename_star.or(filename_plain)
}

fn strip_matching_quotes(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn percent_decode_utf8(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Sanitizes an arbitrary filename for Windows:
/// - Strips directory components (`/` and `\`) to block path traversal
/// - Replaces invalid Windows filename characters (`<>:"/\|?*` and control chars)
/// - Trims trailing dots and spaces
/// - Prefixes `_` if the stem matches a reserved Windows device name (`CON`, `NUL`, `COM1`..`9`, etc.)
pub fn sanitize_windows_filename(raw: &str) -> String {
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();

    let mut cleaned = String::with_capacity(leaf.len());
    for ch in leaf.chars() {
        if ch.is_control() || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let trimmed = cleaned.trim_end_matches([' ', '.']).trim();
    if trimmed.is_empty() || trimmed == "." || trimmed == ".." {
        return DEFAULT_FILENAME.to_string();
    }

    // Cap overly long filenames while preserving extension.
    let capped = cap_filename_len(trimmed, 200);

    let stem = capped.split('.').next().unwrap_or(&capped);
    let upper_stem = stem.to_ascii_uppercase();
    if RESERVED_WINDOWS_NAMES.contains(&upper_stem.as_str()) {
        format!("_{capped}")
    } else {
        capped
    }
}

fn cap_filename_len(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_string();
    }
    if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
        && ext.chars().count() < 16
    {
        let keep = max_chars.saturating_sub(ext.chars().count() + 1);
        let prefix: String = stem.chars().take(keep).collect();
        return format!("{prefix}.{ext}");
    }
    name.chars().take(max_chars).collect()
}

/// Returns a collision-free target path in `dir`, checking disk files, `.leanget.part` siblings,
/// and an optional set of in-memory reserved paths.
pub fn deduplicate_path(dir: &Path, filename: &str) -> PathBuf {
    deduplicate_path_avoiding(dir, filename, &HashSet::new())
}

pub fn deduplicate_path_avoiding(
    dir: &Path,
    filename: &str,
    reserved_lower: &HashSet<String>,
) -> PathBuf {
    let safe_name = sanitize_windows_filename(filename);
    let is_taken = |p: &Path| {
        path_or_part_exists(p) || reserved_lower.contains(&p.to_string_lossy().to_ascii_lowercase())
    };

    let candidate = dir.join(&safe_name);
    if !is_taken(&candidate) {
        return candidate;
    }

    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (safe_name.as_str(), None),
    };

    for idx in 1..10_000u32 {
        let next_name = match ext {
            Some(e) => format!("{stem} ({idx}).{e}"),
            None => format!("{stem} ({idx})"),
        };
        let next_path = dir.join(next_name);
        if !is_taken(&next_path) {
            return next_path;
        }
    }

    dir.join(format!("{safe_name}.{}", std::process::id()))
}

pub fn part_path_for(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| DEFAULT_FILENAME.to_string());
    target.with_file_name(format!("{name}.leanget.part"))
}

pub fn meta_path_for(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| DEFAULT_FILENAME.to_string());
    target.with_file_name(format!("{name}.leanget.meta"))
}

fn path_or_part_exists(target: &Path) -> bool {
    target.exists() || part_path_for(target).exists()
}

/// Maps common file extensions to clean category subfolders for optional auto-sorting.
pub fn category_subfolder_for(filename: &str) -> Option<&'static str> {
    let (_, ext) = filename.rsplit_once('.')?;
    match ext.to_ascii_lowercase().as_str() {
        "exe" | "msi" | "msix" | "appx" => Some("Installers"),
        "zip" | "7z" | "rar" | "tar" | "gz" | "xz" | "zst" => Some("Archives"),
        "iso" | "img" | "vhd" | "vhdx" => Some("ISOs"),
        "pdf" | "docx" | "xlsx" | "pptx" | "txt" | "md" | "csv" => Some("Documents"),
        "mp4" | "mkv" | "webm" | "mp3" | "flac" | "wav" | "png" | "jpg" | "jpeg" | "webp" => {
            Some("Media")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn rfc5987_priority_and_utf8() {
        let cd = r#"attachment; filename="fallback.bin"; filename*=UTF-8''%C3%9Cber%20Datei%20v1.zip"#;
        assert_eq!(
            resolve_filename(Some(cd), "https://example.com/a/b", None),
            "Über Datei v1.zip"
        );
    }

    #[test]
    fn content_disposition_quoted_fallback() {
        let cd = r#"attachment; filename="installer-setup.exe""#;
        assert_eq!(
            resolve_filename(Some(cd), "https://example.com/dl?id=1", None),
            "installer-setup.exe"
        );
    }

    #[test]
    fn url_path_and_default_fallbacks() {
        assert_eq!(
            resolve_filename(None, "https://example.com/files/my%20archive.tar.gz?t=1", None),
            "my archive.tar.gz"
        );
        assert_eq!(
            resolve_filename(None, "https://example.com/", None),
            "download.bin"
        );
    }

    #[test]
    fn blocks_traversal_invalid_chars_and_reserved_names() {
        assert_eq!(
            sanitize_windows_filename("../../evil/path/fi:le*?.exe. "),
            "fi_le__.exe"
        );
        assert_eq!(sanitize_windows_filename("CON"), "_CON");
        assert_eq!(sanitize_windows_filename("nul.txt"), "_nul.txt");
        assert_eq!(sanitize_windows_filename("COM1.zip"), "_COM1.zip");
        assert_eq!(sanitize_windows_filename("lpt9"), "_lpt9");
        assert_eq!(sanitize_windows_filename("..."), "download.bin");
    }

    #[test]
    fn deduplicates_target_and_part_files() {
        let dir = std::env::temp_dir().join(format!("leanget_dedup_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        let first = deduplicate_path(&dir, "test.zip");
        assert_eq!(first, dir.join("test.zip"));
        fs::write(&first, b"done").expect("write first");

        let second = deduplicate_path(&dir, "test.zip");
        assert_eq!(second, dir.join("test (1).zip"));
        fs::write(part_path_for(&second), b"partial").expect("write part");

        let third = deduplicate_path(&dir, "test.zip");
        assert_eq!(third, dir.join("test (2).zip"));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn categorizes_common_file_extensions() {
        assert_eq!(category_subfolder_for("setup.exe"), Some("Installers"));
        assert_eq!(category_subfolder_for("archive.tar.gz"), Some("Archives"));
        assert_eq!(category_subfolder_for("ubuntu.ISO"), Some("ISOs"));
        assert_eq!(category_subfolder_for("manual.pdf"), Some("Documents"));
        assert_eq!(category_subfolder_for("clip.mp4"), Some("Media"));
        assert_eq!(category_subfolder_for("data.bin"), None);
    }
}

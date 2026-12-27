use std::collections::HashSet;
use std::path::{Path, PathBuf};

use url::Url;

const DEFAULT_FILENAME: &str = "download.bin";

/// Legacy DOS device names that Windows resolves regardless of extension. Includes the console
/// handles (`CONIN$`, `CONOUT$`) and the superscript ports (`COM¹`..`COM³`, `LPT¹`..`LPT³`).
const RESERVED_WINDOWS_NAMES: &[&str] = &[
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
];

/// Maximum filename length in UTF-16 code units before sanitizing adds a `_` prefix. NTFS allows
/// 255 units per component; the headroom covers ` (9999)` and `.leanget.part` suffixes.
const MAX_FILENAME_UNITS: usize = 200;

/// Resolves the best candidate filename from `Content-Disposition` (RFC 5987 `filename*=`
/// then `filename=`), an optional caller hint, or the URL path, then sanitizes it for Windows.
pub fn resolve_filename(
    content_disposition: Option<&str>,
    parsed_url: Option<&Url>,
    hint: Option<&str>,
) -> String {
    if let Some(cd) = content_disposition
        && let Some(parsed_cd) = parse_content_disposition(cd)
    {
        return sanitize_windows_filename(&parsed_cd);
    }

    if let Some(h) = hint {
        let trimmed = h.trim();
        if !trimmed.is_empty() {
            return sanitize_windows_filename(trimmed);
        }
    }

    if let Some(parsed) = parsed_url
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

    for part in split_header_params(header) {
        let trimmed = part.trim();
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key_lower = key.trim().to_ascii_lowercase();
        let val_trimmed = val.trim();

        if key_lower == "filename*" {
            // RFC 5987: charset'lang'percent-encoded-value. The charset selects the decoding;
            // an unsupported charset leaves filename_star unset so plain filename wins.
            let unquoted = val_trimmed.trim_matches('"');
            let (charset, encoded) = match unquoted.split_once('\'') {
                Some((charset, rest)) => match rest.split_once('\'') {
                    Some((_, value_part)) => (charset, value_part),
                    None => (charset, rest),
                },
                None => ("", unquoted),
            };
            if let Some(decoded) = decode_filename_star(charset, encoded)
                && !decoded.trim().is_empty()
            {
                filename_star = Some(decoded);
            }
        } else if key_lower == "filename" {
            let unquoted = strip_matching_quotes(val_trimmed);
            let unescaped = unescape_quoted_pair(unquoted);
            if !unescaped.trim().is_empty() {
                filename_plain = Some(unescaped);
            }
        }
    }

    filename_star.or(filename_plain)
}

/// Splits a header on `;` outside double-quoted strings, so `filename="a;b.zip"` stays whole.
/// Handles `\"` escapes inside quotes and ignores an unbalanced opening quote.
fn split_header_params(header: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut in_quotes = false;
    let mut escaped = false;
    for (idx, ch) in header.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }
        match ch {
            '"' => {
                // Only enter quoted mode if a matching unescaped closing quote exists ahead.
                let rest = &header[idx + 1..];
                if has_unescaped_quote(rest) {
                    in_quotes = true;
                }
            }
            ';' => {
                parts.push(&header[start..idx]);
                start = idx + 1;
            }
            _ => {}
        }
    }
    parts.push(&header[start..]);
    parts
}

fn has_unescaped_quote(s: &str) -> bool {
    let mut escaped = false;
    for ch in s.chars() {
        if escaped {
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            return true;
        }
    }
    false
}

fn strip_matching_quotes(s: &str) -> &str {
    if s.len() >= 2 && s.starts_with('"') && s.ends_with('"') {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

/// LG-038: resolves the quoted-pair escapes `\"` and `\\` inside a quoted
/// filename parameter in a single pass; any other backslash is kept literal
/// (so a Windows-ish path value is not mangled beyond the quoted string).
fn unescape_quoted_pair(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some(next @ ('"' | '\\')) => out.push(next),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn percent_decode_utf8(input: &str) -> String {
    String::from_utf8_lossy(&percent_decode_bytes(input)).into_owned()
}

fn percent_decode_bytes(input: &str) -> Vec<u8> {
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
    out
}

/// Decodes an RFC 5987 `filename*` value under its declared charset. UTF-8 is the fallback for an
/// empty charset; ISO-8859-1 and Windows-1252 map bytes directly (the latter with its printable
/// 0x80-0x9F punctuation block). Any other charset returns `None` so the plain `filename` wins.
fn decode_filename_star(charset: &str, encoded: &str) -> Option<String> {
    let bytes = percent_decode_bytes(encoded);
    if charset.is_empty()
        || charset.eq_ignore_ascii_case("utf-8")
        || charset.eq_ignore_ascii_case("utf8")
    {
        Some(String::from_utf8_lossy(&bytes).into_owned())
    } else if charset.eq_ignore_ascii_case("iso-8859-1")
        || charset.eq_ignore_ascii_case("iso8859-1")
        || charset.eq_ignore_ascii_case("latin1")
    {
        Some(bytes.iter().map(|b| *b as char).collect())
    } else if charset.eq_ignore_ascii_case("windows-1252") || charset.eq_ignore_ascii_case("cp1252")
    {
        Some(bytes.iter().map(|b| windows1252_char(*b)).collect())
    } else {
        None
    }
}

fn windows1252_char(b: u8) -> char {
    match b {
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        _ => b as char,
    }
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
    // LG-R19 rider: fast path - `filename_needs_sanitize` is proven identity
    // (LG-R16-007), so predicate-clean names return unchanged without the
    // allocating sanitize pass; every other name takes the full path below.
    if !filename_needs_sanitize(raw) {
        return raw.to_string();
    }
    let leaf = raw.rsplit(['/', '\\']).next().unwrap_or(raw).trim();

    let mut cleaned = String::with_capacity(leaf.len());
    for ch in leaf.chars() {
        if ch.is_control()
            || is_bidi_control(ch)
            || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
        {
            cleaned.push('_');
        } else {
            cleaned.push(ch);
        }
    }

    let trimmed = trim_name_end(&cleaned);
    if trimmed.is_empty() {
        return DEFAULT_FILENAME.to_string();
    }

    // Cap overly long filenames while preserving extension.
    let capped = cap_filename_len(trimmed, MAX_FILENAME_UNITS);
    if capped.is_empty() {
        return DEFAULT_FILENAME.to_string();
    }

    // Windows ignores trailing spaces/dots on the stem, so `CON .txt` still hits the device.
    let stem = trim_name_end(capped.split('.').next().unwrap_or(&capped));
    let upper_stem = stem.to_ascii_uppercase();
    if RESERVED_WINDOWS_NAMES.contains(&upper_stem.as_str()) {
        format!("_{capped}")
    } else {
        capped
    }
}

/// Fast check (LG-R16-007): returns `false` only when `sanitize_windows_filename(raw)`
/// is provably the identity for `raw`, so callers can skip the allocating sanitize
/// pass. Conservative by construction — any doubt (separators, leading/trailing
/// whitespace trim, control/bidi/invalid chars, trailing dot/space, >200 UTF-16
/// units, reserved-device stem, or empty) returns `true` and the caller runs the
/// full sanitizer. The predicate mirrors `sanitize_windows_filename` step for step:
/// leaf extraction (a separator makes the leaf a proper suffix), `trim`,
/// char replacement, `trim_name_end`, the UTF-16 length cap, and the reserved
/// check on the trimmed stem before the first `.`.
pub(crate) fn filename_needs_sanitize(raw: &str) -> bool {
    if raw.is_empty() {
        return true;
    }
    // Leaf extraction: any separator means the sanitized leaf is a proper
    // suffix of `raw`, never `raw` itself. (`/` and `\` are also replaced
    // characters, but the leaf step runs first.)
    if raw.contains(['/', '\\']) {
        return true;
    }
    // Leading/trailing whitespace removed by `trim` inside the sanitizer.
    if raw.trim() != raw {
        return true;
    }
    // Characters the sanitizer would replace with `_`.
    if raw.chars().any(|ch| {
        ch.is_control()
            || is_bidi_control(ch)
            || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*')
    }) {
        return true;
    }
    // Trailing dots/spaces removed by `trim_name_end` (covers all-dots names,
    // whose sanitized form falls back to the default name).
    if matches!(raw.chars().last(), Some(c) if c == '.' || c.is_whitespace()) {
        return true;
    }
    // Length cap: above the limit the sanitizer truncates (with extension kept).
    if utf16_len(raw) > MAX_FILENAME_UNITS {
        return true;
    }
    // Reserved device stem: `to_ascii_uppercase` in the sanitizer leaves
    // non-ASCII untouched, exactly like `eq_ignore_ascii_case` against the
    // ASCII/superscript reserved list, so no allocation is needed here.
    let stem = trim_name_end(raw.split('.').next().unwrap_or(raw));
    if RESERVED_WINDOWS_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
    {
        return true;
    }
    false
}

/// Unicode bidirectional controls. A server-chosen name such as `invoice<U+202E>fdp.exe` would
/// otherwise be shown as `invoiceexe.pdf` in the list and in Explorer (extension spoofing).
fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Trims trailing dots and Unicode whitespace (NBSP, U+3000, ...), which Windows strips or rejects.
fn trim_name_end(name: &str) -> &str {
    name.trim_end_matches(|c: char| c == '.' || c.is_whitespace())
}

fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// Longest prefix of `s` that fits in `max_units` UTF-16 code units without splitting a char.
fn truncate_utf16(s: &str, max_units: usize) -> &str {
    let mut units = 0usize;
    for (idx, ch) in s.char_indices() {
        units += ch.len_utf16();
        if units > max_units {
            return &s[..idx];
        }
    }
    s
}

/// Caps `name` to `max_units` UTF-16 code units (the NTFS limit unit), keeping a short extension
/// and re-trimming so the cut never leaves a trailing space or dot. May return an empty string.
fn cap_filename_len(name: &str, max_units: usize) -> String {
    if utf16_len(name) <= max_units {
        return name.to_string();
    }
    if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
        && utf16_len(ext) < 16
    {
        let keep = max_units.saturating_sub(utf16_len(ext) + 1);
        let prefix = trim_name_end(truncate_utf16(stem, keep));
        if !prefix.is_empty() {
            return format!("{prefix}.{ext}");
        }
    }
    trim_name_end(truncate_utf16(name, max_units)).to_string()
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
    deduplicate_path_avoiding_snapshot(dir, filename, reserved_lower, None)
}

/// LG-R20-001: like [`deduplicate_path_avoiding`], but when `disk_snapshot`
/// is present it replaces the per-candidate `exists()` probes: the snapshot
/// holds the lowercased file names present in `dir` when it was built, so
/// taken-ness is two hash lookups (name, name + `.leanget.part`) instead of
/// two filesystem stats per candidate. `None` keeps the original probe
/// behavior exactly (single-add and task finalize callers). The snapshot is
/// advisory only — the finalize `create_new` claim in `task.rs` stays the
/// authoritative collision check.
pub fn deduplicate_path_avoiding_snapshot(
    dir: &Path,
    filename: &str,
    reserved_lower: &HashSet<String>,
    disk_snapshot: Option<&HashSet<String>>,
) -> PathBuf {
    let safe_name = sanitize_windows_filename(filename);
    dedup_with(dir, &safe_name, |p| {
        let reserved_taken = || reserved_lower.contains(&p.to_string_lossy().to_lowercase());
        match disk_snapshot {
            Some(snapshot) => {
                reserved_taken()
                    || match p.file_name() {
                        Some(name) => snapshot_name_taken(snapshot, &name.to_string_lossy()),
                        None => path_or_part_exists(p),
                    }
            }
            None => path_or_part_exists(p) || reserved_taken(),
        }
    })
}

/// LG-R20-001: snapshot taken-ness for one candidate file name. The part
/// check mirrors `part_path_for` (single `.leanget.part` OsString suffix push
/// on the NAME): `lower(name + ".leanget.part")` equals
/// `lower(name) + ".leanget.part"` because the suffix is already lowercase
/// ASCII. Pure, so it is unit-testable without a filesystem.
fn snapshot_name_taken(snapshot: &HashSet<String>, file_name: &str) -> bool {
    let lower = file_name.to_lowercase();
    snapshot.contains(&lower) || snapshot.contains(&format!("{lower}.leanget.part"))
}

fn dedup_with(dir: &Path, safe_name: &str, is_taken: impl Fn(&Path) -> bool) -> PathBuf {
    let candidate = dir.join(safe_name);
    if !is_taken(&candidate) {
        return candidate;
    }

    let (stem, ext) = match safe_name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, Some(e)),
        _ => (safe_name, None),
    };

    // Continue an existing ` (n)` counter instead of nesting it: a taken `datei (1).ext`
    // becomes `datei (2).ext`, never `datei (1) (1).ext`.
    let (base_stem, first_idx) = split_existing_suffix(stem);

    for idx in first_idx..first_idx.saturating_add(10_000) {
        let next_name = match ext {
            Some(e) => format!("{base_stem} ({idx}).{e}"),
            None => format!("{base_stem} ({idx})"),
        };
        let next_path = dir.join(next_name);
        if !is_taken(&next_path) {
            return next_path;
        }
    }

    // Last resort: pid-suffixed names, each still checked against disk and in-memory reservations.
    let base = format!("{safe_name}.{}", std::process::id());
    let first = dir.join(&base);
    if !is_taken(&first) {
        return first;
    }
    for n in 1..10_000u32 {
        let next = dir.join(format!("{base}.{n}"));
        if !is_taken(&next) {
            return next;
        }
    }
    // WHY: Unreachable in practice (>10k collisions per pid); the caller still gets a valid path.
    first
}

/// Splits a trailing ` (n)` counter off a filename stem and returns the base stem plus the next
/// counter to try. A stem without a numeric suffix keeps its full name and starts at 1.
fn split_existing_suffix(stem: &str) -> (&str, u32) {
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
            return (&stem[..open], n + 1);
        }
    }
    (stem, 1)
}

pub fn part_path_for(target: &Path) -> PathBuf {
    // LG-R16-011a (intake) via LG-R16-007 (startup): `with_derived_suffix`
    // performs the same single OsString suffix push, preserving non-UTF-8
    // file names byte-exact instead of lossy-replacing them.
    with_derived_suffix(target, ".leanget.part")
}

pub fn meta_path_for(target: &Path) -> PathBuf {
    with_derived_suffix(target, ".leanget.meta")
}

/// Appends `suffix` to the target's file name as an `OsString` (LG-R16-007):
/// no lossy UTF-8 conversion and no `format!`, so non-UTF-8 names survive
/// byte-exact. For valid UTF-8 names the result is identical to the former
/// `format!("{}.leanget.part", name.to_string_lossy())` form. Targets without
/// a file name keep the former default-name fallback.
fn with_derived_suffix(target: &Path, suffix: &str) -> PathBuf {
    match target.file_name() {
        Some(name) => {
            let mut derived = name.to_os_string();
            derived.push(suffix);
            target.with_file_name(derived)
        }
        None => target.with_file_name(format!("{}{suffix}", DEFAULT_FILENAME)),
    }
}

fn path_or_part_exists(target: &Path) -> bool {
    // LG-039: symlink_metadata also sees broken symlinks, which exists()
    // reports as absent and would then be handed out as a free name.
    std::fs::symlink_metadata(target).is_ok()
        || std::fs::symlink_metadata(part_path_for(target)).is_ok()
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

    fn resolve_for_test(
        content_disposition: Option<&str>,
        raw_url: &str,
        hint: Option<&str>,
    ) -> String {
        resolve_filename(content_disposition, Url::parse(raw_url).ok().as_ref(), hint)
    }

    #[test]
    fn rfc5987_priority_and_utf8() {
        let cd =
            r#"attachment; filename="fallback.bin"; filename*=UTF-8''%C3%9Cber%20Datei%20v1.zip"#;
        assert_eq!(
            resolve_for_test(Some(cd), "https://example.com/a/b", None),
            "Über Datei v1.zip"
        );
    }

    #[test]
    fn rfc5987_charsets_iso8859_windows1252_and_unknown_fallback() {
        let latin = r#"attachment; filename="fallback.bin"; filename*=ISO-8859-1''%E9t%E9.zip"#;
        assert_eq!(
            resolve_for_test(Some(latin), "https://example.com/a/b", None),
            "\u{e9}t\u{e9}.zip"
        );
        let win = r#"attachment; filename*=windows-1252''%93Report%94.zip"#;
        assert_eq!(
            resolve_for_test(Some(win), "https://example.com/a/b", None),
            "\u{201c}Report\u{201d}.zip"
        );
        let unknown = r#"attachment; filename="plain.zip"; filename*=KOI8-R''%E9.zip"#;
        assert_eq!(
            resolve_for_test(Some(unknown), "https://example.com/a/b", None),
            "plain.zip"
        );
    }

    #[test]
    fn content_disposition_quoted_fallback() {
        let cd = r#"attachment; filename="installer-setup.exe""#;
        assert_eq!(
            resolve_for_test(Some(cd), "https://example.com/dl?id=1", None),
            "installer-setup.exe"
        );
    }

    // LG-038: quoted-pair escapes inside a quoted filename are unescaped
    // instead of truncating the value at the backslash.
    #[test]
    fn content_disposition_unescapes_quoted_pairs() {
        let cd = r#"attachment; filename="report \"2026\".pdf""#;
        assert_eq!(
            parse_content_disposition(cd),
            Some(r#"report "2026".pdf"#.to_string())
        );
        let cd = r#"attachment; filename="a\\b.zip""#;
        assert_eq!(parse_content_disposition(cd), Some(r"a\b.zip".to_string()));
    }

    #[test]
    fn url_path_and_default_fallbacks() {
        assert_eq!(
            resolve_for_test(
                None,
                "https://example.com/files/my%20archive.tar.gz?t=1",
                None
            ),
            "my archive.tar.gz"
        );
        assert_eq!(
            resolve_for_test(None, "https://example.com/", None),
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
    fn reserved_names_match_after_trailing_space_or_dot_in_stem() {
        // Windows strips trailing spaces/dots from the stem, so "CON .txt" still opens the device.
        assert_eq!(sanitize_windows_filename("CON .txt"), "_CON .txt");
        assert_eq!(sanitize_windows_filename("nul  .tar.gz"), "_nul  .tar.gz");
        assert_eq!(sanitize_windows_filename("Aux. .log"), "_Aux. .log");
        // Valid use: a similar but non-reserved stem is untouched.
        assert_eq!(sanitize_windows_filename("CONSOLE .txt"), "CONSOLE .txt");
        assert_eq!(sanitize_windows_filename("CON1.txt"), "CON1.txt");
    }

    #[test]
    fn reserved_names_cover_console_handles_and_superscript_ports() {
        assert_eq!(sanitize_windows_filename("CONIN$"), "_CONIN$");
        assert_eq!(sanitize_windows_filename("conout$.txt"), "_conout$.txt");
        assert_eq!(sanitize_windows_filename("COM\u{b9}.txt"), "_COM\u{b9}.txt");
        assert_eq!(sanitize_windows_filename("COM\u{b2}"), "_COM\u{b2}");
        assert_eq!(sanitize_windows_filename("LPT\u{b3}.bin"), "_LPT\u{b3}.bin");
        // Valid use: other superscripts and ordinary names are untouched.
        assert_eq!(
            sanitize_windows_filename("COM\u{2074}.txt"),
            "COM\u{2074}.txt"
        );
        assert_eq!(sanitize_windows_filename("CONIN.txt"), "CONIN.txt");
    }

    // Security regression: bidi controls must not let a server disguise the real extension.
    #[test]
    fn bidi_controls_cannot_spoof_the_extension() {
        assert_eq!(
            sanitize_windows_filename("invoice\u{202E}fdp.exe"),
            "invoice_fdp.exe"
        );
        assert_eq!(
            sanitize_windows_filename("a\u{2066}b\u{2069}.txt"),
            "a_b_.txt"
        );
        assert_eq!(
            resolve_for_test(
                Some("attachment; filename*=UTF-8''report%E2%80%AEfdp.exe"),
                "https://example.com/dl",
                None,
            ),
            "report_fdp.exe"
        );
        // Valid use: right-to-left text itself (Arabic, Hebrew) is kept.
        assert_eq!(
            sanitize_windows_filename("\u{05E9}\u{05DC}\u{05D5}\u{05DD}.pdf"),
            "\u{05E9}\u{05DC}\u{05D5}\u{05DD}.pdf"
        );
    }

    // LG-R19-004: U+200B / U+2060 / U+FEFF join the bidi-control set (replaced
    // with `_`), while U+200C (ZWNJ) and U+200D (ZWJ) stay legitimate in
    // Arabic/Persian/Indic names and pass through unchanged.
    #[test]
    fn zero_width_controls_replaced_but_zwnj_kept() {
        assert_eq!(sanitize_windows_filename("a\u{200B}b.txt"), "a_b.txt");
        assert_eq!(sanitize_windows_filename("a\u{2060}b.txt"), "a_b.txt");
        assert_eq!(sanitize_windows_filename("a\u{FEFF}b.txt"), "a_b.txt");
        assert_eq!(
            sanitize_windows_filename("a\u{200C}b.txt"),
            "a\u{200C}b.txt"
        );
        assert_eq!(
            sanitize_windows_filename("a\u{200D}b.txt"),
            "a\u{200D}b.txt"
        );
    }

    #[test]
    fn length_cap_counts_utf16_units_and_keeps_extension() {
        // 150 astral chars = 300 UTF-16 units; a char-count cap would let this through.
        let long = format!("{}.zip", "\u{1F600}".repeat(150));
        let out = sanitize_windows_filename(&long);
        assert!(
            out.encode_utf16().count() <= 201,
            "units = {}",
            out.encode_utf16().count()
        );
        assert!(out.ends_with(".zip"));
        // The cut must not split a surrogate pair: the stem is whole emoji only.
        assert!(
            out.trim_end_matches(".zip")
                .chars()
                .all(|c| c == '\u{1F600}')
        );

        // No-extension branch.
        let long_noext = "\u{1F600}".repeat(200);
        let out = sanitize_windows_filename(&long_noext);
        assert!(out.encode_utf16().count() <= 201);
        assert!(out.chars().all(|c| c == '\u{1F600}'));

        // Valid use: a short BMP name is untouched; a 200-unit name is not cut.
        let exact = "a".repeat(200);
        assert_eq!(sanitize_windows_filename(&exact), exact);
    }

    #[test]
    fn length_cap_never_leaves_trailing_space_or_dot() {
        let no_ext = format!("{} {}", "a".repeat(199), "b".repeat(50));
        let out = sanitize_windows_filename(&no_ext);
        assert_eq!(out, "a".repeat(199));

        let with_ext = format!("{} {}.zip", "a".repeat(195), "b".repeat(60));
        let out = sanitize_windows_filename(&with_ext);
        assert_eq!(out, format!("{}.zip", "a".repeat(195)));
    }

    #[test]
    fn unicode_whitespace_cannot_shield_trailing_dot() {
        assert_eq!(sanitize_windows_filename("a.\u{a0}"), "a");
        assert_eq!(sanitize_windows_filename("a.\u{3000}"), "a");
        assert_eq!(sanitize_windows_filename("a. \u{3000}. "), "a");
        // Valid use: interior dots and non-trailing NBSP survive.
        assert_eq!(sanitize_windows_filename("a.b\u{a0}c"), "a.b\u{a0}c");
    }

    #[test]
    fn in_memory_dedup_folds_non_ascii_case() {
        let dir = std::env::temp_dir().join(format!("leanget_fold_{}", std::process::id()));
        let reserved: HashSet<String> =
            [dir.join("\u{dc}ber.zip").to_string_lossy().to_lowercase()]
                .into_iter()
                .collect();
        // Reserved set holds the lowercase key of "Über.zip"; "ÜBER.zip" must collide with it.
        assert_eq!(
            deduplicate_path_avoiding(&dir, "\u{dc}BER.zip", &reserved),
            dir.join("\u{dc}BER (1).zip")
        );
        // Valid use: an unrelated name is returned as is.
        assert_eq!(
            deduplicate_path_avoiding(&dir, "other.zip", &reserved),
            dir.join("other.zip")
        );
    }

    #[test]
    fn dedup_fallback_is_checked_for_existence() {
        let pid = std::process::id();
        let dir = Path::new("C:\\leanget_nonexistent_dir");
        // Everything except names carrying the `.<pid>.<n>` counter is taken.
        let found = dedup_with(dir, "x.zip", |p| {
            !p.to_string_lossy().contains(&format!(".{pid}."))
        });
        assert_eq!(found, dir.join(format!("x.zip.{pid}.1")));
        // The plain `.<pid>` fallback is used when it is free.
        let found = dedup_with(dir, "x.zip", |p| {
            let s = p.to_string_lossy();
            s.contains(" (") || s.ends_with("x.zip")
        });
        assert_eq!(found, dir.join(format!("x.zip.{pid}")));
    }

    // LG-R20-001: snapshot taken-ness is by lowercased name or its
    // `.leanget.part` sibling (mirroring `part_path_for`); a miss is not
    // taken, which is exactly the probe-fallback signal for the caller.
    #[test]
    fn snapshot_name_taken_by_name_part_and_miss() {
        let snapshot: HashSet<String> = [
            "report.zip".to_string(),
            "data.bin.leanget.part".to_string(),
        ]
        .into_iter()
        .collect();
        assert!(snapshot_name_taken(&snapshot, "report.zip"));
        assert!(snapshot_name_taken(&snapshot, "REPORT.ZIP"));
        assert!(snapshot_name_taken(&snapshot, "data.bin"));
        assert!(snapshot_name_taken(&snapshot, "Data.BIN"));
        assert!(!snapshot_name_taken(&snapshot, "other.zip"));
        assert!(!snapshot_name_taken(&snapshot, "report.zip.leanget.part"));
    }

    // LG-R20-001: with a snapshot present, dedup never touches the disk (the
    // dir does not exist), so a snapshot hit advances to ` (1)`; without one
    // the original probes run and the nonexistent dir yields the plain name.
    #[test]
    fn snapshot_dedup_uses_snapshot_instead_of_probes() {
        let dir = Path::new("C:\\leanget_nonexistent_snapshot_dir");
        let snapshot: HashSet<String> = ["x.zip".to_string()].into_iter().collect();
        assert_eq!(
            deduplicate_path_avoiding_snapshot(dir, "x.zip", &HashSet::new(), Some(&snapshot)),
            dir.join("x (1).zip")
        );
        let part_only: HashSet<String> = ["x.zip.leanget.part".to_string()].into_iter().collect();
        assert_eq!(
            deduplicate_path_avoiding_snapshot(dir, "x.zip", &HashSet::new(), Some(&part_only)),
            dir.join("x (1).zip")
        );
        assert_eq!(
            deduplicate_path_avoiding(dir, "x.zip", &HashSet::new()),
            dir.join("x.zip")
        );
    }

    // R-06: re-dedup continues an existing ` (n)` counter instead of nesting a new one.
    #[test]
    fn re_dedup_continues_existing_counter() {
        fn next(safe_name: &str, taken: &[&str]) -> String {
            let dir = Path::new(r"C:\leanget_dedup_table");
            let taken: Vec<PathBuf> = taken.iter().map(|name| dir.join(name)).collect();
            dedup_with(dir, safe_name, |path| taken.iter().any(|t| t == path))
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .expect("file name")
        }

        for (safe_name, taken, expected) in [
            ("datei.ext", &[][..], "datei.ext"),
            ("datei (1).ext", &[][..], "datei (1).ext"),
            ("datei.ext", &["datei.ext"][..], "datei (1).ext"),
            ("datei (1).ext", &["datei (1).ext"][..], "datei (2).ext"),
            ("datei (2).ext", &["datei (2).ext"][..], "datei (3).ext"),
            (
                "datei (1).ext",
                &["datei (1).ext", "datei (2).ext"][..],
                "datei (3).ext",
            ),
            (
                "report (final).ext",
                &["report (final).ext"][..],
                "report (final) (1).ext",
            ),
            (
                "report (final) (1).ext",
                &["report (final) (1).ext"][..],
                "report (final) (2).ext",
            ),
            ("noext", &["noext"][..], "noext (1)"),
            (
                "archive.tar.gz",
                &["archive.tar.gz"][..],
                "archive.tar (1).gz",
            ),
            ("photo.JPG", &["photo.JPG"][..], "photo (1).JPG"),
        ] {
            assert_eq!(next(safe_name, taken), expected, "name {safe_name:?}");
        }
    }

    #[test]
    fn content_disposition_keeps_semicolon_inside_quoted_name() {
        let cd = r#"attachment; filename="a;b.zip""#;
        assert_eq!(
            resolve_for_test(Some(cd), "https://example.com/x", None),
            "a;b.zip"
        );
        let cd = r#"attachment; filename="rep;ort; v2.pdf"; size=10"#;
        assert_eq!(
            resolve_for_test(Some(cd), "https://example.com/x", None),
            "rep;ort; v2.pdf"
        );
        // Valid use: unquoted parameters still split on ';'.
        let cd = "attachment; filename=plain.bin; size=10";
        assert_eq!(
            resolve_for_test(Some(cd), "https://example.com/x", None),
            "plain.bin"
        );
    }

    // LG-R16-007: the fast check may only skip sanitizing when sanitizing is
    // provably the identity; every dirty spelling must be flagged (and the
    // flagged cases really do change under the full sanitizer).
    #[test]
    fn needs_sanitize_fast_check_is_exact_on_clean_and_dirty_names() {
        let exact_200 = "a".repeat(200);
        for clean in [
            "file.zip",
            "file (1).zip",
            "\u{dc}ber Datei v1.zip",
            "a@b.txt",
            ".hidden",
            "_CON.txt",
            "CONSOLE .txt",
            "COM\u{2074}.txt",
            "a.b\u{a0}c",
            exact_200.as_str(),
        ] {
            assert!(!filename_needs_sanitize(clean), "clean: {clean:?}");
            assert_eq!(sanitize_windows_filename(clean), clean, "{clean:?}");
        }
        for dirty in [
            "",
            " ",
            "...",
            "../../evil/path/fi:le*?.exe. ",
            "CON",
            "CON.txt",
            "CON .txt",
            "nul  .tar.gz",
            "COM\u{b9}.txt",
            "a:stream.exe",
            "file.",
            "file ",
            "a/b.zip",
            "invoice\u{202E}fdp.exe",
            "a\u{2066}b\u{2069}.txt",
            "na\tme.zip",
            "a.\u{a0}",
        ] {
            assert!(filename_needs_sanitize(dirty), "dirty: {dirty:?}");
            assert_ne!(
                sanitize_windows_filename(dirty),
                dirty,
                "flagged but unchanged: {dirty:?}"
            );
        }
        // Over the 200 UTF-16-unit cap (150 astral chars = 300 units).
        let long = format!("{}.zip", "\u{1F600}".repeat(150));
        assert!(filename_needs_sanitize(&long));
        assert_ne!(sanitize_windows_filename(&long), long);
    }

    // LG-R19 rider: the fast path in `sanitize_windows_filename` must be a
    // pure identity for every predicate-clean sample (dirty paths are covered
    // by the tests above and by `needs_sanitize_fast_check_is_exact_...`).
    #[test]
    fn sanitize_fast_path_is_identity_for_predicate_clean_samples() {
        for clean in [
            "report-2026.pdf",
            "archive.tar.gz",
            "My File (final) v2.zip",
            ".gitignore",
            "_hidden.txt",
            "a@b-c_d.txt",
        ] {
            assert!(!filename_needs_sanitize(clean), "clean: {clean:?}");
            assert_eq!(
                sanitize_windows_filename(clean),
                clean,
                "fast path must not alter predicate-clean name: {clean:?}"
            );
        }
    }

    // LG-R16-007: OsString suffix derivation preserves the former outputs for
    // ordinary names (and the default-name fallback when there is no file name).
    #[test]
    fn part_and_meta_paths_append_suffix_to_the_file_name() {
        let target = Path::new(r"C:\Dl\file (1).zip");
        assert_eq!(
            part_path_for(target),
            Path::new(r"C:\Dl\file (1).zip.leanget.part")
        );
        assert_eq!(
            meta_path_for(target),
            Path::new(r"C:\Dl\file (1).zip.leanget.meta")
        );
        #[cfg(windows)]
        {
            let root = Path::new(r"C:\");
            assert_eq!(
                part_path_for(root)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned()),
                Some("download.bin.leanget.part".to_string())
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let target = Path::new("/tmp").join(std::ffi::OsStr::from_bytes(b"bad\xff.zip"));
            assert_eq!(
                part_path_for(&target).file_name().unwrap().as_bytes(),
                b"bad\xff.zip.leanget.part"
            );
            assert_eq!(
                meta_path_for(&target).file_name().unwrap().as_bytes(),
                b"bad\xff.zip.leanget.meta"
            );
        }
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

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use url::Url;

const DEFAULT_FILENAME: &str = "download.bin";

/// Case-fold key matching NTFS name equivalence, for reserved/snapshot/
/// dedup sets. Plain Unicode `to_lowercase` is NOT NTFS equivalence: NTFS
/// upcases both `σ` (U+03C3) and final sigma `ς` (U+03C2) to `Σ`, and long
/// s `ſ` (U+017F) to `S`, so `ΟΣ.zip`/`οσ.zip` and `ſecret.zip`/`Secret.zip`
/// are the same NTFS name while their lowercase forms differ. Folding those
/// two extra pairs onto the lowercase representative makes set membership
/// agree with the filesystem; every other character keeps the existing
/// Unicode-lowercase behaviour (which already equates e.g. `Ä`/`ä`, `K`/`k`).
pub(crate) fn ntfs_casefold_key(value: &str) -> String {
    // NFC and NFD spellings of one name (`caf\u{e9}.zip` vs
    // `cafe\u{301}.zip`) are the same file on normalization-insensitive
    // volumes and sync targets, so the key decomposes composed characters
    // (and Hangul syllables) before folding: both spellings key alike.
    let mut decomposed = String::with_capacity(value.len());
    for c in value.chars() {
        if let Some((base, mark)) = decompose_char(c) {
            decomposed.push(base);
            decomposed.push(mark);
        } else if let Some((lead, vowel, tail)) = decompose_hangul(c) {
            decomposed.push(lead);
            decomposed.push(vowel);
            if let Some(tail) = tail {
                decomposed.push(tail);
            }
        } else {
            decomposed.push(c);
        }
    }
    decomposed
        .to_lowercase()
        .chars()
        .map(|c| match c {
            '\u{3c2}' => '\u{3c3}',
            '\u{17f}' => 's',
            other => other,
        })
        .collect()
}

/// Canonical decomposition of the composed characters that realistically
/// occur in file names: Latin-1, Latin Extended-A, Greek tonos/dialytika
/// and the common Cyrillic pairs. Returns `(base, combining mark)`.
/// Characters outside these ranges key as themselves (still case-folded).
fn decompose_char(c: char) -> Option<(char, char)> {
    const GRAVE: char = '\u{300}';
    const ACUTE: char = '\u{301}';
    const CIRC: char = '\u{302}';
    const TILDE: char = '\u{303}';
    const MACRON: char = '\u{304}';
    const BREVE: char = '\u{306}';
    const DOT: char = '\u{307}';
    const DIAER: char = '\u{308}';
    const RING: char = '\u{30a}';
    const DACUTE: char = '\u{30b}';
    const CARON: char = '\u{30c}';
    const CEDILLA: char = '\u{327}';
    const OGONEK: char = '\u{328}';
    let (base, mark) = match c {
        '\u{c0}'..='\u{c5}' => (
            'A',
            [GRAVE, ACUTE, CIRC, TILDE, DIAER, RING][c as usize - 0xc0],
        ),
        '\u{c7}' => ('C', CEDILLA),
        '\u{c8}'..='\u{cb}' => ('E', [GRAVE, ACUTE, CIRC, DIAER][c as usize - 0xc8]),
        '\u{cc}'..='\u{cf}' => ('I', [GRAVE, ACUTE, CIRC, DIAER][c as usize - 0xcc]),
        '\u{d1}' => ('N', TILDE),
        '\u{d2}'..='\u{d6}' => ('O', [GRAVE, ACUTE, CIRC, TILDE, DIAER][c as usize - 0xd2]),
        '\u{d9}'..='\u{dc}' => ('U', [GRAVE, ACUTE, CIRC, DIAER][c as usize - 0xd9]),
        '\u{dd}' => ('Y', ACUTE),
        '\u{e0}'..='\u{e5}' => (
            'a',
            [GRAVE, ACUTE, CIRC, TILDE, DIAER, RING][c as usize - 0xe0],
        ),
        '\u{e7}' => ('c', CEDILLA),
        '\u{e8}'..='\u{eb}' => ('e', [GRAVE, ACUTE, CIRC, DIAER][c as usize - 0xe8]),
        '\u{ec}'..='\u{ef}' => ('i', [GRAVE, ACUTE, CIRC, DIAER][c as usize - 0xec]),
        '\u{f1}' => ('n', TILDE),
        '\u{f2}'..='\u{f6}' => ('o', [GRAVE, ACUTE, CIRC, TILDE, DIAER][c as usize - 0xf2]),
        '\u{f9}'..='\u{fc}' => ('u', [GRAVE, ACUTE, CIRC, DIAER][c as usize - 0xf9]),
        '\u{fd}' => ('y', ACUTE),
        '\u{ff}' => ('y', DIAER),
        // Latin Extended-A: (upper, lower) pairs in codepoint order with
        // their mark; bases are the ASCII letter each pair decorates.
        '\u{100}'..='\u{17f}' => {
            // One entry per (upper, lower) pair from U+0100; '\0' marks
            // pairs without a canonical decomposition (\u{110} \u{126}
            // \u{132} \u{138}).
            const PAIRS: &[(char, char)] = &[
                ('A', MACRON),
                ('A', BREVE),
                ('A', OGONEK),
                ('C', ACUTE),
                ('C', CIRC),
                ('C', DOT),
                ('C', CARON),
                ('D', CARON),
                ('\0', MACRON),
                ('E', MACRON),
                ('E', BREVE),
                ('E', DOT),
                ('E', OGONEK),
                ('E', CARON),
                ('G', CIRC),
                ('G', BREVE),
                ('G', DOT),
                ('G', CEDILLA),
                ('H', CIRC),
                ('\0', MACRON),
                ('I', TILDE),
                ('I', MACRON),
                ('I', BREVE),
                ('I', OGONEK),
                ('\0', MACRON),
                ('\0', MACRON),
                ('J', CIRC),
                ('K', CEDILLA),
                ('\0', MACRON),
            ];
            // Codepoints 0x100..=0x17F are mostly upper/lower pairs, with
            // a few singles (\u{130} \u{131} \u{138} \u{13f}..\u{142}
            // \u{14a} \u{14b} \u{152} \u{153} \u{166} \u{167}
            // \u{17f}) that decompose only where listed below.
            match c {
                '\u{130}' => ('I', DOT),
                '\u{139}' => ('L', ACUTE),
                '\u{13a}' => ('l', ACUTE),
                '\u{13b}' => ('L', CEDILLA),
                '\u{13c}' => ('l', CEDILLA),
                '\u{13d}' => ('L', CARON),
                '\u{13e}' => ('l', CARON),
                '\u{143}' => ('N', ACUTE),
                '\u{144}' => ('n', ACUTE),
                '\u{145}' => ('N', CEDILLA),
                '\u{146}' => ('n', CEDILLA),
                '\u{147}' => ('N', CARON),
                '\u{148}' => ('n', CARON),
                '\u{14c}' => ('O', MACRON),
                '\u{14d}' => ('o', MACRON),
                '\u{14e}' => ('O', BREVE),
                '\u{14f}' => ('o', BREVE),
                '\u{150}' => ('O', DACUTE),
                '\u{151}' => ('o', DACUTE),
                '\u{154}' => ('R', ACUTE),
                '\u{155}' => ('r', ACUTE),
                '\u{156}' => ('R', CEDILLA),
                '\u{157}' => ('r', CEDILLA),
                '\u{158}' => ('R', CARON),
                '\u{159}' => ('r', CARON),
                '\u{15a}' => ('S', ACUTE),
                '\u{15b}' => ('s', ACUTE),
                '\u{15c}' => ('S', CIRC),
                '\u{15d}' => ('s', CIRC),
                '\u{15e}' => ('S', CEDILLA),
                '\u{15f}' => ('s', CEDILLA),
                '\u{160}' => ('S', CARON),
                '\u{161}' => ('s', CARON),
                '\u{162}' => ('T', CEDILLA),
                '\u{163}' => ('t', CEDILLA),
                '\u{164}' => ('T', CARON),
                '\u{165}' => ('t', CARON),
                '\u{168}' => ('U', TILDE),
                '\u{169}' => ('u', TILDE),
                '\u{16a}' => ('U', MACRON),
                '\u{16b}' => ('u', MACRON),
                '\u{16c}' => ('U', BREVE),
                '\u{16d}' => ('u', BREVE),
                '\u{16e}' => ('U', RING),
                '\u{16f}' => ('u', RING),
                '\u{170}' => ('U', DACUTE),
                '\u{171}' => ('u', DACUTE),
                '\u{172}' => ('U', OGONEK),
                '\u{173}' => ('u', OGONEK),
                '\u{174}' => ('W', CIRC),
                '\u{175}' => ('w', CIRC),
                '\u{176}' => ('Y', CIRC),
                '\u{177}' => ('y', CIRC),
                '\u{178}' => ('Y', DIAER),
                '\u{179}' => ('Z', ACUTE),
                '\u{17a}' => ('z', ACUTE),
                '\u{17b}' => ('Z', DOT),
                '\u{17c}' => ('z', DOT),
                '\u{17d}' => ('Z', CARON),
                '\u{17e}' => ('z', CARON),
                _ => {
                    // Remaining pairs 0x100..=0x137 alternate upper/lower.
                    let idx = (c as usize - 0x100) / 2;
                    let (upper, mark) = *PAIRS.get(idx)?;
                    if upper == '\0' {
                        return None;
                    }
                    let base = if (c as u32).is_multiple_of(2) {
                        upper
                    } else {
                        upper.to_ascii_lowercase()
                    };
                    (base, mark)
                }
            }
        }
        // Greek tonos / dialytika.
        '\u{386}' => ('\u{391}', ACUTE),
        '\u{388}' => ('\u{395}', ACUTE),
        '\u{389}' => ('\u{397}', ACUTE),
        '\u{38a}' => ('\u{399}', ACUTE),
        '\u{38c}' => ('\u{39f}', ACUTE),
        '\u{38e}' => ('\u{3a5}', ACUTE),
        '\u{38f}' => ('\u{3a9}', ACUTE),
        '\u{3aa}' => ('\u{399}', DIAER),
        '\u{3ab}' => ('\u{3a5}', DIAER),
        '\u{3ac}' => ('\u{3b1}', ACUTE),
        '\u{3ad}' => ('\u{3b5}', ACUTE),
        '\u{3ae}' => ('\u{3b7}', ACUTE),
        '\u{3af}' => ('\u{3b9}', ACUTE),
        '\u{3ca}' => ('\u{3b9}', DIAER),
        '\u{3cb}' => ('\u{3c5}', DIAER),
        '\u{3cc}' => ('\u{3bf}', ACUTE),
        '\u{3cd}' => ('\u{3c5}', ACUTE),
        '\u{3ce}' => ('\u{3c9}', ACUTE),
        // Cyrillic breve / diaeresis pairs.
        '\u{400}' => ('\u{415}', GRAVE),
        '\u{401}' => ('\u{415}', DIAER),
        '\u{403}' => ('\u{413}', ACUTE),
        '\u{407}' => ('\u{406}', DIAER),
        '\u{40c}' => ('\u{41a}', ACUTE),
        '\u{40d}' => ('\u{418}', GRAVE),
        '\u{40e}' => ('\u{423}', BREVE),
        '\u{419}' => ('\u{418}', BREVE),
        '\u{439}' => ('\u{438}', BREVE),
        '\u{450}' => ('\u{435}', GRAVE),
        '\u{451}' => ('\u{435}', DIAER),
        '\u{453}' => ('\u{433}', ACUTE),
        '\u{457}' => ('\u{456}', DIAER),
        '\u{45c}' => ('\u{43a}', ACUTE),
        '\u{45d}' => ('\u{438}', GRAVE),
        '\u{45e}' => ('\u{443}', BREVE),
        _ => return None,
    };
    Some((base, mark))
}

/// Hangul syllable decomposition (algorithmic, Unicode Standard Annex #15).
fn decompose_hangul(c: char) -> Option<(char, char, Option<char>)> {
    let s = (c as u32).checked_sub(0xac00)?;
    if s >= 11172 {
        return None;
    }
    let lead = char::from_u32(0x1100 + s / 588)?;
    let vowel = char::from_u32(0x1161 + (s % 588) / 28)?;
    let tail = match s % 28 {
        0 => None,
        t => Some(char::from_u32(0x11a7 + t)?),
    };
    Some((lead, vowel, tail))
}

/// Inverse of [`decompose_char`] for one base + combining-mark pair, found
/// by scanning the (small) composed ranges; only runs when a name actually
/// carries a combining mark.
fn compose_pair(base: char, mark: char) -> Option<char> {
    (0xc0..=0x17f)
        .chain(0x370..=0x4ff)
        .filter_map(char::from_u32)
        .find(|&c| decompose_char(c) == Some((base, mark)))
}

/// Composes `name` towards NFC for the ranges [`decompose_char`] covers
/// plus Hangul jamo sequences, so a handed-out target name is the composed
/// spelling regardless of how the server encoded it.
fn compose_nfc(name: &str) -> String {
    if !name
        .chars()
        .any(|c| ('\u{300}'..='\u{36f}').contains(&c) || ('\u{1100}'..='\u{11ff}').contains(&c))
    {
        return name.to_string();
    }
    let mut out: Vec<char> = Vec::with_capacity(name.chars().count());
    for c in name.chars() {
        if ('\u{300}'..='\u{36f}').contains(&c)
            && let Some(&base) = out.last()
            && let Some(composed) = compose_pair(base, c)
        {
            if let Some(last) = out.last_mut() {
                *last = composed;
            }
            continue;
        }
        // Hangul: lead + vowel, then optional tail jamo.
        if let Some(&prev) = out.last() {
            let composed = if (0x1100..0x1113).contains(&(prev as u32))
                && (0x1161..0x1176).contains(&(c as u32))
            {
                char::from_u32(0xac00 + ((prev as u32 - 0x1100) * 21 + (c as u32 - 0x1161)) * 28)
            } else if (0xac00..0xd7a4).contains(&(prev as u32))
                && (prev as u32 - 0xac00).is_multiple_of(28)
                && (0x11a8..0x11c3).contains(&(c as u32))
            {
                char::from_u32(prev as u32 + (c as u32 - 0x11a7))
            } else {
                None
            };
            if let Some(composed) = composed {
                if let Some(last) = out.last_mut() {
                    *last = composed;
                }
                continue;
            }
        }
        out.push(c);
    }
    out.into_iter().collect()
}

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

/// LeanGet's own sidecar suffixes, appended to a target name for the partial
/// download, its resume metadata, and the finalization claim marker. A target
/// name ending in one of these would alias another download's sidecar (its
/// `.part` could be resumed into, swept, or deleted as that download's), so
/// sanitizing neutralizes the suffix instead of handing the name out as-is.
const LEANGET_SIDECAR_SUFFIXES: &[&str] = &[".leanget.part", ".leanget.meta", ".leanget.claim"];

/// True when `name` ends in a LeanGet sidecar suffix, ASCII-case-insensitively
/// (NTFS name lookup is case-insensitive, so `X.LEANGET.PART` aliases too).
fn has_leanget_sidecar_suffix(name: &str) -> bool {
    LEANGET_SIDECAR_SUFFIXES.iter().any(|suffix| {
        name.len() >= suffix.len()
            && name
                .get(name.len() - suffix.len()..)
                .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
    })
}

/// Resolves the best candidate filename from `Content-Disposition` (RFC 5987 `filename*=`
/// then `filename=`), an optional caller hint, or the URL path, then sanitizes it for Windows.
pub fn resolve_filename(
    content_disposition: Option<&str>,
    parsed_url: Option<&Url>,
    hint: Option<&str>,
) -> String {
    // A candidate that sanitizes away to the default name (empty, dots,
    // separators or format controls only) must not shadow a real hint/URL
    // name: fall through instead of returning `download.bin`. A candidate
    // that literally is `download.bin` still wins.
    let usable = |candidate: &str| -> Option<String> {
        let sanitized = sanitize_windows_filename(candidate);
        (sanitized != DEFAULT_FILENAME || candidate.trim().eq_ignore_ascii_case(DEFAULT_FILENAME))
            .then_some(sanitized)
    };
    if let Some(cd) = content_disposition
        && let Some(parsed_cd) = parse_content_disposition(cd)
        && let Some(name) = usable(&parsed_cd)
    {
        return name;
    }

    if let Some(h) = hint {
        let trimmed = h.trim();
        if !trimmed.is_empty()
            && let Some(name) = usable(trimmed)
        {
            return name;
        }
    }

    if let Some(parsed) = parsed_url
        && let Some(segments) = parsed.path_segments()
        && let Some(last) = segments.rev().find(|s| !s.is_empty())
    {
        let decoded = percent_decode_utf8(last);
        return sanitize_windows_filename(&strip_jsessionid_path_param(&decoded));
    }

    DEFAULT_FILENAME.to_string()
}

/// Strips a `;jsessionid=...` matrix parameter from a URL path segment
/// (`file.zip;jsessionid=ABC123` from session-rewriting servers), which is
/// session state, not part of the file name. Other matrix parameters are
/// kept verbatim; the parameter name matches ASCII-case-insensitively.
/// Only the URL branch of [`resolve_filename`] applies this: a
/// `Content-Disposition` or hint name containing `;` is a literal file name.
fn strip_jsessionid_path_param(segment: &str) -> std::borrow::Cow<'_, str> {
    let mut parts = segment.split(';');
    let Some(head) = parts.next() else {
        return std::borrow::Cow::Borrowed(segment);
    };
    let params: Vec<&str> = parts.collect();
    let is_jsessionid = |param: &&str| {
        param
            .split_once('=')
            .is_some_and(|(name, _)| name.eq_ignore_ascii_case("jsessionid"))
    };
    if !params.iter().any(is_jsessionid) {
        return std::borrow::Cow::Borrowed(segment);
    }
    let mut out = String::with_capacity(segment.len());
    out.push_str(head);
    for param in params.iter().filter(|param| !is_jsessionid(param)) {
        out.push(';');
        out.push_str(param);
    }
    std::borrow::Cow::Owned(out)
}

fn parse_content_disposition(header: &str) -> Option<String> {
    let mut filename_star: Option<String> = None;
    let mut filename_plain: Option<String> = None;
    // RFC 2231 continuations: `filename*0*=UTF-8''...`, `filename*1*=...`
    // (encoded segments) or `filename*0=...`, `filename*1=...` (plain).
    let mut segments: Vec<(usize, bool, String)> = Vec::new();

    for part in split_header_params(header) {
        let trimmed = part.trim();
        let Some((key, val)) = trimmed.split_once('=') else {
            continue;
        };
        let key_lower = key.trim().to_ascii_lowercase();
        let val_trimmed = val.trim();

        if key_lower == "filename*" {
            if let Some(decoded) = decode_filename_star_value(val_trimmed)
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
        } else if let Some(rest) = key_lower.strip_prefix("filename*") {
            let (digits, encoded) = match rest.strip_suffix('*') {
                Some(digits) => (digits, true),
                None => (rest, false),
            };
            if !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
                && let Ok(index) = digits.parse::<usize>()
                && index < 64
            {
                segments.push((index, encoded, val_trimmed.to_string()));
            }
        }
    }

    if filename_star.is_none() && !segments.is_empty() {
        filename_star = assemble_continuation(&segments);
    }
    filename_star.or(filename_plain)
}

/// Decodes one RFC 5987 `filename*` value: `charset'lang'percent-encoded`.
/// Whitespace around the charset/language separators and one pair of
/// surrounding quotes (balanced or a lone unbalanced quote) are tolerated,
/// as real servers emit all of those. An unsupported charset returns
/// `None` so the plain `filename` wins.
fn decode_filename_star_value(raw: &str) -> Option<String> {
    let unquoted = strip_matching_quotes(raw.trim());
    let (charset, encoded) = match unquoted.split_once('\'') {
        Some((charset, rest)) => match rest.split_once('\'') {
            Some((_, value_part)) => (charset.trim(), value_part.trim()),
            None => (charset.trim(), rest.trim()),
        },
        None => ("", unquoted.trim()),
    };
    decode_filename_star(charset, encoded)
}

/// Assembles RFC 2231 continuation segments in index order. The first
/// encoded segment carries the charset; later encoded segments are
/// percent-decoded under it, plain segments are taken literally (quotes
/// stripped). A gap in the indices or an undecodable first segment
/// rejects the whole continuation so plain `filename` can win.
fn assemble_continuation(segments: &[(usize, bool, String)]) -> Option<String> {
    let mut ordered: Vec<&(usize, bool, String)> = segments.iter().collect();
    ordered.sort_by_key(|(index, _, _)| *index);
    ordered.dedup_by_key(|(index, _, _)| *index);
    if ordered.first().map(|(index, _, _)| *index) != Some(0) {
        return None;
    }
    let mut charset = String::new();
    let mut out = String::new();
    for (expected, (index, encoded, value)) in ordered.iter().enumerate() {
        if *index != expected {
            return None;
        }
        if *encoded {
            if expected == 0 {
                let unquoted = strip_matching_quotes(value.trim());
                let (cs, rest) = unquoted.split_once('\'')?;
                charset = cs.trim().to_string();
                let encoded_part = match rest.split_once('\'') {
                    Some((_, value_part)) => value_part.trim(),
                    None => rest.trim(),
                };
                out.push_str(&decode_filename_star(&charset, encoded_part)?);
            } else {
                out.push_str(&decode_filename_star(
                    &charset,
                    strip_matching_quotes(value.trim()),
                )?);
            }
        } else {
            out.push_str(&unescape_quoted_pair(strip_matching_quotes(value.trim())));
        }
    }
    (!out.trim().is_empty()).then_some(out)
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
    } else if let Some(rest) = s.strip_prefix('"') {
        // Unbalanced opening quote (`filename="report.zip`): the quote is
        // framing, not part of the name.
        rest
    } else if let Some(rest) = s.strip_suffix('"') {
        rest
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
/// - Appends `_` if the name ends in a LeanGet sidecar suffix
///   (`.leanget.part`/`.meta`/`.claim`), so a target never aliases a sidecar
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
    // Hand out the composed (NFC) spelling: an NFD server name and its NFC
    // twin must not become two targets that collide on sync/normalizing
    // volumes (the dedup key decomposes, this keeps the name canonical).
    let composed = compose_nfc(trimmed);

    // Cap overly long filenames while preserving extension.
    let capped = cap_filename_len(&composed, MAX_FILENAME_UNITS);
    if capped.is_empty() {
        return DEFAULT_FILENAME.to_string();
    }
    // Neutralize a sidecar suffix after the cap (the cap itself can leave a
    // name ending in one): `x.zip.leanget.part` must not become a target
    // that aliases `x.zip`'s partial file. The appended `_` may take the
    // name one unit past the cap, like the reserved-name prefix below.
    let capped = if has_leanget_sidecar_suffix(&capped) {
        format!("{capped}_")
    } else {
        capped
    };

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
/// units, LeanGet sidecar suffix, reserved-device stem, or empty) returns
/// `true` and the caller runs the full sanitizer. The predicate mirrors
/// `sanitize_windows_filename` step for step: leaf extraction (a separator
/// makes the leaf a proper suffix), `trim`, char replacement, `trim_name_end`,
/// the UTF-16 length cap, the sidecar-suffix neutralization, and the reserved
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
    // Characters the sanitizer would replace with `_`, plus combining
    // marks / Hangul jamo it would compose into NFC.
    if raw.chars().any(|ch| {
        ch.is_control()
            || is_bidi_control(ch)
            || matches!(ch, '<' | '>' | ':' | '"' | '|' | '?' | '*')
            || ('\u{300}'..='\u{36f}').contains(&ch)
            || ('\u{1100}'..='\u{11ff}').contains(&ch)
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
    // Sidecar suffix: the sanitizer appends `_` to neutralize it.
    if has_leanget_sidecar_suffix(raw) {
        return true;
    }
    // Reserved device stem: `to_ascii_uppercase` in the sanitizer leaves
    // non-ASCII untouched, exactly like `eq_ignore_ascii_case` against the
    // ASCII/superscript reserved list, so no allocation is needed here.
    let stem = trim_name_end(raw.split('.').next().unwrap_or(raw));
    RESERVED_WINDOWS_NAMES
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

/// Unicode format controls (category Cf) and tag characters. A
/// server-chosen name such as `invoice<U+202E>fdp.exe` would otherwise be
/// shown as `invoiceexe.pdf` in the list and in Explorer (extension
/// spoofing), and invisible tag/format characters can make two different
/// names look identical. ZWNJ/ZWJ (U+200C/U+200D) stay: they are
/// legitimate in Arabic/Persian/Indic names.
fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{00AD}'
            | '\u{034F}'
            | '\u{061C}'
            | '\u{115F}'
            | '\u{1160}'
            | '\u{17B4}'
            | '\u{17B5}'
            | '\u{180B}'..='\u{180F}'
            | '\u{200B}'
            | '\u{200E}'
            | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{13438}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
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

/// Returns a collision-free target path in `dir`, checking disk files, LeanGet
/// sidecar siblings (`.leanget.part`/`.meta`/`.claim`), and an optional set of
/// in-memory reserved paths. A lone sidecar counts as taken: handing out its
/// target name would let a new download adopt, overwrite, or delete the
/// sidecar state of the download that left it behind.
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
/// taken-ness is a few hash lookups (name, name + each sidecar suffix)
/// instead of filesystem stats per candidate. `None` keeps the original probe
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
        let reserved_taken = || reserved_lower.contains(&ntfs_casefold_key(&p.to_string_lossy()));
        match disk_snapshot {
            Some(snapshot) => {
                reserved_taken()
                    || match p.file_name() {
                        Some(name) => snapshot_name_taken(snapshot, &name.to_string_lossy()),
                        None => path_or_sidecar_exists(p),
                    }
            }
            None => path_or_sidecar_exists(p) || reserved_taken(),
        }
    })
}

/// LG-R20-001: snapshot taken-ness for one candidate file name. The sidecar
/// checks mirror `part_path_for`/`meta_path_for`/`claim_path_for` (single
/// OsString suffix push on the NAME): `lower(name + suffix)` equals
/// `lower(name) + suffix` because every suffix is already lowercase ASCII.
/// Pure, so it is unit-testable without a filesystem.
fn snapshot_name_taken(snapshot: &HashSet<String>, file_name: &str) -> bool {
    let lower = ntfs_casefold_key(file_name);
    snapshot.contains(&lower)
        || LEANGET_SIDECAR_SUFFIXES
            .iter()
            .any(|suffix| snapshot.contains(&format!("{lower}{suffix}")))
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
    // Exhaustion must never hand back a name already proven taken: the
    // caller would adopt/overwrite that download's sidecars. A pid+counter
    // name with a nanosecond component is checked like every other
    // candidate; the loop only ends on a free name (each iteration is a
    // fresh name, so a taken one cannot repeat).
    loop {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let candidate = dir.join(format!("{safe_name}.{}.{nanos}", std::process::id()));
        if !is_taken(&candidate) {
            return candidate;
        }
    }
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

pub fn claim_path_for(target: &Path) -> PathBuf {
    with_derived_suffix(target, ".leanget.claim")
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

fn path_or_sidecar_exists(target: &Path) -> bool {
    // LG-039: symlink_metadata also sees broken symlinks, which exists()
    // reports as absent and would then be handed out as a free name. Every
    // sidecar counts, not just `.part`: a lone `.meta` would be adopted as
    // resume state and a lone `.claim` marker blocks finalization.
    // A metadata error other than NotFound (permission, transient lock)
    // proves nothing about absence: fail closed and count the name taken
    // instead of handing out a name whose sidecars could not be probed.
    let taken = |path: &Path| match std::fs::symlink_metadata(path) {
        Ok(_) => true,
        Err(err) => err.kind() != std::io::ErrorKind::NotFound,
    };
    taken(target)
        || taken(&part_path_for(target))
        || taken(&meta_path_for(target))
        || taken(&claim_path_for(target))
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
    fn ntfs_casefold_equates_sigma_and_long_s() {
        assert_eq!(
            ntfs_casefold_key("\u{39f}\u{3a3}.zip"),
            ntfs_casefold_key("\u{3bf}\u{3c2}.zip")
        );
        assert_eq!(
            ntfs_casefold_key("\u{17f}ecret.zip"),
            ntfs_casefold_key("Secret.zip")
        );
        let snapshot: HashSet<String> = [ntfs_casefold_key("\u{3bf}\u{3c2}.zip.leanget.part")]
            .into_iter()
            .collect();
        assert!(
            snapshot_name_taken(&snapshot, "\u{39f}\u{3a3}.zip"),
            "a sidecar under the sigma spelling must block the NTFS-alias name"
        );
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

    // A target name ending in a LeanGet sidecar suffix would alias another
    // download's `.part`/`.meta`/`.claim`; sanitizing neutralizes it with a
    // trailing `_` (case-insensitively, and after trailing dot/space trim).
    #[test]
    fn sanitize_neutralizes_leanget_sidecar_suffixes() {
        assert_eq!(
            sanitize_windows_filename("x.zip.leanget.part"),
            "x.zip.leanget.part_"
        );
        assert_eq!(
            sanitize_windows_filename("x.zip.leanget.meta"),
            "x.zip.leanget.meta_"
        );
        assert_eq!(
            sanitize_windows_filename("x.zip.leanget.claim"),
            "x.zip.leanget.claim_"
        );
        assert_eq!(
            sanitize_windows_filename("X.ZIP.LEANGET.PART"),
            "X.ZIP.LEANGET.PART_"
        );
        assert_eq!(
            sanitize_windows_filename("x.zip.leanget.part. "),
            "x.zip.leanget.part_"
        );
        assert_eq!(
            sanitize_windows_filename("dir/x.zip.leanget.meta"),
            "x.zip.leanget.meta_"
        );
        // Valid use: near-miss suffixes are untouched.
        assert_eq!(
            sanitize_windows_filename("x.zip.leanget.partial"),
            "x.zip.leanget.partial"
        );
        assert_eq!(sanitize_windows_filename("leanget.part"), "leanget.part");
        assert_eq!(sanitize_windows_filename("x.leanget.txt"), "x.leanget.txt");
        // The neutralized name is stable: sanitizing again changes nothing.
        let once = sanitize_windows_filename("x.zip.leanget.claim");
        assert_eq!(sanitize_windows_filename(&once), once);
    }

    // `;jsessionid=...` is session state in the URL path, not file name;
    // other matrix parameters and literal `;` in hint/CD names stay.
    #[test]
    fn resolve_strips_jsessionid_url_path_param() {
        assert_eq!(
            resolve_for_test(
                None,
                "https://example.com/files/report.zip;jsessionid=ABC123",
                None
            ),
            "report.zip"
        );
        assert_eq!(
            resolve_for_test(
                None,
                "https://example.com/dl/download;JSESSIONID=xyz789",
                None
            ),
            "download"
        );
        assert_eq!(
            resolve_for_test(
                None,
                "https://example.com/report.zip;version=2;jsessionid=ABC",
                None
            ),
            "report.zip;version=2"
        );
        assert_eq!(
            resolve_for_test(
                None,
                "https://example.com/report.zip;jsessionid=ABC;version=2",
                None
            ),
            "report.zip;version=2"
        );
        // Percent-encoded parameter is decoded first, then stripped.
        assert_eq!(
            resolve_for_test(
                None,
                "https://example.com/report.zip%3Bjsessionid%3DABC",
                None
            ),
            "report.zip"
        );
        // Valid use: other matrix parameters and hint names keep their `;`.
        assert_eq!(
            resolve_for_test(None, "https://example.com/report.zip;version=2", None),
            "report.zip;version=2"
        );
        assert_eq!(
            resolve_for_test(None, "https://example.com/x", Some("a;jsessionid=keep.zip")),
            "a;jsessionid=keep.zip"
        );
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

    // A lone `.meta` or `.claim` sidecar (no target, no `.part`) still
    // reserves its target name, exactly like a lone `.part` does.
    #[test]
    fn deduplicates_meta_and_claim_sidecars() {
        let dir =
            std::env::temp_dir().join(format!("leanget_dedup_sidecars_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");

        fs::write(meta_path_for(&dir.join("meta.zip")), b"meta").expect("write meta");
        assert_eq!(deduplicate_path(&dir, "meta.zip"), dir.join("meta (1).zip"));
        fs::write(claim_path_for(&dir.join("claim.zip")), b"claim").expect("write claim");
        assert_eq!(
            deduplicate_path(&dir, "claim.zip"),
            dir.join("claim (1).zip")
        );
        // Valid use: an unrelated name is still handed out as-is.
        assert_eq!(deduplicate_path(&dir, "free.zip"), dir.join("free.zip"));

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

    // LG-R20-001: snapshot taken-ness is by lowercased name or any of its
    // `.leanget.part`/`.meta`/`.claim` siblings; a miss is not
    // taken, which is exactly the probe-fallback signal for the caller.
    #[test]
    fn snapshot_name_taken_by_name_part_and_miss() {
        let snapshot: HashSet<String> = [
            "report.zip".to_string(),
            "data.bin.leanget.part".to_string(),
            "meta.bin.leanget.meta".to_string(),
            "claim.bin.leanget.claim".to_string(),
        ]
        .into_iter()
        .collect();
        assert!(snapshot_name_taken(&snapshot, "report.zip"));
        assert!(snapshot_name_taken(&snapshot, "REPORT.ZIP"));
        assert!(snapshot_name_taken(&snapshot, "data.bin"));
        assert!(snapshot_name_taken(&snapshot, "Data.BIN"));
        assert!(snapshot_name_taken(&snapshot, "meta.bin"));
        assert!(snapshot_name_taken(&snapshot, "CLAIM.BIN"));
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
        for sidecar in [
            "x.zip.leanget.part",
            "x.zip.leanget.meta",
            "x.zip.leanget.claim",
        ] {
            let sidecar_only: HashSet<String> = [sidecar.to_string()].into_iter().collect();
            assert_eq!(
                deduplicate_path_avoiding_snapshot(
                    dir,
                    "x.zip",
                    &HashSet::new(),
                    Some(&sidecar_only)
                ),
                dir.join("x (1).zip"),
                "sidecar {sidecar} must reserve x.zip"
            );
        }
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
            "x.zip.leanget.part",
            "x.zip.leanget.meta",
            "x.zip.leanget.claim",
            "X.ZIP.LEANGET.CLAIM",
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
    fn content_disposition_empty_or_default_falls_back_to_url() {
        // Empty / sanitizes-to-default CD names must not shadow the URL name.
        for cd in [
            "attachment; filename=\"\"",
            "attachment; filename=\"...\"",
            "attachment; filename*=UTF-8''%2E%2E%2E",
            "attachment",
        ] {
            assert_eq!(
                resolve_for_test(Some(cd), "https://example.com/real.zip", None),
                "real.zip",
                "{cd}"
            );
        }
        // A literal download.bin from the server still wins.
        assert_eq!(
            resolve_for_test(
                Some("attachment; filename=\"download.bin\""),
                "https://example.com/real.zip",
                None
            ),
            "download.bin"
        );
        // Hint that sanitizes away falls back to the URL too.
        assert_eq!(
            resolve_for_test(None, "https://example.com/real.zip", Some("...")),
            "real.zip"
        );
    }

    #[test]
    fn content_disposition_continuations_charset_spaces_and_unbalanced() {
        // RFC 2231 encoded continuations.
        assert_eq!(
            parse_content_disposition(
                "attachment; filename*0*=UTF-8''%C3%9Cber%20; filename*1*=%20Datei.zip"
            )
            .as_deref(),
            Some("Über  Datei.zip")
        );
        // Plain continuations, out of order.
        assert_eq!(
            parse_content_disposition(
                "attachment; filename*1=\"part2.zip\"; filename*0=\"part1-\""
            )
            .as_deref(),
            Some("part1-part2.zip")
        );
        // A gap rejects the continuation; plain filename wins.
        assert_eq!(
            parse_content_disposition(
                "attachment; filename=\"plain.zip\"; filename*1*=UTF-8''x.zip"
            )
            .as_deref(),
            Some("plain.zip")
        );
        // Charset/language whitespace and quoting variants.
        for cd in [
            "attachment; filename*= UTF-8 '' %C3%9C.zip",
            "attachment; filename*=\"UTF-8''%C3%9C.zip\"",
            "attachment; filename*=utf-8'de'%C3%9C.zip",
        ] {
            assert_eq!(
                parse_content_disposition(cd).as_deref(),
                Some("Ü.zip"),
                "{cd}"
            );
        }
        // Unbalanced quotes are framing, not name characters.
        assert_eq!(
            parse_content_disposition("attachment; filename=\"report.zip").as_deref(),
            Some("report.zip")
        );
        assert_eq!(
            parse_content_disposition("attachment; filename=report.zip\"").as_deref(),
            Some("report.zip")
        );
    }

    #[test]
    fn format_and_tag_characters_are_sanitized() {
        for ch in [
            '\u{00AD}',
            '\u{034F}',
            '\u{180E}',
            '\u{2063}',
            '\u{206A}',
            '\u{FFF9}',
            '\u{E0041}',
            '\u{E0001}',
            '\u{1D173}',
        ] {
            assert_eq!(
                sanitize_windows_filename(&format!("a{ch}b.txt")),
                "a_b.txt",
                "U+{:04X}",
                ch as u32
            );
        }
        // ZWNJ/ZWJ remain legitimate.
        assert_eq!(
            sanitize_windows_filename("a\u{200C}b.txt"),
            "a\u{200C}b.txt"
        );
    }

    #[test]
    fn nfc_nfd_spellings_sanitize_and_dedup_alike() {
        // NFD input is handed out composed (NFC).
        assert_eq!(
            sanitize_windows_filename("cafe\u{301}.zip"),
            "caf\u{e9}.zip"
        );
        assert_eq!(
            sanitize_windows_filename("\u{1100}\u{1161}.txt"),
            "\u{ac00}.txt"
        );
        // Dedup keys equate NFC/NFD and case variants.
        assert_eq!(
            ntfs_casefold_key("Caf\u{e9}.ZIP"),
            ntfs_casefold_key("cafe\u{301}.zip")
        );
        assert_eq!(
            ntfs_casefold_key("\u{ac00}.txt"),
            ntfs_casefold_key("\u{1100}\u{1161}.txt")
        );
        let dir = Path::new("C:\\leanget_nonexistent_nfd_dir");
        let snapshot: HashSet<String> =
            [ntfs_casefold_key("cafe\u{301}.zip")].into_iter().collect();
        assert!(snapshot_name_taken(&snapshot, "caf\u{e9}.zip"));
        assert_eq!(
            deduplicate_path_avoiding_snapshot(
                dir,
                "caf\u{e9}.zip",
                &HashSet::new(),
                Some(&snapshot)
            ),
            dir.join("caf\u{e9} (1).zip")
        );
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

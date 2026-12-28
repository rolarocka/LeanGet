use std::fs::File;
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use sha2::{Digest, Sha256};

/// Computes lowercase hex SHA-256 of `path` using a 256 KiB streaming buffer.
pub fn compute_sha256_hex(path: &Path) -> std::io::Result<String> {
    compute_sha256_hex_inner(path, None)
}

/// Like [`compute_sha256_hex`], but aborts with `Interrupted` as soon as `cancelled` is set
/// (checked between 256 KiB reads), so cancelling post-processing hashing is responsive even
/// on multi-gigabyte files (LG-011).
pub fn compute_sha256_hex_cancellable(
    path: &Path,
    cancelled: &AtomicBool,
) -> std::io::Result<String> {
    compute_sha256_hex_inner(path, Some(cancelled))
}

fn compute_sha256_hex_inner(
    path: &Path,
    cancelled: Option<&AtomicBool>,
) -> std::io::Result<String> {
    let mut file = File::open(path)?;
    Ok(compute_sha256_hex_reader_inner(&mut file, cancelled)?.0)
}

/// Computes lowercase hex SHA-256 of an already-open `reader` to EOF and returns it together
/// with the number of bytes read. Callers that already hold the one locked handle for an
/// operation (e.g. the staged update package, P1-1) hash through it instead of re-opening
/// by path, so the digest always describes that handle's file object.
pub fn compute_sha256_hex_from_reader<R: Read>(reader: &mut R) -> std::io::Result<(String, u64)> {
    compute_sha256_hex_reader_inner(reader, None)
}

fn compute_sha256_hex_reader_inner<R: Read>(
    reader: &mut R,
    cancelled: Option<&AtomicBool>,
) -> std::io::Result<(String, u64)> {
    let mut hasher = Sha256::new();
    let mut bytes_read: u64 = 0;
    // P-13: 256 KiB heap buffer (was 64 KiB on the stack) to cut read syscalls by 4x on large
    // post-processing files; the cancel flag is a plain poll, Relaxed is enough.
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        if cancelled.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "hashing cancelled",
            ));
        }
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        bytes_read = bytes_read.saturating_add(n as u64);
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    Ok((out, bytes_read))
}

/// Extracts a 64-character hex SHA-256 token from clipboard or text, normalized to lowercase.
///
/// Only an *unambiguous* token counts: two different digests in one text
/// (a checksum list for several files) bind to none of them, and a token
/// inside an `http(s)://` URL span (path segment, signed query value) is
/// part of that URL, never an expected digest for the file it names.
/// The same digest repeated is still one unambiguous value.
pub fn extract_sha256_from_text(text: &str) -> Option<String> {
    let url_spans = http_url_spans(text);
    let mut found: Option<String> = None;
    let mut token_start: Option<usize> = None;
    // Iterate with a sentinel separator so a trailing token is flushed.
    for (idx, ch) in text.char_indices().chain([(text.len(), ' ')]) {
        if ch.is_ascii_alphanumeric() {
            token_start.get_or_insert(idx);
            continue;
        }
        let Some(start) = token_start.take() else {
            continue;
        };
        let token = &text[start..idx];
        if token.len() != 64 || !token.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        if url_spans
            .iter()
            .any(|&(span_start, span_end)| start >= span_start && start < span_end)
        {
            continue;
        }
        let normalized = token.to_ascii_lowercase();
        match &found {
            None => found = Some(normalized),
            Some(previous) if *previous == normalized => {}
            Some(_) => return None,
        }
    }
    found
}

/// Byte spans of `http://` / `https://` URLs in `text` (scheme matched
/// ASCII-case-insensitively). A span ends at whitespace or a quote/bracket
/// delimiter that cannot be part of the pasted URL token.
fn http_url_spans(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut spans = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        let scheme_len =
            if bytes[i..].len() >= 8 && bytes[i..i + 8].eq_ignore_ascii_case(b"https://") {
                8
            } else if bytes[i..].len() >= 7 && bytes[i..i + 7].eq_ignore_ascii_case(b"http://") {
                7
            } else {
                i += 1;
                continue;
            };
        // A scheme glued to a preceding alphanumeric/`-`/`_` is part of a
        // longer word (e.g. `xhttps://`), not a URL start.
        if i > 0 && (bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'-' | b'_')) {
            i += 1;
            continue;
        }
        let mut end = i + scheme_len;
        while end < bytes.len() {
            let b = bytes[end];
            if b.is_ascii_whitespace() || matches!(b, b'"' | b'\'' | b'<' | b'>' | b'`') {
                break;
            }
            end += 1;
        }
        spans.push((i, end));
        i = end;
    }
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn cancellable_hash_aborts_when_flagged() {
        // LG-011: a preset cancel flag aborts before producing a digest.
        let dir = std::env::temp_dir().join(format!("leanget_sha_cancel_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("data.bin");
        fs::write(&file, vec![7u8; 1024 * 1024]).expect("write");

        let cancelled = AtomicBool::new(true);
        let err = compute_sha256_hex_cancellable(&file, &cancelled)
            .expect_err("cancelled hashing must fail");
        assert_eq!(err.kind(), std::io::ErrorKind::Interrupted);

        let released = AtomicBool::new(false);
        assert!(compute_sha256_hex_cancellable(&file, &released).is_ok());

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn computes_known_sha256_and_extracts_from_text() {
        let dir = std::env::temp_dir().join(format!("leanget_sha_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let file = dir.join("hello.txt");
        fs::write(&file, b"abc").expect("write");

        let digest = compute_sha256_hex(&file).expect("hash");
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let clip = format!("SHA256: {}  hello.txt", digest.to_ascii_uppercase());
        assert_eq!(extract_sha256_from_text(&clip), Some(digest));
        assert_eq!(extract_sha256_from_text("not a hash"), None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn extract_requires_one_unambiguous_token_outside_urls() {
        let a = "a".repeat(64);
        let b = "b".repeat(64);
        // One token, repeated identically (any case), is unambiguous.
        assert_eq!(
            extract_sha256_from_text(&format!("sha256: {a} again {}", a.to_ascii_uppercase())),
            Some(a.clone())
        );
        // Two different digests (checksum list) bind to neither file.
        assert_eq!(
            extract_sha256_from_text(&format!("{a} file1\n{b} file2")),
            None
        );
        // A digest-shaped path segment or signed query value is URL content.
        assert_eq!(
            extract_sha256_from_text(&format!("https://example.com/{a}/file.zip")),
            None
        );
        assert_eq!(
            extract_sha256_from_text(&format!("https://example.com/file.zip?token={a}")),
            None
        );
        // The same digest next to its URL still counts.
        assert_eq!(
            extract_sha256_from_text(&format!("https://example.com/file.zip\nSHA-256: {a}")),
            Some(a)
        );
        // A 65-char hex run is not a 64-char token with a spare digit.
        assert_eq!(extract_sha256_from_text(&"a".repeat(65)), None);
    }

    #[test]
    fn reader_hash_matches_path_hash_and_counts_bytes() {
        // P1-1: hashing through an already-open handle yields the same digest
        // as the path API and reports exactly the bytes consumed.
        let dir = std::env::temp_dir().join(format!("leanget_sha_reader_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("mkdir");
        let file_path = dir.join("data.bin");
        let contents = vec![7u8; 300_000];
        fs::write(&file_path, &contents).expect("write");

        let by_path = compute_sha256_hex(&file_path).expect("hash by path");
        let mut handle = File::open(&file_path).expect("open handle");
        let (by_handle, bytes) = compute_sha256_hex_from_reader(&mut handle).expect("hash handle");
        assert_eq!(by_handle, by_path);
        assert_eq!(bytes, contents.len() as u64);

        let _ = fs::remove_dir_all(&dir);
    }
}

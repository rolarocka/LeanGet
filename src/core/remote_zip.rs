use std::fs::{self, File, OpenOptions};
use std::future::Future;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_LENGTH, CONTENT_RANGE, DATE, ETAG, HeaderMap, IF_RANGE, LAST_MODIFIED,
    RANGE,
};
use reqwest::{Client, Response};
use tokio::sync::{mpsc, watch};

pub use crate::core::archive::ZoneMark;
use crate::core::archive::safe_archive_target;
use crate::core::filename::deduplicate_path;
use crate::core::http::{
    RedirectError, header_str, header_value_is_valid, parse_content_range,
    send_with_origin_guarded_redirects, strong_validator,
};
use crate::io::atomic_fs::rename_with_retry;

/// Maximum tail window fetched to locate EOCD + optional ZIP64 locator/EOCD.
const TAIL_FETCH_BYTES: u64 = 64 * 1024 + 98;
/// Upper bound on Central Directory size to protect memory on untrusted archives.
const MAX_CENTRAL_DIR_BYTES: u64 = 8 * 1024 * 1024;
/// Upper bound on parsed entries so a crafted archive cannot freeze the picker.
const MAX_CENTRAL_DIR_ENTRIES: usize = 10_000;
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
}

impl RemoteZipEntry {
    /// True when LeanGet can decompress this entry inside the selective extractor.
    pub fn is_selectable(&self) -> bool {
        !self.is_dir
            && !self.is_symlink
            && !self.name.is_empty()
            && self.flags & FLAG_ENCRYPTED == 0
            && matches!(self.method, METHOD_STORED | METHOD_DEFLATE)
            && self.compressed_size <= MAX_SELECTIVE_ENTRY_BYTES
            && self.uncompressed_size <= MAX_SELECTIVE_ENTRY_BYTES
    }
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
        folder: PathBuf,
        cause: Box<RemoteZipError>,
    },
    #[error("failed to write {0}: {1}")]
    Write(PathBuf, String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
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

/// Parses `(central_dir_offset, central_dir_size)` from the tail slice of a ZIP archive.
pub fn parse_central_dir_bounds(
    tail: &[u8],
    tail_offset: u64,
) -> Result<(u64, u64), RemoteZipError> {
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

    let cd_size_32 = read_u32_le(tail, eocd_pos + 12).ok_or(RemoteZipError::EocdNotFound)?;
    let cd_offset_32 = read_u32_le(tail, eocd_pos + 16).ok_or(RemoteZipError::EocdNotFound)?;

    // Check for ZIP64 EOCD Locator immediately preceding EOCD.
    if eocd_pos >= 20 && &tail[eocd_pos - 20..eocd_pos - 16] == b"PK\x06\x07" {
        let locator_pos = eocd_pos - 20;
        let zip64_eocd_abs =
            read_u64_le(tail, locator_pos + 8).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        if let Some(rel) = zip64_eocd_abs.checked_sub(tail_offset)
            && let Some(rel_usize) = usize::try_from(rel).ok()
            && let Some(record_end) = rel_usize.checked_add(56)
            && record_end <= tail.len()
            && &tail[rel_usize..rel_usize + 4] == b"PK\x06\x06"
        {
            let cd_size_64 = read_u64_le(tail, rel_usize + 40)
                .ok_or(RemoteZipError::MalformedCentralDirectory)?;
            let cd_offset_64 = read_u64_le(tail, rel_usize + 48)
                .ok_or(RemoteZipError::MalformedCentralDirectory)?;
            if cd_size_64 > MAX_CENTRAL_DIR_BYTES {
                return Err(RemoteZipError::CentralDirectoryTooLarge(cd_size_64));
            }
            return Ok((cd_offset_64, cd_size_64));
        }
    }

    // A `u32::MAX` sentinel without an in-window ZIP64 EOCD is malformed: the real values are not
    // available here, and treating the sentinel as a literal would read the wrong directory.
    if cd_size_32 == u32::MAX || cd_offset_32 == u32::MAX {
        return Err(RemoteZipError::MalformedCentralDirectory);
    }

    let cd_size = u64::from(cd_size_32);
    if cd_size > MAX_CENTRAL_DIR_BYTES {
        return Err(RemoteZipError::CentralDirectoryTooLarge(cd_size));
    }
    Ok((u64::from(cd_offset_32), cd_size))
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

fn parse_entries_from_central_dir_with_limit(
    cd_bytes: &[u8],
    max_entries: usize,
) -> Result<Vec<RemoteZipEntry>, RemoteZipError> {
    let mut entries = Vec::new();
    let mut pos = 0usize;

    while pos < cd_bytes.len() {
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
        let is_dir = name.ends_with('/');
        let version_made_by =
            read_u16_le(cd_bytes, pos + 4).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let external_attrs =
            read_u32_le(cd_bytes, pos + 38).ok_or(RemoteZipError::MalformedCentralDirectory)?;
        let is_symlink =
            (version_made_by >> 8) == 3 && (external_attrs >> 16) & 0o170000 == 0o120000;

        entries.push(RemoteZipEntry {
            name,
            compressed_size,
            uncompressed_size,
            is_dir,
            is_symlink,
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
    // values (CR/LF would panic or error-loop the request build).
    if let Some(validator) = validator
        && header_value_is_valid(validator)
    {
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
        let mut body: Vec<u8> = Vec::new();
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
fn ensure_same_archive(response: &Response, validator: Option<&str>) -> Result<(), RemoteZipError> {
    if validator.is_some() && response.status().as_u16() == 200 {
        return Err(RemoteZipError::ArchiveChanged);
    }
    ensure_partial_content(response)
}

fn validate_content_range(
    value: &str,
    expected_start: u64,
    expected_end: u64,
) -> Result<(), RemoteZipError> {
    let (start, end, _total) =
        parse_content_range_bounds(value).ok_or(RemoteZipError::InvalidContentRange)?;
    if start != expected_start || end != expected_end {
        return Err(RemoteZipError::ContentRangeMismatch {
            expected_start,
            expected_end,
        });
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
    let (response, offset, end, validator) = if is_suffix_range_refusal(suffix.status().as_u16()) {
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
        (tail, offset, end, validator)
    } else {
        ensure_partial_content(&suffix)?;
        let validator = response_validator(&suffix);
        let (offset, end, _) = content_range_of(&suffix)?;
        (suffix, offset, end, validator)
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
    } = fetch_tail(client, url, extra_headers, cancel).await?;

    let (cd_offset, cd_size) = parse_central_dir_bounds(&tail_bytes, tail_offset)?;
    if cd_size == 0 {
        return Ok(RemoteZipIndex {
            entries: Vec::new(),
            validator,
        });
    }
    let cd_end = cd_offset
        .checked_add(cd_size)
        .ok_or(RemoteZipError::MalformedCentralDirectory)?;

    if cd_offset >= tail_offset && cd_end <= tail_offset.saturating_add(tail_bytes.len() as u64) {
        let rel_start = (cd_offset - tail_offset) as usize;
        let rel_end = rel_start + cd_size as usize;
        let entries = parse_entries_from_central_dir(&tail_bytes[rel_start..rel_end])?;
        return Ok(RemoteZipIndex { entries, validator });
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
    validate_content_range(cr2, cd_offset, expected_end)?;
    let cd_bytes = read_response_body(resp2, cd_size, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(cd_size, cd_bytes.len())?;
    let entries = parse_entries_from_central_dir(&cd_bytes)?;
    Ok(RemoteZipIndex { entries, validator })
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
            let mut decoder = flate2::read::DeflateDecoder::new(compressed)
                .take(entry.uncompressed_size.saturating_add(1));
            decoder.read_to_end(&mut out)?;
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

async fn fetch_range(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    start: u64,
    end_inclusive: u64,
    validator: Option<&str>,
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
    validate_content_range(header, start, end_inclusive)?;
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
            cancel,
        )
        .await?
    };
    validate_local_header(entry, &header, &local_name)?;
    let start = entry
        .local_header_offset
        .checked_add(payload_offset)
        .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
    if entry.compressed_size == 0 {
        return Err(RemoteZipError::MalformedLocalHeader(entry.name.clone()));
    }
    let end = start
        .checked_add(entry.compressed_size - 1)
        .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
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
    validate_content_range(header, start, end)?;
    Ok((resp, expected))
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
    cancel: &watch::Receiver<()>,
) -> Result<Vec<u8>, RemoteZipError> {
    if entry.compressed_size == 0 {
        if entry.flags & FLAG_ENCRYPTED != 0 {
            return Err(RemoteZipError::EncryptedEntry(entry.name.clone()));
        }
        return Ok(Vec::new());
    }
    let (response, expected) =
        open_entry_payload(client, url, extra_headers, entry, validator, cancel).await?;
    let body = read_response_body(response, expected, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(expected, body.len())?;
    Ok(body)
}

/// Where selected entries are written, and the Mark-of-the-Web each of them receives.
#[derive(Debug, Clone, Copy)]
pub struct ExtractDestination<'a> {
    pub root: &'a Path,
    pub zone: Option<&'a ZoneMark>,
}

/// A bounded bridge from the async HTTP stream to the blocking extraction thread. Backpressure
/// comes from the channel capacity, so peak memory stays at a few chunks instead of the whole
/// compressed and uncompressed entry.
struct ChannelReader {
    rx: mpsc::Receiver<Result<Vec<u8>, RemoteZipError>>,
    pending: Vec<u8>,
    pos: usize,
    terminal: Option<RemoteZipError>,
}

impl ChannelReader {
    fn new(rx: mpsc::Receiver<Result<Vec<u8>, RemoteZipError>>) -> Self {
        Self {
            rx,
            pending: Vec::new(),
            pos: 0,
            terminal: None,
        }
    }

    fn take_terminal(&mut self) -> Option<RemoteZipError> {
        self.terminal.take()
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
            self.pending.clear();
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

fn copy_stored<R: Read>(
    entry: &RemoteZipEntry,
    reader: &mut R,
    file: &mut File,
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

fn copy_deflated<R: Read>(
    entry: &RemoteZipEntry,
    reader: &mut R,
    file: &mut File,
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
    Ok(crc.sum())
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
fn claim_write_target(parent: &Path, target: &Path) -> Result<PathBuf, RemoteZipError> {
    let mut candidate = target.to_path_buf();
    for _ in 0..1000 {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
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
    target: PathBuf,
    zone: Option<&ZoneMark>,
    rx: mpsc::Receiver<Result<Vec<u8>, RemoteZipError>>,
) -> Result<PathBuf, RemoteZipError> {
    let parent = target
        .parent()
        .ok_or_else(|| RemoteZipError::Write(target.clone(), "missing parent".to_string()))?;
    // Checked creation (same helper as local archives): a junction planted
    // inside the destination must not redirect the writes outside the root.
    crate::core::archive::create_dir_all_checked(dest_root, parent)
        .map_err(|err| RemoteZipError::Write(target.clone(), err))?;
    // LG-008: deliberately no 'exists()' deduplication here — that check raced the
    // stream below and the final rename could overwrite a file created in the
    // meantime. The final name is claimed atomically at publish time instead.
    let mut tmp = entry_temp_path(&target);
    let mut claimed: Option<PathBuf> = None;

    let outcome = (|| -> Result<(), RemoteZipError> {
        // LG-027: create the temp file exclusively; a pre-planted symlink at the predictable
        // tmp name fails closed by retrying under a fresh sequence number, never by
        // following/truncating the planted target.
        let mut file = None;
        for _ in 0..100 {
            match OpenOptions::new().write(true).create_new(true).open(&tmp) {
                Ok(created) => {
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
        let mut reader = ChannelReader::new(rx);
        let crc = if entry.compressed_size == 0 && entry.uncompressed_size == 0 {
            // Empty deflate streams are valid ZIP entries; do not feed the decoder a zero-length
            // stream it may reject.
            Ok(0)
        } else {
            match entry.method {
                METHOD_STORED => copy_stored(entry, &mut reader, &mut file),
                METHOD_DEFLATE => copy_deflated(entry, &mut reader, &mut file),
                other => Err(RemoteZipError::UnsupportedCompression(other)),
            }
        };
        if let Some(terminal) = reader.take_terminal() {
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
        file.flush()?;
        file.sync_data()?;
        drop(file);
        // Mark before the rename, so a crash cannot publish an unmarked file. A failure is
        // logged (LG-022), not fatal: non-NTFS targets cannot carry ADS.
        if let Some(zone) = zone
            && let Err(_err) = zone.apply(&tmp)
        {
            std::thread::sleep(std::time::Duration::from_millis(100));
            if let Err(err) = zone.apply(&tmp) {
                let executable = crate::io::atomic_fs::is_executable_extension(&target);
                if executable {
                    return Err(RemoteZipError::Write(
                        target.clone(),
                        format!("Mark-of-the-Web could not be applied: {err}"),
                    ));
                }
                crate::io::diag::note(&format!(
                    "Mark-of-the-Web skipped for {}: {err}",
                    tmp.display()
                ));
            }
        }
        // LG-008: claim the final name atomically ('create_new' placeholder) at publish
        // time. A file created at the target while streaming exists by now, so the
        // claim deduplicates around it; the rename only ever replaces our own
        // placeholder, never a foreign file.
        let claimed_path = claim_write_target(parent, &target)?;
        claimed = Some(claimed_path.clone());
        rename_with_retry(&tmp, &claimed_path)
            .map_err(|err| RemoteZipError::Write(claimed_path.clone(), err.to_string()))?;
        Ok(())
    })();

    if outcome.is_err() {
        let _ = fs::remove_file(&tmp);
        // Remove only the placeholder this call claimed (never a foreign file).
        if let Some(path) = &claimed {
            let _ = fs::remove_file(path);
        }
        return outcome.map(|()| target);
    }
    Ok(claimed.unwrap_or(target))
}

async fn stream_entry_payload(
    response: Response,
    expected_len: u64,
    body_timeout: Duration,
    cancel: &watch::Receiver<()>,
    tx: mpsc::Sender<Result<Vec<u8>, RemoteZipError>>,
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
            if chunk_tx.send(Ok(chunk.to_vec())).await.is_err() {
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
pub async fn extract_entry(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    destination: ExtractDestination<'_>,
    validator: Option<&str>,
    cancel: &watch::Receiver<()>,
) -> Result<PathBuf, RemoteZipError> {
    let ExtractDestination {
        root: dest_root,
        zone,
    } = destination;
    if entry.is_symlink {
        return Err(RemoteZipError::SymlinkEntry(entry.name.clone()));
    }
    let target = safe_archive_target(dest_root, Path::new(&entry.name))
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

    let (tx, rx) = mpsc::channel(4);
    let owned_entry = entry.clone();
    let owned_zone = zone.cloned();
    let owned_dest_root = dest_root.to_path_buf();
    let blocking = tokio::task::spawn_blocking(move || {
        write_entry_from_stream(
            &owned_entry,
            &owned_dest_root,
            target,
            owned_zone.as_ref(),
            rx,
        )
    });

    if entry.compressed_size == 0 {
        drop(tx);
    } else {
        match open_entry_payload(client, url, extra_headers, entry, validator, cancel).await {
            Ok((response, expected)) => {
                stream_entry_payload(response, expected, ZIP_BODY_TIMEOUT, cancel, tx).await;
            }
            Err(err) => {
                let _ = tx.send(Err(err)).await;
            }
        }
    }

    blocking
        .await
        .map_err(|err| RemoteZipError::Io(std::io::Error::other(err.to_string())))?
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
pub async fn extract_entries(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entries: &[RemoteZipEntry],
    destination: ExtractDestination<'_>,
    validator: Option<&str>,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<PathBuf>, RemoteZipError> {
    check_extraction_budget(entries, MAX_SELECTIVE_TOTAL_BYTES)?;
    let mut written = Vec::new();
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        let extracted = extract_entry(
            client,
            url,
            extra_headers,
            entry,
            destination,
            validator,
            cancel,
        )
        .await;
        match extracted {
            Ok(path) => written.push(path),
            Err(cause) if written.is_empty() => return Err(cause),
            // Earlier files passed their checks and stay; the caller has to hear about them.
            Err(cause) => {
                return Err(RemoteZipError::PartialExtraction {
                    kept: written.len(),
                    folder: destination.root.to_path_buf(),
                    cause: Box::new(cause),
                });
            }
        }
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    use super::*;

    fn build_sample_zip() -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buf);
            let stored =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
            let deflated =
                SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            writer.add_directory("docs/", stored).unwrap();
            writer.start_file("docs/readme.txt", deflated).unwrap();
            writer.write_all(b"Hello LeanGet Remote ZIP!").unwrap();
            writer.start_file("bin/tool.bin", stored).unwrap();
            writer.write_all(&vec![0xAB; 4096]).unwrap();
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    fn sample_entries(archive: &[u8]) -> Vec<RemoteZipEntry> {
        let total = archive.len() as u64;
        let tail_start = total.saturating_sub(256);
        let tail = &archive[tail_start as usize..];
        let (cd_offset, cd_size) = parse_central_dir_bounds(tail, tail_start).unwrap();
        let cd_end = (cd_offset + cd_size) as usize;
        parse_entries_from_central_dir(&archive[cd_offset as usize..cd_end]).unwrap()
    }

    /// Serves the byte range that `fetch_entry_compressed` would request over HTTP.
    fn slice(archive: &[u8], start: u64, end_inclusive: u64) -> Vec<u8> {
        archive[start as usize..=end_inclusive as usize].to_vec()
    }

    #[test]
    fn parses_entries_from_tail_and_central_dir_without_payload() {
        let archive = build_sample_zip();
        let entries = sample_entries(&archive);

        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "docs/");
        assert!(entries[0].is_dir);
        assert_eq!(entries[1].name, "docs/readme.txt");
        assert_eq!(entries[1].uncompressed_size, 25);
        assert_eq!(entries[1].method, 8);
        assert!(entries[1].local_header_offset < archive.len() as u64);
        assert_eq!(entries[2].name, "bin/tool.bin");
        assert_eq!(entries[2].uncompressed_size, 4096);
        assert_eq!(entries[2].method, 0);
        assert!(entries[2].is_selectable());
    }

    #[test]
    fn legacy_names_decode_as_cp437_and_utf8_flag_wins() {
        // 0x84 is 'ä' in CP437; without the UTF-8 flag the name is legacy.
        assert_eq!(decode_zip_name(b"M\x84dchen.txt", 0), "Mädchen.txt");
        assert_eq!(
            decode_zip_name("Mädchen.txt".as_bytes(), FLAG_UTF8_NAME),
            "Mädchen.txt"
        );
        // Valid UTF-8 without the flag (writers that omit it) stays UTF-8.
        assert_eq!(decode_zip_name("Mädchen.txt".as_bytes(), 0), "Mädchen.txt");
        assert_eq!(decode_zip_name(b"plain.txt", 0), "plain.txt");
    }

    #[test]
    fn local_header_must_match_the_central_directory_entry() {
        let archive = build_sample_zip();
        let entries = sample_entries(&archive);
        let entry = &entries[1];
        let header = slice(
            &archive,
            entry.local_header_offset,
            entry.local_header_offset + LOCAL_HEADER_LEN as u64 - 1,
        );
        let name_start = entry.local_header_offset + LOCAL_HEADER_LEN as u64;
        let local_name = slice(
            &archive,
            name_start,
            name_start + entry.name.len() as u64 - 1,
        );
        assert!(validate_local_header(entry, &header, &local_name).is_ok());

        // Wrong name, wrong method and wrong flags are each refused.
        assert!(validate_local_header(entry, &header, b"docs/other.txt").is_err());
        let mut bad_method = header.clone();
        bad_method[8] ^= 0xFF;
        assert!(validate_local_header(entry, &bad_method, &local_name).is_err());
        let mut bad_flags = header;
        bad_flags[6] ^= 0x01;
        assert!(validate_local_header(entry, &bad_flags, &local_name).is_err());
    }

    #[test]
    fn selective_range_extraction_round_trips_deflated_and_stored_entries() {
        let archive = build_sample_zip();
        let entries = sample_entries(&archive);

        let decode = |entry: &RemoteZipEntry| {
            let header = slice(
                &archive,
                entry.local_header_offset,
                entry.local_header_offset + LOCAL_HEADER_LEN as u64 - 1,
            );
            let payload_offset = local_payload_offset(&header, &entry.name).unwrap();
            let start = entry.local_header_offset + payload_offset;
            let compressed = slice(
                &archive,
                start,
                start + entry.compressed_size.saturating_sub(1),
            );
            decompress_entry(entry, &compressed).unwrap()
        };

        assert_eq!(decode(&entries[1]), b"Hello LeanGet Remote ZIP!");
        assert_eq!(decode(&entries[2]), vec![0xABu8; 4096]);
    }

    #[test]
    fn rejects_encrypted_unsupported_and_oversized_entries() {
        let mut entry = sample_entries(&build_sample_zip()).remove(2);
        entry.flags |= FLAG_ENCRYPTED;
        assert!(matches!(
            decompress_entry(&entry, &[]),
            Err(RemoteZipError::EncryptedEntry(_))
        ));
        assert!(!entry.is_selectable());

        entry.flags = 0;
        entry.method = 12;
        assert!(matches!(
            decompress_entry(&entry, &[]),
            Err(RemoteZipError::UnsupportedCompression(12))
        ));
        assert!(!entry.is_selectable());

        entry.method = METHOD_STORED;
        entry.uncompressed_size = MAX_SELECTIVE_ENTRY_BYTES + 1;
        assert!(!entry.is_selectable());
        assert!(matches!(
            decompress_entry(&entry, &[]),
            Err(RemoteZipError::EntryTooLarge(_, _))
        ));
    }

    #[test]
    fn size_mismatch_and_bad_local_header_are_rejected() {
        let entries = sample_entries(&build_sample_zip());
        let stored = &entries[2];

        let mut lying = stored.clone();
        lying.uncompressed_size = 1;
        assert!(matches!(
            decompress_entry(&lying, &vec![0u8; stored.compressed_size as usize]),
            Err(RemoteZipError::EntrySizeMismatch(_, _, _))
        ));

        assert!(matches!(
            local_payload_offset(b"not a local header", "x"),
            Err(RemoteZipError::MalformedLocalHeader(_))
        ));
    }

    #[test]
    fn a_flipped_byte_fails_the_crc_check_for_stored_and_deflated_entries() {
        let stored = sample_entries(&build_sample_zip()).remove(2);
        let mut payload = vec![0xABu8; 4096];
        assert_eq!(decompress_entry(&stored, &payload).unwrap(), payload);
        payload[100] ^= 0x01;
        assert!(matches!(
            decompress_entry(&stored, &payload),
            Err(RemoteZipError::CrcMismatch { .. })
        ));

        // Level 0 emits a literal deflate block, so a flipped payload byte still inflates.
        let plain = b"literal deflate block payload";
        let mut encoder =
            flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::none());
        encoder.write_all(plain).unwrap();
        let mut compressed = encoder.finish().unwrap();
        let mut crc = flate2::Crc::new();
        crc.update(plain);
        let deflated = RemoteZipEntry {
            method: METHOD_DEFLATE,
            compressed_size: compressed.len() as u64,
            uncompressed_size: plain.len() as u64,
            crc32: crc.sum(),
            ..stored
        };
        assert_eq!(decompress_entry(&deflated, &compressed).unwrap(), plain);
        let at = compressed
            .windows(7)
            .position(|window| window == b"literal")
            .expect("literal bytes");
        compressed[at] ^= 0x01;
        assert!(matches!(
            decompress_entry(&deflated, &compressed),
            Err(RemoteZipError::CrcMismatch { .. })
        ));
    }

    #[test]
    fn eocd_with_signature_inside_comment_is_found_at_exact_end() {
        let mut tail = vec![0u8; 22];
        tail[0..4].copy_from_slice(b"PK\x05\x06");
        tail[12..16].copy_from_slice(&5u32.to_le_bytes());
        tail[16..20].copy_from_slice(&3u32.to_le_bytes());
        let comment = b"note PK\x05\x06 inside comment";
        tail[20..22].copy_from_slice(&(comment.len() as u16).to_le_bytes());
        tail.extend_from_slice(comment);
        assert_eq!(parse_central_dir_bounds(&tail, 0).unwrap(), (3, 5));
    }

    #[test]
    fn content_range_bounds_accept_case_insensitive_unit_and_star_total() {
        assert_eq!(
            parse_content_range_bounds("Bytes 10-19/*"),
            Some((10, 19, None))
        );
        assert_eq!(
            parse_content_range_bounds("bytes 10-19/100"),
            Some((10, 19, Some(100)))
        );
        assert_eq!(parse_content_range_bounds("bytes 10-9/100"), None);
        assert_eq!(parse_content_range_bounds("items 10-19/100"), None);
    }

    #[test]
    fn rejects_missing_eocd() {
        let err = parse_central_dir_bounds(b"not a zip file", 0).unwrap_err();
        assert!(matches!(err, RemoteZipError::EocdNotFound));
    }

    #[test]
    fn zip64_sentinel_without_in_window_zip64_eocd_is_malformed() {
        // Minimal 22-byte EOCD with a `u32::MAX` central-directory offset and no ZIP64 locator.
        let mut eocd = vec![0u8; 22];
        eocd[0..4].copy_from_slice(b"PK\x05\x06");
        eocd[12..16].copy_from_slice(&1u32.to_le_bytes());
        eocd[16..20].copy_from_slice(&u32::MAX.to_le_bytes());

        assert!(matches!(
            parse_central_dir_bounds(&eocd, 0).unwrap_err(),
            RemoteZipError::MalformedCentralDirectory
        ));
    }

    #[test]
    fn truncated_and_malformed_zip_metadata_is_rejected_without_panicking() {
        // Signature present, but fewer than the 22 fixed EOCD bytes follow it.
        let mut short_eocd = b"PK\x05\x06".to_vec();
        short_eocd.extend_from_slice(&[0u8; 10]);
        assert!(matches!(
            parse_central_dir_bounds(&short_eocd, 0).unwrap_err(),
            RemoteZipError::EocdNotFound
        ));

        // Central-directory signature with a truncated fixed header.
        let mut short_cd = CD_HEADER_SIG.to_vec();
        short_cd.extend_from_slice(&[0u8; 10]);
        assert!(matches!(
            parse_entries_from_central_dir(&short_cd).unwrap_err(),
            RemoteZipError::MalformedCentralDirectory
        ));

        // A declared name length that runs past the central-directory buffer.
        let mut overlong_name = vec![0u8; CD_FIXED_LEN];
        overlong_name[0..4].copy_from_slice(CD_HEADER_SIG);
        overlong_name[28..30].copy_from_slice(&10u16.to_le_bytes());
        overlong_name.extend_from_slice(b"ab");
        assert!(matches!(
            parse_entries_from_central_dir(&overlong_name).unwrap_err(),
            RemoteZipError::MalformedCentralDirectory
        ));

        // ZIP64 sentinel sizes with a too-short ZIP64 extra field.
        let mut short_zip64 = vec![0u8; CD_FIXED_LEN];
        short_zip64[0..4].copy_from_slice(CD_HEADER_SIG);
        short_zip64[20..24].copy_from_slice(&1u32.to_le_bytes());
        short_zip64[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        short_zip64[30..32].copy_from_slice(&8u16.to_le_bytes());
        short_zip64[42..46].copy_from_slice(&1u32.to_le_bytes());
        short_zip64.extend_from_slice(&[0x01, 0x00, 0x04, 0x00, 0, 0, 0, 0]);
        assert!(matches!(
            parse_entries_from_central_dir(&short_zip64).unwrap_err(),
            RemoteZipError::MalformedCentralDirectory
        ));

        // A ZIP64 sentinel without any ZIP64 extra field is malformed, not a literal 4 GiB.
        let mut missing_zip64 = vec![0u8; CD_FIXED_LEN];
        missing_zip64[0..4].copy_from_slice(CD_HEADER_SIG);
        missing_zip64[24..28].copy_from_slice(&u32::MAX.to_le_bytes());
        missing_zip64[30..32].copy_from_slice(&0u16.to_le_bytes());
        assert!(matches!(
            parse_entries_from_central_dir(&missing_zip64).unwrap_err(),
            RemoteZipError::MalformedCentralDirectory
        ));
    }

    #[test]
    fn total_extraction_budget_is_enforced_across_selected_entries() {
        let mut first = sample_entries(&build_sample_zip()).remove(2);
        first.uncompressed_size = 100;
        let mut second = first.clone();
        second.uncompressed_size = 100;

        assert!(matches!(
            check_extraction_budget(&[first.clone(), second.clone()], 150).unwrap_err(),
            RemoteZipError::ExtractionBudgetExceeded(150)
        ));
        assert!(check_extraction_budget(&[first, second], 200).is_ok());
    }

    #[test]
    fn central_directory_entry_cap_is_enforced() {
        let archive = build_sample_zip();
        let total = archive.len() as u64;
        let tail_start = total.saturating_sub(256);
        let (cd_offset, cd_size) =
            parse_central_dir_bounds(&archive[tail_start as usize..], tail_start).unwrap();
        let cd = &archive[cd_offset as usize..(cd_offset + cd_size) as usize];

        assert_eq!(
            parse_entries_from_central_dir_with_limit(cd, 2)
                .unwrap_err()
                .to_string(),
            "ZIP central directory has too many entries (limit 2)"
        );
        assert_eq!(
            parse_entries_from_central_dir_with_limit(cd, 3)
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn content_range_must_match_the_requested_slice() {
        assert!(validate_content_range("bytes 10-19/100", 10, 19).is_ok());
        assert!(matches!(
            validate_content_range("bytes 0-19/100", 10, 19),
            Err(RemoteZipError::ContentRangeMismatch { .. })
        ));
        assert!(matches!(
            validate_content_range("bytes 10-18/100", 10, 19),
            Err(RemoteZipError::ContentRangeMismatch { .. })
        ));
        assert!(matches!(
            validate_content_range("nonsense", 10, 19),
            Err(RemoteZipError::InvalidContentRange)
        ));
    }

    #[tokio::test]
    async fn cancellation_wins_over_a_pending_request() {
        let (cancel_tx, cancel) = watch::channel(());
        cancel_tx.send_replace(());
        let err = with_cancel(
            &cancel,
            std::future::pending::<Result<(), RemoteZipError>>(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RemoteZipError::Cancelled));
    }

    #[tokio::test]
    async fn stalled_header_wait_is_bounded() {
        use tokio::io::AsyncReadExt;
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let (_cancel_tx, cancel) = watch::channel(());
        let err = send_range_request(
            &Client::new(),
            &format!("http://{addr}/stall.zip"),
            &HeaderMap::new(),
            "bytes=0-9".to_string(),
            None,
            Duration::from_millis(200),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(
            err,
            RemoteZipError::Timeout("HTTP response headers")
        ));
        server.abort();
    }

    #[tokio::test]
    async fn stalled_body_read_is_bounded() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 10\r\nConnection: close\r\n\r\nabc",
                )
                .await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        });

        let client = Client::new();
        let url = format!("http://{addr}/stall.zip");
        let (_cancel_tx, cancel) = watch::channel(());
        let response = send_range_request(
            &client,
            &url,
            &HeaderMap::new(),
            "bytes=0-9".to_string(),
            None,
            Duration::from_millis(500),
            &cancel,
        )
        .await
        .expect("headers arrive");
        let err = read_response_body(response, 10, Duration::from_millis(200), &cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, RemoteZipError::Timeout("HTTP response body")));
        server.abort();
    }

    #[tokio::test]
    async fn slow_but_progressing_body_survives_past_the_total_budget() {
        // LG-003: the body timeout is an idle timeout per chunk, not a total budget. Ten
        // one-byte chunks arrive every 60 ms (600 ms total) against a 200 ms budget; only
        // per-chunk resets let this healthy-but-slow body through.
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0",
                )
                .await;
            for byte in b"123456789" {
                tokio::time::sleep(Duration::from_millis(60)).await;
                if stream.write_all(&[*byte]).await.is_err() {
                    break;
                }
                let _ = stream.flush().await;
            }
        });

        let client = Client::new();
        let url = format!("http://{addr}/drip.zip");
        let (_cancel_tx, cancel) = watch::channel(());
        let response = send_range_request(
            &client,
            &url,
            &HeaderMap::new(),
            "bytes=0-9".to_string(),
            None,
            Duration::from_secs(2),
            &cancel,
        )
        .await
        .expect("headers arrive");
        let body = read_response_body(response, 10, Duration::from_millis(200), &cancel)
            .await
            .expect("progressing body must not hit a total timeout");
        assert_eq!(body, b"0123456789");
        server.abort();
    }

    /// Spawns a one-shot server that answers the first request with `response_bytes` and then
    /// holds the connection open, returning its `127.0.0.1` address.
    async fn spawn_one_shot_server(
        response_bytes: Vec<u8>,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream.write_all(&response_bytes).await;
            tokio::time::sleep(Duration::from_secs(2)).await;
        });
        (addr, handle)
    }

    #[tokio::test]
    async fn content_length_over_expected_is_rejected_before_buffering_the_body() {
        // 32 MiB payload advertised with a 100-byte Content-Range span. The early Content-Length
        // check must reject it without reading (and buffering) the whole body.
        let mut response = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-99/1000000\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            32 * 1024 * 1024
        )
        .into_bytes();
        response.extend(std::iter::repeat_n(0u8, 32 * 1024 * 1024));
        let (addr, server) = spawn_one_shot_server(response).await;

        let client = Client::new();
        let (_cancel_tx, cancel) = watch::channel(());
        let resp = send_range_request(
            &client,
            &format!("http://{addr}/big.zip"),
            &HeaderMap::new(),
            "bytes=0-99".to_string(),
            None,
            Duration::from_secs(2),
            &cancel,
        )
        .await
        .expect("headers arrive");
        let err = read_response_body(resp, 100, Duration::from_secs(2), &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(err, RemoteZipError::BodyLengthMismatch { expected: 100, actual } if actual > 100),
            "{err}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn streamed_body_without_content_length_is_hard_capped() {
        // No Content-Length: only the streaming cap can stop an over-long body. 200 bytes are
        // sent for a 100-byte span, so the first excess byte must abort the read.
        let mut response = b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-99/1000000\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            .to_vec();
        response.extend_from_slice(b"C8\r\n");
        response.extend(std::iter::repeat_n(b'x', 200));
        response.extend_from_slice(b"\r\n0\r\n\r\n");
        let (addr, server) = spawn_one_shot_server(response).await;

        let client = Client::new();
        let (_cancel_tx, cancel) = watch::channel(());
        let resp = send_range_request(
            &client,
            &format!("http://{addr}/big.zip"),
            &HeaderMap::new(),
            "bytes=0-99".to_string(),
            None,
            Duration::from_secs(2),
            &cancel,
        )
        .await
        .expect("headers arrive");
        let err = read_response_body(resp, 100, Duration::from_secs(2), &cancel)
            .await
            .unwrap_err();
        assert!(
            matches!(err, RemoteZipError::BodyLengthMismatch { expected: 100, actual } if actual > 100),
            "{err}"
        );
        server.abort();
    }

    #[tokio::test]
    async fn valid_206_body_of_expected_length_is_accepted() {
        let (addr, server) = spawn_one_shot_server(
            b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789"
                .to_vec(),
        )
        .await;

        let client = Client::new();
        let (_cancel_tx, cancel) = watch::channel(());
        let resp = send_range_request(
            &client,
            &format!("http://{addr}/ok.zip"),
            &HeaderMap::new(),
            "bytes=0-9".to_string(),
            None,
            Duration::from_secs(2),
            &cancel,
        )
        .await
        .expect("headers arrive");
        let body = read_response_body(resp, 10, Duration::from_secs(2), &cancel)
            .await
            .expect("valid body");
        assert_eq!(body, b"0123456789");
        server.abort();
    }

    fn temp_zip_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "leanget_remote_zip_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn stored_entry(name: &str, crc32: u32) -> RemoteZipEntry {
        RemoteZipEntry {
            name: name.to_string(),
            compressed_size: 4,
            uncompressed_size: 4,
            is_dir: false,
            is_symlink: false,
            method: METHOD_STORED,
            local_header_offset: 0,
            flags: 0,
            crc32,
        }
    }

    #[test]
    fn a_streamed_crc_failure_removes_the_tmp_file_and_target() {
        let dir = temp_zip_dir("crc_cleanup");
        let entry = stored_entry("bad.txt", 0xDEAD_BEEF);
        let (tx, rx) = mpsc::channel(2);
        tx.try_send(Ok(b"abcd".to_vec())).expect("send");
        drop(tx);

        let result = write_entry_from_stream(&entry, &dir, dir.join("bad.txt"), None, rx);
        assert!(matches!(result, Err(RemoteZipError::CrcMismatch { .. })));
        assert!(!dir.join("bad.txt").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary file left behind: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cancelled_stream_removes_the_tmp_file_and_target() {
        let dir = temp_zip_dir("cancel_cleanup");
        let entry = stored_entry("cancelled.txt", 0);
        let (tx, rx) = mpsc::channel(2);
        tx.try_send(Err(RemoteZipError::Cancelled)).expect("send");
        drop(tx);

        let result = write_entry_from_stream(&entry, &dir, dir.join("cancelled.txt"), None, rx);
        assert!(matches!(result, Err(RemoteZipError::Cancelled)));
        assert!(!dir.join("cancelled.txt").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert!(
            leftovers.is_empty(),
            "temporary file left behind: {leftovers:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_created_during_the_stream_is_never_overwritten() {
        let dir = temp_zip_dir("toctou_claim");
        let mut crc = flate2::Crc::new();
        crc.update(b"abcd");
        let entry = stored_entry("entry.txt", crc.sum());
        let (tx, rx) = mpsc::channel(2);
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        let (go_tx, go_rx) = std::sync::mpsc::channel::<()>();
        let writer = std::thread::spawn(move || {
            tx.try_send(Ok(b"ab".to_vec())).expect("first chunk");
            let _ = started_tx.send(());
            let _ = go_rx.recv();
            tx.try_send(Ok(b"cd".to_vec())).expect("second chunk");
        });
        let target = dir.join("entry.txt");
        let root = dir.clone();
        let consumer =
            std::thread::spawn(move || write_entry_from_stream(&entry, &root, target, None, rx));
        started_rx.recv().expect("stream started");
        // The file appears at the originally requested target while the entry is
        // still streaming in (the LG-008 race).
        std::fs::write(dir.join("entry.txt"), b"user file").expect("plant user file");
        go_tx.send(()).expect("release stream");
        writer.join().expect("writer");
        let published = consumer
            .join()
            .expect("consumer")
            .expect("extraction succeeds");
        assert_eq!(
            std::fs::read(dir.join("entry.txt")).expect("user file"),
            b"user file",
            "a file created during the stream must never be overwritten"
        );
        assert_ne!(published, dir.join("entry.txt"));
        assert_eq!(std::fs::read(&published).expect("extracted"), b"abcd");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn short_206_body_is_rejected_by_the_length_check() {
        let (addr, server) = spawn_one_shot_server(
            b"HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-9/10\r\nContent-Length: 5\r\nConnection: close\r\n\r\n01234"
                .to_vec(),
        )
        .await;

        let client = Client::new();
        let (_cancel_tx, cancel) = watch::channel(());
        let resp = send_range_request(
            &client,
            &format!("http://{addr}/short.zip"),
            &HeaderMap::new(),
            "bytes=0-9".to_string(),
            None,
            Duration::from_secs(2),
            &cancel,
        )
        .await
        .expect("headers arrive");
        let body = read_response_body(resp, 10, Duration::from_secs(2), &cancel)
            .await
            .expect("short body is read");
        assert!(matches!(
            ensure_body_len(10, body.len()),
            Err(RemoteZipError::BodyLengthMismatch {
                expected: 10,
                actual: 5
            })
        ));
        server.abort();
    }
}

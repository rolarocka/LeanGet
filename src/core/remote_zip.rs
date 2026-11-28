use std::future::Future;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header::{ACCEPT_ENCODING, CONTENT_RANGE, HeaderMap, RANGE};
use reqwest::{Client, Response};
use tokio::sync::watch;

use crate::core::archive::safe_archive_target;
pub use crate::core::archive::ZoneMark;
use crate::core::filename::deduplicate_path;
use crate::io::atomic_fs::write_atomic;

/// Maximum tail window fetched to locate EOCD + optional ZIP64 locator/EOCD.
const TAIL_FETCH_BYTES: u64 = 64 * 1024 + 98;
/// Upper bound on Central Directory size to protect memory on untrusted archives.
const MAX_CENTRAL_DIR_BYTES: u64 = 8 * 1024 * 1024;
/// Upper bound on parsed entries so a crafted archive cannot freeze the picker.
const MAX_CENTRAL_DIR_ENTRIES: usize = 10_000;
/// Header wait and body read bounds for Remote-ZIP Range requests. These are deliberately
/// independent from the download client's connect timeout.
const ZIP_HEADER_TIMEOUT: Duration = Duration::from_secs(20);
const ZIP_BODY_TIMEOUT: Duration = Duration::from_secs(30);
/// Upper bound for one selectively extracted entry (compressed or uncompressed). Larger files
/// should be downloaded as a whole archive instead of being buffered in memory.
pub const MAX_SELECTIVE_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const CD_HEADER_SIG: &[u8; 4] = b"PK\x01\x02";
const CD_FIXED_LEN: usize = 46;
const LOCAL_HEADER_SIG: &[u8; 4] = b"PK\x03\x04";
const LOCAL_HEADER_LEN: usize = 30;
const METHOD_STORED: u16 = 0;
const METHOD_DEFLATE: u16 = 8;
const FLAG_ENCRYPTED: u16 = 0x0001;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteZipEntry {
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub is_dir: bool,
    /// Central Directory compression method (`0` stored, `8` deflate).
    pub method: u16,
    /// Absolute offset of this entry's Local File Header.
    pub local_header_offset: u64,
    /// General-purpose bit flags from the Central Directory (bit 0 = encrypted).
    pub flags: u16,
}

impl RemoteZipEntry {
    /// True when LeanGet can decompress this entry inside the selective extractor.
    pub fn is_selectable(&self) -> bool {
        !self.is_dir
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
    #[error("server does not support HTTP range requests (status {0})")]
    RangeUnsupported(u16),
    #[error("invalid or missing Content-Range header")]
    InvalidContentRange,
    #[error("Content-Range does not match the requested bytes (expected {expected_start}-{expected_end})")]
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
    #[error("ZIP entry '{0}' has an unsafe target path")]
    UnsafeEntryPath(String),
    #[error("ZIP entry '{0}' size mismatch (expected {1}, got {2})")]
    EntrySizeMismatch(String, u64, u64),
    #[error("failed to write {0}: {1}")]
    Write(PathBuf, String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Parses `(central_dir_offset, central_dir_size)` from the tail slice of a ZIP archive.
pub fn parse_central_dir_bounds(
    tail: &[u8],
    tail_offset: u64,
) -> Result<(u64, u64), RemoteZipError> {
    let eocd_pos = tail
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .ok_or(RemoteZipError::EocdNotFound)?;
    if eocd_pos + 22 > tail.len() {
        return Err(RemoteZipError::EocdNotFound);
    }

    let cd_size_32 = u32::from_le_bytes(tail[eocd_pos + 12..eocd_pos + 16].try_into().unwrap());
    let cd_offset_32 = u32::from_le_bytes(tail[eocd_pos + 16..eocd_pos + 20].try_into().unwrap());

    // Check for ZIP64 EOCD Locator immediately preceding EOCD.
    if eocd_pos >= 20 && &tail[eocd_pos - 20..eocd_pos - 16] == b"PK\x06\x07" {
        let locator_pos = eocd_pos - 20;
        let zip64_eocd_abs = u64::from_le_bytes(
            tail[locator_pos + 8..locator_pos + 16]
                .try_into()
                .unwrap(),
        );
        if let Some(rel) = zip64_eocd_abs.checked_sub(tail_offset)
            && let Some(rel_usize) = usize::try_from(rel).ok()
            && rel_usize + 56 <= tail.len()
            && &tail[rel_usize..rel_usize + 4] == b"PK\x06\x06"
        {
            let cd_size_64 = u64::from_le_bytes(
                tail[rel_usize + 40..rel_usize + 48]
                    .try_into()
                    .unwrap(),
            );
            let cd_offset_64 = u64::from_le_bytes(
                tail[rel_usize + 48..rel_usize + 56]
                    .try_into()
                    .unwrap(),
            );
            if cd_size_64 > MAX_CENTRAL_DIR_BYTES {
                return Err(RemoteZipError::CentralDirectoryTooLarge(cd_size_64));
            }
            return Ok((cd_offset_64, cd_size_64));
        }
    }

    let cd_size = u64::from(cd_size_32);
    if cd_size > MAX_CENTRAL_DIR_BYTES {
        return Err(RemoteZipError::CentralDirectoryTooLarge(cd_size));
    }
    Ok((u64::from(cd_offset_32), cd_size))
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

        let flags = u16::from_le_bytes(cd_bytes[pos + 8..pos + 10].try_into().unwrap());
        let method = u16::from_le_bytes(cd_bytes[pos + 10..pos + 12].try_into().unwrap());
        let compressed_32 = u32::from_le_bytes(cd_bytes[pos + 20..pos + 24].try_into().unwrap());
        let uncompressed_32 = u32::from_le_bytes(cd_bytes[pos + 24..pos + 28].try_into().unwrap());
        let name_len = u16::from_le_bytes(cd_bytes[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len =
            u16::from_le_bytes(cd_bytes[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len =
            u16::from_le_bytes(cd_bytes[pos + 32..pos + 34].try_into().unwrap()) as usize;
        let local_offset_32 =
            u32::from_le_bytes(cd_bytes[pos + 42..pos + 46].try_into().unwrap());

        let name_start = pos + CD_FIXED_LEN;
        let extra_start = name_start + name_len;
        let next_pos = extra_start + extra_len + comment_len;
        if next_pos > cd_bytes.len() {
            return Err(RemoteZipError::MalformedCentralDirectory);
        }

        let name = String::from_utf8_lossy(&cd_bytes[name_start..extra_start]).into_owned();
        let (uncompressed_size, compressed_size, local_header_offset) = resolve_zip64_fields(
            uncompressed_32,
            compressed_32,
            local_offset_32,
            &cd_bytes[extra_start..extra_start + extra_len],
        );
        let is_dir = name.ends_with('/');

        entries.push(RemoteZipEntry {
            name,
            compressed_size,
            uncompressed_size,
            is_dir,
            method,
            local_header_offset,
            flags,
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
) -> (u64, u64, u64) {
    let mut uncompressed = u64::from(uncompressed_32);
    let mut compressed = u64::from(compressed_32);
    let mut local_offset = u64::from(local_offset_32);
    if uncompressed_32 != u32::MAX
        && compressed_32 != u32::MAX
        && local_offset_32 != u32::MAX
    {
        return (uncompressed, compressed, local_offset);
    }

    let mut idx = 0usize;
    while idx + 4 <= extra.len() {
        let tag = u16::from_le_bytes([extra[idx], extra[idx + 1]]);
        let len = u16::from_le_bytes([extra[idx + 2], extra[idx + 3]]) as usize;
        idx += 4;
        if idx + len > extra.len() {
            break;
        }
        if tag == 0x0001 {
            let mut field_off = 0usize;
            if uncompressed_32 == u32::MAX && field_off + 8 <= len {
                uncompressed = u64::from_le_bytes(
                    extra[idx + field_off..idx + field_off + 8]
                        .try_into()
                        .unwrap(),
                );
                field_off += 8;
            }
            if compressed_32 == u32::MAX && field_off + 8 <= len {
                compressed = u64::from_le_bytes(
                    extra[idx + field_off..idx + field_off + 8]
                        .try_into()
                        .unwrap(),
                );
                field_off += 8;
            }
            if local_offset_32 == u32::MAX && field_off + 8 <= len {
                local_offset = u64::from_le_bytes(
                    extra[idx + field_off..idx + field_off + 8]
                        .try_into()
                        .unwrap(),
                );
            }
            break;
        }
        idx += len;
    }
    (uncompressed, compressed, local_offset)
}

fn parse_content_range_bounds(header: &str) -> Option<(u64, u64, u64)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (span, total_str) = rest.split_once('/')?;
    let (start_str, end_str) = span.split_once('-')?;
    let start = start_str.parse::<u64>().ok()?;
    let end = end_str.parse::<u64>().ok()?;
    let total = total_str.parse::<u64>().ok()?;
    if start <= end && end < total {
        Some((start, end, total))
    } else {
        None
    }
}

async fn with_cancel<T, F>(
    cancel: &watch::Receiver<()>,
    future: F,
) -> Result<T, RemoteZipError>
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
    header_timeout: Duration,
    cancel: &watch::Receiver<()>,
) -> Result<Response, RemoteZipError> {
    let req = client
        .get(url)
        .headers(extra_headers.clone())
        .header(RANGE, range)
        .header(ACCEPT_ENCODING, "identity");
    with_cancel(cancel, async {
        match tokio::time::timeout(header_timeout, req.send()).await {
            Ok(Ok(response)) => Ok(response),
            Ok(Err(err)) => Err(err.into()),
            Err(_) => Err(RemoteZipError::Timeout("HTTP response headers")),
        }
    })
    .await
}

async fn read_response_body(
    response: Response,
    body_timeout: Duration,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<u8>, RemoteZipError> {
    with_cancel(cancel, async {
        match tokio::time::timeout(body_timeout, response.bytes()).await {
            Ok(Ok(bytes)) => Ok(bytes.to_vec()),
            Ok(Err(err)) => Err(err.into()),
            Err(_) => Err(RemoteZipError::Timeout("HTTP response body")),
        }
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

/// Inspects a remote ZIP archive's file list using at most two small HTTP Range requests.
pub async fn inspect_remote_zip(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<RemoteZipEntry>, RemoteZipError> {
    let resp1 = send_range_request(
        client,
        url,
        extra_headers,
        format!("bytes=-{TAIL_FETCH_BYTES}"),
        ZIP_HEADER_TIMEOUT,
        cancel,
    )
    .await?;
    ensure_partial_content(&resp1)?;
    let cr1 = resp1
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or(RemoteZipError::InvalidContentRange)?;
    let (tail_offset, tail_end, _total_size) =
        parse_content_range_bounds(cr1).ok_or(RemoteZipError::InvalidContentRange)?;
    let tail_bytes = read_response_body(resp1, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(
        tail_end.saturating_sub(tail_offset).saturating_add(1),
        tail_bytes.len(),
    )?;

    let (cd_offset, cd_size) = parse_central_dir_bounds(&tail_bytes, tail_offset)?;
    if cd_size == 0 {
        return Ok(Vec::new());
    }
    let cd_end = cd_offset.saturating_add(cd_size);

    if cd_offset >= tail_offset && cd_end <= tail_offset.saturating_add(tail_bytes.len() as u64) {
        let rel_start = (cd_offset - tail_offset) as usize;
        let rel_end = rel_start + cd_size as usize;
        return parse_entries_from_central_dir(&tail_bytes[rel_start..rel_end]);
    }

    let expected_end = cd_end.saturating_sub(1);
    let resp2 = send_range_request(
        client,
        url,
        extra_headers,
        format!("bytes={cd_offset}-{expected_end}"),
        ZIP_HEADER_TIMEOUT,
        cancel,
    )
    .await?;
    ensure_partial_content(&resp2)?;
    let cr2 = resp2
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or(RemoteZipError::InvalidContentRange)?;
    validate_content_range(cr2, cd_offset, expected_end)?;
    let cd_bytes = read_response_body(resp2, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(cd_size, cd_bytes.len())?;
    parse_entries_from_central_dir(&cd_bytes)
}

/// Byte offset of the entry payload relative to the start of its Local File Header.
pub fn local_payload_offset(
    local_header: &[u8],
    entry_name: &str,
) -> Result<u64, RemoteZipError> {
    if local_header.len() < LOCAL_HEADER_LEN || &local_header[0..4] != LOCAL_HEADER_SIG {
        return Err(RemoteZipError::MalformedLocalHeader(
            entry_name.to_string(),
        ));
    }
    let name_len = u16::from_le_bytes(local_header[26..28].try_into().unwrap()) as u64;
    let extra_len = u16::from_le_bytes(local_header[28..30].try_into().unwrap()) as u64;
    Ok(LOCAL_HEADER_LEN as u64 + name_len + extra_len)
}

/// Decompresses one entry's payload (`stored` or `deflate`) with the advertised size as the cap.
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

    let mut out = Vec::with_capacity(usize::try_from(entry.uncompressed_size).unwrap_or(0).min(8 * 1024 * 1024));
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
    Ok(out)
}

async fn fetch_range(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    start: u64,
    end_inclusive: u64,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<u8>, RemoteZipError> {
    let resp = send_range_request(
        client,
        url,
        extra_headers,
        format!("bytes={start}-{end_inclusive}"),
        ZIP_HEADER_TIMEOUT,
        cancel,
    )
    .await?;
    ensure_partial_content(&resp)?;
    let header = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or(RemoteZipError::InvalidContentRange)?;
    validate_content_range(header, start, end_inclusive)?;
    let body = read_response_body(resp, ZIP_BODY_TIMEOUT, cancel).await?;
    ensure_body_len(
        end_inclusive.saturating_sub(start).saturating_add(1),
        body.len(),
    )?;
    Ok(body)
}

/// Fetches only one entry's compressed payload via two small HTTP Range requests.
pub async fn fetch_entry_compressed(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<u8>, RemoteZipError> {
    if entry.flags & FLAG_ENCRYPTED != 0 {
        return Err(RemoteZipError::EncryptedEntry(entry.name.clone()));
    }
    if entry.compressed_size > MAX_SELECTIVE_ENTRY_BYTES {
        return Err(RemoteZipError::EntryTooLarge(
            entry.name.clone(),
            entry.compressed_size,
        ));
    }
    if entry.compressed_size == 0 {
        return Ok(Vec::new());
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
        cancel,
    )
    .await?;
    if header.len() < LOCAL_HEADER_LEN {
        return Err(RemoteZipError::MalformedLocalHeader(
            entry.name.clone(),
        ));
    }
    let payload_offset = local_payload_offset(&header, &entry.name)?;
    let start = entry
        .local_header_offset
        .checked_add(payload_offset)
        .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
    let end = start
        .checked_add(entry.compressed_size - 1)
        .ok_or_else(|| RemoteZipError::MalformedLocalHeader(entry.name.clone()))?;
    fetch_range(client, url, extra_headers, start, end, cancel).await
}

/// Extracts one selected entry into `dest_root`, sanitizing its relative path for Windows.
pub async fn extract_entry(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entry: &RemoteZipEntry,
    dest_root: &Path,
    zone: Option<&ZoneMark>,
    cancel: &watch::Receiver<()>,
) -> Result<PathBuf, RemoteZipError> {
    let target = safe_archive_target(dest_root, Path::new(&entry.name))
        .ok_or_else(|| RemoteZipError::UnsafeEntryPath(entry.name.clone()))?;
    let compressed = fetch_entry_compressed(client, url, extra_headers, entry, cancel).await?;
    let data = decompress_entry(entry, &compressed)?;
    // Never replace an existing file (an earlier extraction or the user's own file).
    let target = match (target.parent(), target.file_name()) {
        (Some(parent), Some(name)) if target.exists() => {
            deduplicate_path(parent, &name.to_string_lossy())
        }
        _ => target,
    };
    write_atomic(&target, &data)
        .map_err(|err| RemoteZipError::Write(target.clone(), err.to_string()))?;
    if let Some(zone) = zone {
        zone.apply(&target);
    }
    Ok(target)
}

/// Extracts every selected (non-directory) entry and returns the written paths.
pub async fn extract_entries(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
    entries: &[RemoteZipEntry],
    dest_root: &Path,
    zone: Option<&ZoneMark>,
    cancel: &watch::Receiver<()>,
) -> Result<Vec<PathBuf>, RemoteZipError> {
    let mut written = Vec::new();
    for entry in entries.iter().filter(|entry| !entry.is_dir) {
        written.push(
            extract_entry(
                client,
                url,
                extra_headers,
                entry,
                dest_root,
                zone,
                cancel,
            )
            .await?,
        );
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, Write};

    use zip::write::SimpleFileOptions;
    use zip::ZipWriter;

    use super::*;

    fn build_sample_zip() -> Vec<u8> {
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = ZipWriter::new(&mut buf);
            let stored = SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            let deflated = SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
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
    fn rejects_missing_eocd() {
        let err = parse_central_dir_bounds(b"not a zip file", 0).unwrap_err();
        assert!(matches!(err, RemoteZipError::EocdNotFound));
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
            parse_entries_from_central_dir_with_limit(cd, 2).unwrap_err().to_string(),
            "ZIP central directory has too many entries (limit 2)"
        );
        assert_eq!(parse_entries_from_central_dir_with_limit(cd, 3).unwrap().len(), 3);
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
        cancel_tx.send(()).expect("cancel");
        let err = with_cancel(&cancel, std::future::pending::<Result<(), RemoteZipError>>())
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
            Duration::from_millis(200),
            &cancel,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, RemoteZipError::Timeout("HTTP response headers")));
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
            Duration::from_millis(500),
            &cancel,
        )
        .await
        .expect("headers arrive");
        let err = read_response_body(response, Duration::from_millis(200), &cancel)
            .await
            .unwrap_err();
        assert!(matches!(err, RemoteZipError::Timeout("HTTP response body")));
        server.abort();
    }
}

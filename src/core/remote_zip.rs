use reqwest::header::{CONTENT_RANGE, HeaderMap, RANGE};

/// Maximum tail window fetched to locate EOCD + optional ZIP64 locator/EOCD.
const TAIL_FETCH_BYTES: u64 = 64 * 1024 + 98;
/// Upper bound on Central Directory size to protect memory on untrusted archives.
const MAX_CENTRAL_DIR_BYTES: u64 = 8 * 1024 * 1024;
const CD_HEADER_SIG: &[u8; 4] = b"PK\x01\x02";
const CD_FIXED_LEN: usize = 46;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteZipEntry {
    pub name: String,
    pub compressed_size: u64,
    pub uncompressed_size: u64,
    pub is_dir: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum RemoteZipError {
    #[error("HTTP request failed: {0}")]
    Http(#[from] reqwest::Error),
    #[error("server does not support HTTP range requests (status {0})")]
    RangeUnsupported(u16),
    #[error("invalid or missing Content-Range header")]
    InvalidContentRange,
    #[error("ZIP end-of-central-directory record not found")]
    EocdNotFound,
    #[error("ZIP central directory exceeds limit ({0} bytes)")]
    CentralDirectoryTooLarge(u64),
    #[error("malformed ZIP central directory header")]
    MalformedCentralDirectory,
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
    let mut entries = Vec::new();
    let mut pos = 0usize;

    while pos < cd_bytes.len() {
        if pos + CD_FIXED_LEN > cd_bytes.len() || &cd_bytes[pos..pos + 4] != CD_HEADER_SIG {
            return Err(RemoteZipError::MalformedCentralDirectory);
        }

        let compressed_32 = u32::from_le_bytes(cd_bytes[pos + 20..pos + 24].try_into().unwrap());
        let uncompressed_32 = u32::from_le_bytes(cd_bytes[pos + 24..pos + 28].try_into().unwrap());
        let name_len = u16::from_le_bytes(cd_bytes[pos + 28..pos + 30].try_into().unwrap()) as usize;
        let extra_len =
            u16::from_le_bytes(cd_bytes[pos + 30..pos + 32].try_into().unwrap()) as usize;
        let comment_len =
            u16::from_le_bytes(cd_bytes[pos + 32..pos + 34].try_into().unwrap()) as usize;

        let name_start = pos + CD_FIXED_LEN;
        let extra_start = name_start + name_len;
        let next_pos = extra_start + extra_len + comment_len;
        if next_pos > cd_bytes.len() {
            return Err(RemoteZipError::MalformedCentralDirectory);
        }

        let name = String::from_utf8_lossy(&cd_bytes[name_start..extra_start]).into_owned();
        let (uncompressed_size, compressed_size) = resolve_zip64_sizes(
            uncompressed_32,
            compressed_32,
            &cd_bytes[extra_start..extra_start + extra_len],
        );
        let is_dir = name.ends_with('/');

        entries.push(RemoteZipEntry {
            name,
            compressed_size,
            uncompressed_size,
            is_dir,
        });
        pos = next_pos;
    }

    Ok(entries)
}

fn resolve_zip64_sizes(uncompressed_32: u32, compressed_32: u32, extra: &[u8]) -> (u64, u64) {
    let mut uncompressed = u64::from(uncompressed_32);
    let mut compressed = u64::from(compressed_32);
    if uncompressed_32 != u32::MAX && compressed_32 != u32::MAX {
        return (uncompressed, compressed);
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
            }
            break;
        }
        idx += len;
    }
    (uncompressed, compressed)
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

/// Inspects a remote ZIP archive's file list using at most two small HTTP Range requests.
pub async fn inspect_remote_zip(
    client: &reqwest::Client,
    url: &str,
    extra_headers: &HeaderMap,
) -> Result<Vec<RemoteZipEntry>, RemoteZipError> {
    let mut req1 = client.get(url).headers(extra_headers.clone());
    req1 = req1.header(RANGE, format!("bytes=-{TAIL_FETCH_BYTES}"));
    let resp1 = req1.send().await?;
    let status1 = resp1.status().as_u16();
    if status1 != 206 {
        return Err(RemoteZipError::RangeUnsupported(status1));
    }
    let cr1 = resp1
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
        .ok_or(RemoteZipError::InvalidContentRange)?;
    let (tail_offset, _tail_end, _total_size) =
        parse_content_range_bounds(cr1).ok_or(RemoteZipError::InvalidContentRange)?;
    let tail_bytes = resp1.bytes().await?.to_vec();

    let (cd_offset, cd_size) = parse_central_dir_bounds(&tail_bytes, tail_offset)?;
    let cd_end = cd_offset.saturating_add(cd_size);

    if cd_offset >= tail_offset && cd_end <= tail_offset.saturating_add(tail_bytes.len() as u64) {
        let rel_start = (cd_offset - tail_offset) as usize;
        let rel_end = rel_start + cd_size as usize;
        return parse_entries_from_central_dir(&tail_bytes[rel_start..rel_end]);
    }

    let mut req2 = client.get(url).headers(extra_headers.clone());
    req2 = req2.header(RANGE, format!("bytes={cd_offset}-{}", cd_end.saturating_sub(1)));
    let resp2 = req2.send().await?;
    let status2 = resp2.status().as_u16();
    if status2 != 206 {
        return Err(RemoteZipError::RangeUnsupported(status2));
    }
    let cd_bytes = resp2.bytes().await?.to_vec();
    parse_entries_from_central_dir(&cd_bytes)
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
            let opts = SimpleFileOptions::default();
            writer.add_directory("docs/", opts).unwrap();
            writer.start_file("docs/readme.txt", opts).unwrap();
            writer.write_all(b"Hello LeanGet Remote ZIP!").unwrap();
            writer.start_file("bin/tool.bin", opts).unwrap();
            writer.write_all(&vec![0xAB; 4096]).unwrap();
            writer.finish().unwrap();
        }
        buf.into_inner()
    }

    #[test]
    fn parses_entries_from_tail_and_central_dir_without_payload() {
        let archive = build_sample_zip();
        let total = archive.len() as u64;
        let tail_start = total.saturating_sub(256);
        let tail = archive[tail_start as usize..].to_vec();
        let (cd_offset, cd_size) = parse_central_dir_bounds(&tail, tail_start).unwrap();
        let cd_end = (cd_offset + cd_size) as usize;
        let cd_bytes = &archive[cd_offset as usize..cd_end];

        let entries = parse_entries_from_central_dir(cd_bytes).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, "docs/");
        assert!(entries[0].is_dir);
        assert_eq!(entries[1].name, "docs/readme.txt");
        assert_eq!(entries[1].uncompressed_size, 25);
        assert_eq!(entries[2].name, "bin/tool.bin");
        assert_eq!(entries[2].uncompressed_size, 4096);
    }

    #[test]
    fn rejects_missing_eocd() {
        let err = parse_central_dir_bounds(b"not a zip file", 0).unwrap_err();
        assert!(matches!(err, RemoteZipError::EocdNotFound));
    }
}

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
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::none());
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
    assert!(validate_content_range("bytes 10-19/100", 10, 19, None).is_ok());
    assert!(matches!(
        validate_content_range("bytes 0-19/100", 10, 19, None),
        Err(RemoteZipError::ContentRangeMismatch { .. })
    ));
    assert!(matches!(
        validate_content_range("bytes 10-18/100", 10, 19, None),
        Err(RemoteZipError::ContentRangeMismatch { .. })
    ));
    assert!(matches!(
        validate_content_range("nonsense", 10, 19, None),
        Err(RemoteZipError::InvalidContentRange)
    ));
    // LG-R12-002: a numeric total that differs from the inspected archive's total is a
    // replaced archive, even though the requested slice itself matches.
    assert!(validate_content_range("bytes 10-19/100", 10, 19, Some(100)).is_ok());
    assert!(matches!(
        validate_content_range("bytes 10-19/101", 10, 19, Some(100)),
        Err(RemoteZipError::ArchiveChanged)
    ));
    // A `*` total cannot be compared; no expected total keeps the slice-only check.
    assert!(validate_content_range("bytes 10-19/*", 10, 19, Some(100)).is_ok());
    assert!(validate_content_range("bytes 10-19/101", 10, 19, None).is_ok());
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
        is_non_file: false,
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
    tx.try_send(Ok(bytes::Bytes::from_static(b"abcd")))
        .expect("send");
    drop(tx);

    let (_cancel_tx, cancel) = watch::channel(());
    let result = write_entry_from_stream(
        &entry,
        &dir,
        dir.parent().unwrap(),
        dir.join("bad.txt"),
        None,
        rx,
        &cancel,
    );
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

    let (_cancel_tx, cancel) = watch::channel(());
    let result = write_entry_from_stream(
        &entry,
        &dir,
        dir.parent().unwrap(),
        dir.join("cancelled.txt"),
        None,
        rx,
        &cancel,
    );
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
fn a_preset_cancel_writes_no_zero_length_entry() {
    // LG-R20-003: the both-zero writer shortcut must not publish after cancel.
    let dir = temp_zip_dir("cancel_zero_writer");
    let entry = RemoteZipEntry {
        compressed_size: 0,
        uncompressed_size: 0,
        crc32: 0,
        ..stored_entry("empty.txt", 0)
    };
    let (tx, rx) = mpsc::channel(2);
    drop(tx);
    let (cancel_tx, cancel) = watch::channel(());
    cancel_tx.send_replace(());
    let result = write_entry_from_stream(
        &entry,
        &dir,
        dir.parent().unwrap(),
        dir.join("empty.txt"),
        None,
        rx,
        &cancel,
    );
    assert!(matches!(result, Err(RemoteZipError::Cancelled)));
    assert!(!dir.join("empty.txt").exists());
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

#[tokio::test]
async fn a_preset_cancel_stops_a_zero_length_batch_before_any_publish() {
    // LG-R20-003: loop-top cancel check — a batch of only zero-length entries
    // (no network await on the happy path) publishes nothing once cancelled.
    let dir = temp_zip_dir("cancel_zero_batch");
    let zero = |name: &str| RemoteZipEntry {
        compressed_size: 0,
        uncompressed_size: 0,
        crc32: 0,
        ..stored_entry(name, 0)
    };
    let first = zero("a.txt");
    let second = zero("b.txt");
    let planned: Vec<(&RemoteZipEntry, Option<&str>)> = vec![(&first, None), (&second, None)];
    let (cancel_tx, cancel) = watch::channel(());
    cancel_tx.send_replace(());
    let client = Client::new();
    let headers = HeaderMap::new();
    let destination = ExtractDestination {
        root: &dir,
        trusted_base: dir.parent().unwrap(),
        zone: None,
    };
    let err = extract_planned_entries(
        &client,
        "http://127.0.0.1:1/a.zip",
        &headers,
        &planned,
        destination,
        None,
        None,
        &cancel,
    )
    .await
    .expect_err("preset cancel must stop the batch");
    assert!(matches!(err, RemoteZipError::Cancelled));
    assert!(!dir.join("a.txt").exists());
    assert!(!dir.join("b.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn cancelled_outcome_distinguishes_nothing_kept_from_partial() {
    // LG-R20-003: used by the batch-loop cancel check.
    let folder = Path::new("dest");
    assert!(matches!(
        cancelled_outcome(0, folder, 0),
        RemoteZipError::Cancelled
    ));
    match cancelled_outcome(2, folder, 1) {
        RemoteZipError::PartialExtraction {
            kept,
            skipped_existing,
            folder,
            cause,
        } => {
            assert_eq!(kept, 2);
            assert_eq!(skipped_existing, 1);
            assert_eq!(folder, Path::new("dest"));
            assert!(matches!(*cause, RemoteZipError::Cancelled));
        }
        other => panic!("expected PartialExtraction, got {other:?}"),
    }
    // LG-R21-002: skips alone (nothing newly written) still surface as partial.
    match cancelled_outcome(0, folder, 3) {
        RemoteZipError::PartialExtraction {
            kept,
            skipped_existing,
            ..
        } => {
            assert_eq!(kept, 0);
            assert_eq!(skipped_existing, 3);
        }
        other => panic!("expected PartialExtraction for skips-only cancel, got {other:?}"),
    }
}

#[test]
fn partial_extraction_notice_names_kept_total_and_folder() {
    // LG-R20-002: the text the main status line shows after the preview closes.
    let folder = PathBuf::from("dest");
    let err = ZipExtractError::Partial {
        kept: 1,
        skipped_existing: 0,
        folder: folder.clone(),
        cause: "remote ZIP request was cancelled".to_string(),
    };
    assert_eq!(
        err.main_notice(3).expect("partial surfaces on main view"),
        format!(
            "Extracted 1 of 3 files to {} — rest not extracted (remote ZIP request was cancelled)",
            folder.display()
        )
    );
    assert_eq!(err.preview_text(3), err.main_notice(3).expect("notice"));
    // LG-R21-002: the skipped segment appears only when skips happened.
    let skipped_err = ZipExtractError::Partial {
        kept: 1,
        skipped_existing: 2,
        folder: folder.clone(),
        cause: "remote ZIP request was cancelled".to_string(),
    };
    assert_eq!(
        skipped_err.main_notice(5).expect("partial surfaces"),
        format!(
            "Extracted 1 of 5 files to {} — rest not extracted (remote ZIP request was cancelled); 2 already present and skipped",
            folder.display()
        )
    );
    assert_eq!(
        extraction_success_notice(2, 0, &folder),
        format!("Extracted 2 file(s) to {}", folder.display())
    );
    assert_eq!(
        extraction_success_notice(1, 2, &folder),
        format!(
            "Extracted 1 file(s) to {} — 2 already present and skipped",
            folder.display()
        )
    );
    let poor = ZipExtractError::Other("boom".to_string());
    assert_eq!(poor.main_notice(3), None, "nothing kept stays silent");
    assert_eq!(poor.preview_text(3), "boom");
    assert_eq!(
        ZipExtractError::Busy.main_notice(3).expect("busy surfaces"),
        ZIP_EXTRACT_BUSY_MESSAGE
    );
}

// LG-R21-002: a CRC-verified file already at the target is skipped BEFORE any
// fetch — the unreachable URL proves no network happened — and no ` (1)`
// duplicate is created by the publish-time claim.
#[tokio::test]
async fn crc_verified_existing_file_is_skipped_without_fetch() {
    let dir = temp_zip_dir("skip_existing");
    std::fs::write(dir.join("a.txt"), b"abcd").expect("plant same-content file");
    let mut crc = flate2::Crc::new();
    crc.update(b"abcd");
    let entry = stored_entry("a.txt", crc.sum());
    let (_cancel_tx, cancel) = watch::channel(());
    assert_eq!(
        existing_file_matches_entry(
            &dir,
            dir.parent().unwrap(),
            &dir.join("a.txt"),
            &entry,
            None,
            &cancel,
        ),
        Some(false)
    );
    let planned: Vec<(&RemoteZipEntry, Option<&str>)> = vec![(&entry, None)];
    let destination = ExtractDestination {
        root: &dir,
        trusted_base: dir.parent().unwrap(),
        zone: None,
    };
    let outcome = extract_planned_entries(
        &Client::new(),
        "http://127.0.0.1:1/a.zip",
        &HeaderMap::new(),
        &planned,
        destination,
        None,
        None,
        &cancel,
    )
    .await
    .expect("same-content entry is skipped, never fetched");
    assert!(outcome.written.is_empty());
    assert_eq!(outcome.skipped_existing, 1);
    assert_eq!(
        std::fs::read(dir.join("a.txt")).expect("kept file"),
        b"abcd"
    );
    assert!(!dir.join("a (1).txt").exists(), "no silent duplicate");
    let _ = std::fs::remove_dir_all(&dir);
}

// LG-R21-002: same size but different content (CRC mismatch) is NOT skipped:
// the probe refuses it and the normal fetch+claim path runs instead (here the
// fetch fails against the unreachable URL, leaving the foreign file intact).
#[tokio::test]
async fn different_content_same_size_is_not_skipped() {
    let dir = temp_zip_dir("no_skip_diff");
    std::fs::write(dir.join("a.txt"), b"wxyz").expect("plant different-content file");
    let mut crc = flate2::Crc::new();
    crc.update(b"abcd");
    let entry = stored_entry("a.txt", crc.sum());
    let (_cancel_tx, cancel) = watch::channel(());
    assert_eq!(
        existing_file_matches_entry(
            &dir,
            dir.parent().unwrap(),
            &dir.join("a.txt"),
            &entry,
            None,
            &cancel,
        ),
        None
    );
    let planned: Vec<(&RemoteZipEntry, Option<&str>)> = vec![(&entry, None)];
    let destination = ExtractDestination {
        root: &dir,
        trusted_base: dir.parent().unwrap(),
        zone: None,
    };
    let err = extract_planned_entries(
        &Client::new(),
        "http://127.0.0.1:1/a.zip",
        &HeaderMap::new(),
        &planned,
        destination,
        None,
        None,
        &cancel,
    )
    .await
    .expect_err("different content must attempt the fetch, not skip");
    assert!(
        matches!(err, RemoteZipError::Http(_) | RemoteZipError::Io(_)),
        "fetch was attempted: {err:?}"
    );
    assert_eq!(
        std::fs::read(dir.join("a.txt")).expect("foreign file"),
        b"wxyz",
        "foreign file untouched"
    );
    assert!(!dir.join("a (1).txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// LG-R21-003: remote caps are the local extractor's constants (not copies),
// and both EOCD entry counts are enforced before per-entry parsing.
#[test]
fn remote_caps_reuse_local_consts_and_eocd_counts_precheck() {
    assert_eq!(
        MAX_CENTRAL_DIR_ENTRIES,
        crate::core::archive::DEFAULT_EXTRACT_LIMITS.max_entries
    );
    assert_eq!(MAX_CENTRAL_DIR_ENTRIES, 50_000);
    assert_eq!(
        MAX_CENTRAL_DIR_BYTES,
        crate::core::archive::MAX_LOCAL_ZIP_CD_BYTES
    );
    assert_eq!(MAX_CENTRAL_DIR_BYTES, 32 * 1024 * 1024);

    // ZIP64 record with 50_001 entries is refused by count alone.
    let mut record = vec![0u8; 56];
    record[0..4].copy_from_slice(b"PK\x06\x06");
    record[32..40].copy_from_slice(&50_001u64.to_le_bytes());
    record[40..48].copy_from_slice(&512u64.to_le_bytes());
    record[48..56].copy_from_slice(&4096u64.to_le_bytes());
    assert!(matches!(
        parse_zip64_eocd_record(&record),
        Err(RemoteZipError::TooManyEntries(50_000))
    ));
    record[32..40].copy_from_slice(&50_000u64.to_le_bytes());
    assert_eq!(
        parse_zip64_eocd_record(&record).unwrap(),
        (4096, 512, 50_000)
    );

    // Normal EOCD with 50_001 entries is refused before any CD fetch/parse.
    let mut eocd = vec![0u8; 22];
    eocd[0..4].copy_from_slice(b"PK\x05\x06");
    eocd[10..12].copy_from_slice(&50_001u16.to_le_bytes());
    eocd[12..16].copy_from_slice(&46u32.to_le_bytes());
    assert!(matches!(
        parse_central_dir_bounds(&eocd, 0),
        Err(RemoteZipError::TooManyEntries(50_000))
    ));
}

// LG-R21-003: archives between the old 10_000 remote cap and the aligned
// 50_000 cap now preview (fixture via ZipWriter many empty entries).
#[test]
fn ten_thousand_one_entry_archive_previews() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for index in 0..10_001 {
            writer.start_file(format!("f{index}.txt"), stored).unwrap();
        }
        writer.finish().unwrap();
    }
    let archive = buf.into_inner();
    assert_eq!(sample_entries(&archive).len(), 10_001);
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
        tx.try_send(Ok(bytes::Bytes::from_static(b"ab")))
            .expect("first chunk");
        let _ = started_tx.send(());
        let _ = go_rx.recv();
        tx.try_send(Ok(bytes::Bytes::from_static(b"cd")))
            .expect("second chunk");
    });
    let target = dir.join("entry.txt");
    let root = dir.clone();
    let (_cancel_tx, cancel) = watch::channel(());
    let consumer = std::thread::spawn(move || {
        write_entry_from_stream(
            &entry,
            &root,
            root.parent().unwrap(),
            target,
            None,
            rx,
            &cancel,
        )
    });
    started_rx.recv().expect("stream started");
    // The file appears at the originally requested target while the entry is
    // still streaming in (the LG-008 race).
    std::fs::write(dir.join("entry.txt"), b"user file").expect("plant user file");
    go_tx.send(()).expect("release stream");
    writer.join().expect("writer");
    let (published, motw_failed) = consumer
        .join()
        .expect("consumer")
        .expect("extraction succeeds");
    assert!(!motw_failed);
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

#[test]
fn locate_central_dir_reports_zip64_eocd_before_tail_window_and_parses_record() {
    // 20-byte ZIP64 EOCD Locator immediately before a 22-byte EOCD with u32::MAX sentinels.
    let mut tail = vec![0u8; 42];
    tail[0..4].copy_from_slice(b"PK\x06\x07");
    tail[8..16].copy_from_slice(&128u64.to_le_bytes());
    tail[20..24].copy_from_slice(b"PK\x05\x06");
    tail[32..36].copy_from_slice(&u32::MAX.to_le_bytes());
    tail[36..40].copy_from_slice(&u32::MAX.to_le_bytes());

    assert_eq!(
        locate_central_dir(&tail, 1024).unwrap(),
        CentralDirLookup::Zip64EocdAt(128)
    );
    assert!(matches!(
        parse_central_dir_bounds(&tail, 1024),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));

    let mut record = vec![0u8; 56];
    record[0..4].copy_from_slice(b"PK\x06\x06");
    record[40..48].copy_from_slice(&512u64.to_le_bytes());
    record[48..56].copy_from_slice(&4096u64.to_le_bytes());
    assert_eq!(parse_zip64_eocd_record(&record).unwrap(), (4096, 512, 0));

    record[0..4].copy_from_slice(b"BAD!");
    assert!(matches!(
        parse_zip64_eocd_record(&record),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));
}

#[test]
fn suffix_tail_range_must_anchor_at_end_of_file() {
    // File larger than the tail window: exactly the last TAIL_FETCH_BYTES.
    let total = TAIL_FETCH_BYTES + 1000;
    assert_eq!(
        validate_suffix_tail_range(1000, total - 1, Some(total)).unwrap(),
        TAIL_FETCH_BYTES
    );
    // File smaller than the window: the whole file, from offset 0.
    assert_eq!(validate_suffix_tail_range(0, 99, Some(100)).unwrap(), 100);
    // LG-R22: a server-capped anchored window (64 KiB) is accepted.
    assert_eq!(
        validate_suffix_tail_range(total - 65_536, total - 1, Some(total)).unwrap(),
        65_536
    );
    // Window ending before EOF, a window too short for an EOCD, a `*`
    // total and an empty file are refused: none is the anchored tail.
    for (offset, end, total) in [
        (0, TAIL_FETCH_BYTES - 1, Some(total)),
        (total - 10, total - 1, Some(total)),
        (0, 99, None),
        (0, 0, Some(0)),
    ] {
        assert!(
            matches!(
                validate_suffix_tail_range(offset, end, total),
                Err(RemoteZipError::InvalidContentRange)
            ),
            "offset {offset} end {end} total {total:?} must be refused"
        );
    }
}

/// Answers each connection with the next canned response (Connection:
/// close), for multi-request flows like the suffix fallback.
async fn spawn_sequence_server(
    responses: Vec<Vec<u8>>,
) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        for response in responses {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request).await;
            let _ = stream.write_all(&response).await;
            let _ = stream.shutdown().await;
        }
    });
    (addr, handle)
}

fn canned(status: &str, content_range: Option<&str>, body_len: usize) -> Vec<u8> {
    let range = content_range
        .map(|value| format!("Content-Range: {value}\r\n"))
        .unwrap_or_default();
    let mut response = format!(
        "HTTP/1.1 {status}\r\n{range}Content-Length: {body_len}\r\nConnection: close\r\n\r\n"
    )
    .into_bytes();
    response.extend(std::iter::repeat_n(b'x', body_len));
    response
}

#[tokio::test]
async fn fetch_tail_falls_back_when_suffix_answer_cannot_be_anchored() {
    // LG-R22: suffix answers that cannot be anchored — an early window, a
    // `*` total, or `200` (suffix form ignored) — fall back to the
    // explicit probe+window path; the EOCD search only ever runs over
    // the anchored explicit tail, never over the suffix bytes.
    for suffix_response in [
        canned("206 Partial Content", Some("bytes 0-99/1000"), 100),
        canned("206 Partial Content", Some("bytes 900-999/*"), 100),
        canned("200 OK", None, 1000),
    ] {
        let (addr, server) = spawn_sequence_server(vec![
            suffix_response,
            canned("206 Partial Content", Some("bytes 0-0/1000"), 1),
            canned("206 Partial Content", Some("bytes 0-999/1000"), 1000),
        ])
        .await;
        let client = Client::new();
        let (_cancel_tx, cancel) = watch::channel(());
        let tail = fetch_tail(
            &client,
            &format!("http://{addr}/tail.zip"),
            &HeaderMap::new(),
            &cancel,
        )
        .await
        .expect("explicit fallback anchors the tail");
        assert_eq!(tail.offset, 0);
        assert_eq!(tail.bytes.len(), 1000);
        assert_eq!(tail.total, Some(1000));
        server.abort();
    }
}

#[test]
fn central_dir_digital_signature_record_is_not_an_entry() {
    // LG-R22: signed archives carry a PK\x05\x05 record after the file
    // headers inside the declared CD size; it must not reject the whole
    // listing, and the declared entry count still applies to entries.
    let archive = build_sample_zip();
    let total = archive.len() as u64;
    let tail_start = total.saturating_sub(256);
    let (cd_offset, cd_size) =
        parse_central_dir_bounds(&archive[tail_start as usize..], tail_start).unwrap();
    let cd = &archive[cd_offset as usize..(cd_offset + cd_size) as usize];
    let mut signed = cd.to_vec();
    signed.extend_from_slice(b"PK\x05\x05");
    signed.extend_from_slice(&4u16.to_le_bytes());
    signed.extend_from_slice(b"SIG!");
    assert_eq!(
        parse_entries_from_central_dir_declared(&signed, 3)
            .unwrap()
            .len(),
        3
    );
    // A truncated signature record (declared length past the CD) and
    // trailing bytes after it stay malformed.
    let mut truncated = signed.clone();
    truncated.truncate(truncated.len() - 2);
    assert!(matches!(
        parse_entries_from_central_dir_declared(&truncated, 3),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));
    let mut trailing = signed;
    trailing.push(0);
    assert!(matches!(
        parse_entries_from_central_dir_declared(&trailing, 3),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));
}

#[test]
fn central_dir_entry_count_must_match_declared_count() {
    let archive = build_sample_zip();
    let total = archive.len() as u64;
    let tail_start = total.saturating_sub(256);
    let (cd_offset, cd_size) =
        parse_central_dir_bounds(&archive[tail_start as usize..], tail_start).unwrap();
    let cd = &archive[cd_offset as usize..(cd_offset + cd_size) as usize];

    // Control: the declared count (3) parses; any other declared count is
    // malformed, in both directions, and an empty directory only matches
    // a declared-empty archive.
    assert_eq!(
        parse_entries_from_central_dir_declared(cd, 3)
            .unwrap()
            .len(),
        3
    );
    for declared in [0, 2, 4] {
        assert!(
            matches!(
                parse_entries_from_central_dir_declared(cd, declared),
                Err(RemoteZipError::MalformedCentralDirectory)
            ),
            "declared {declared} against 3 parsed entries must be malformed"
        );
    }
    assert!(
        parse_entries_from_central_dir_declared(&[], 0)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        parse_entries_from_central_dir_declared(&[], 1),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));

    // The EOCD-declared count flows through `locate_central_dir`: mutating
    // it (this-disk and total) changes the declared count, and the real
    // 3-entry directory then mismatches it.
    let mut mutated = archive.clone();
    let eocd = mutated.len() - 22;
    mutated[eocd + 8..eocd + 10].copy_from_slice(&2u16.to_le_bytes());
    mutated[eocd + 10..eocd + 12].copy_from_slice(&2u16.to_le_bytes());
    let lookup = locate_central_dir(&mutated[tail_start as usize..], tail_start).unwrap();
    let CentralDirLookup::Bounds {
        declared_entries, ..
    } = lookup
    else {
        panic!("expected Bounds, got {lookup:?}");
    };
    assert_eq!(declared_entries, 2);
    assert!(matches!(
        parse_entries_from_central_dir_declared(cd, declared_entries),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));

    // A this-disk count below the total (multi-disk) is malformed, as is
    // the `u16::MAX` entry sentinel without a ZIP64 record behind it.
    let mut multi_disk = archive.clone();
    multi_disk[eocd + 8..eocd + 10].copy_from_slice(&2u16.to_le_bytes());
    assert!(matches!(
        locate_central_dir(&multi_disk[tail_start as usize..], tail_start),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));
    let mut sentinel = vec![0u8; 22];
    sentinel[0..4].copy_from_slice(b"PK\x05\x06");
    sentinel[8..10].copy_from_slice(&u16::MAX.to_le_bytes());
    sentinel[10..12].copy_from_slice(&u16::MAX.to_le_bytes());
    sentinel[12..16].copy_from_slice(&46u32.to_le_bytes());
    assert!(matches!(
        locate_central_dir(&sentinel, 0),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));
}

#[test]
fn zip64_declared_count_must_agree_with_eocd_and_central_dir() {
    // ZIP64 EOCD record (56) + locator (20) + EOCD (22), all in the tail.
    let build_tail = |eocd_entries: u16, zip64_entries: u64| {
        let mut tail = vec![0u8; 98];
        tail[0..4].copy_from_slice(b"PK\x06\x06");
        tail[32..40].copy_from_slice(&zip64_entries.to_le_bytes());
        tail[40..48].copy_from_slice(&92u64.to_le_bytes());
        tail[48..56].copy_from_slice(&0u64.to_le_bytes());
        tail[56..60].copy_from_slice(b"PK\x06\x07");
        // Locator offset field (64..72) already points at record offset 0.
        tail[76..80].copy_from_slice(b"PK\x05\x06");
        tail[84..86].copy_from_slice(&eocd_entries.to_le_bytes());
        tail[86..88].copy_from_slice(&eocd_entries.to_le_bytes());
        tail[88..92].copy_from_slice(&u32::MAX.to_le_bytes());
        tail[92..96].copy_from_slice(&u32::MAX.to_le_bytes());
        tail
    };

    // Sentinel EOCD count: the ZIP64 count is the declared one.
    let lookup = locate_central_dir(&build_tail(u16::MAX, 2), 0).unwrap();
    assert!(matches!(
        lookup,
        CentralDirLookup::Bounds {
            declared_entries: 2,
            ..
        }
    ));
    // Agreeing non-sentinel EOCD count is fine; a disagreeing one is not.
    assert!(locate_central_dir(&build_tail(2, 2), 0).is_ok());
    assert!(matches!(
        locate_central_dir(&build_tail(3, 2), 0),
        Err(RemoteZipError::MalformedCentralDirectory)
    ));
}

#[tokio::test]
async fn inspect_rejects_central_dir_count_mismatch() {
    // End to end: an anchored tail whose EOCD declares 2 entries while the
    // central directory in the same tail holds 3.
    let mut archive = build_sample_zip();
    let eocd = archive.len() - 22;
    archive[eocd + 8..eocd + 10].copy_from_slice(&2u16.to_le_bytes());
    archive[eocd + 10..eocd + 12].copy_from_slice(&2u16.to_le_bytes());
    let mut response = format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-{}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        archive.len() - 1,
        archive.len(),
        archive.len()
    )
    .into_bytes();
    response.extend_from_slice(&archive);
    let (addr, server) = spawn_one_shot_server(response).await;

    let client = Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let err = inspect_remote_zip(
        &client,
        &format!("http://{addr}/count.zip"),
        &HeaderMap::new(),
        &cancel,
    )
    .await
    .expect_err("declared/parsed entry count mismatch must be refused");
    assert!(
        matches!(err, RemoteZipError::MalformedCentralDirectory),
        "{err}"
    );
    server.abort();
}

#[test]
fn deflated_entry_surfaces_trailing_body_length_mismatch() {
    let dir = crate::core::test_support::fresh_dir("rz_deflate_trailing_err");
    let plain = b"hello deflated payload";
    let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(plain).unwrap();
    let compressed = enc.finish().unwrap();
    let mut crc = flate2::Crc::new();
    crc.update(plain);
    let entry = RemoteZipEntry {
        name: "out.txt".to_string(),
        compressed_size: compressed.len() as u64,
        uncompressed_size: plain.len() as u64,
        is_dir: false,
        is_symlink: false,
        is_non_file: false,
        method: METHOD_DEFLATE,
        local_header_offset: 0,
        flags: 0,
        crc32: crc.sum(),
    };
    let (tx, rx) = mpsc::channel(4);
    tx.try_send(Ok(compressed.into())).unwrap();
    tx.try_send(Err(RemoteZipError::BodyLengthMismatch {
        expected: 10,
        actual: 11,
    }))
    .unwrap();
    drop(tx);

    let (_cancel_tx, cancel) = watch::channel(());
    let err = write_entry_from_stream(
        &entry,
        &dir,
        dir.parent().unwrap(),
        dir.join("out.txt"),
        None,
        rx,
        &cancel,
    )
    .unwrap_err();
    assert!(matches!(
        err,
        RemoteZipError::BodyLengthMismatch {
            expected: 10,
            actual: 11
        }
    ));
    assert!(!dir.join("out.txt").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// LG-R13-007/008: preview fates mark unsafe entries unselectable and render the
// sanitized, deduped final relative path. The extraction budget is dynamic
// selection state (LG-R20-001), not a static fate.
#[test]
fn preview_infos_reject_traversal_and_over_deep_targets() {
    let deep = format!("{}/leaf.txt", vec!["d"; 65].join("/"));
    let infos = preview_entry_infos(
        &[
            stored_entry("../evil.txt", 1),
            stored_entry(&deep, 2),
            stored_entry("ok.txt", 3),
        ],
        0,
    );
    assert_eq!(infos[0].unselectable_reason, Some("Unsafe path"));
    assert_eq!(&*infos[0].display_path, "../evil.txt");
    assert_eq!(infos[1].unselectable_reason, Some("Unsafe path"));
    assert_eq!(infos[2].unselectable_reason, None);
    assert_eq!(&*infos[2].display_path, "ok.txt");
}

// LG-R20-001: the budget is no longer a static fate — every statically-safe entry
// keeps `unselectable_reason: None` here, however far past 16 GiB the archive runs.
// The dynamic, selection-relative budget lives in `ZipPreview` (see
// `deselecting_frees_budget_for_later_entries` in `ui::zip_preview::tests`); the
// extractor still rechecks the selected subset.
#[test]
fn preview_infos_carry_no_static_budget_fate() {
    let entries: Vec<RemoteZipEntry> = (0..34)
        .map(|i| {
            let mut entry = stored_entry(&format!("f{i}.bin"), 0);
            // compressed == uncompressed: stored_entry's 4-byte compressed size
            // against a 512 MiB uncompressed size would be a ~134M:1 expansion
            // (zip bomb), which inherent_unselectable_reason rightly rejects as
            // "Implausible expansion ratio" — that static fate is not what this
            // test pins; only the dynamic budget must stay out of the preview.
            entry.compressed_size = MAX_SELECTIVE_ENTRY_BYTES;
            entry.uncompressed_size = MAX_SELECTIVE_ENTRY_BYTES;
            entry
        })
        .collect();
    assert_eq!(entries.len(), 34);
    let infos = preview_entry_infos(&entries, 0);
    assert!(
        infos.iter().all(|info| info.unselectable_reason.is_none()),
        "budget must not be baked into the static preview fate (LG-R20-001)"
    );
}

#[test]
fn preview_infos_sanitize_names_and_dedupe_collisions() {
    let infos = preview_entry_infos(
        &[
            stored_entry("a<b>\u{1}c.txt", 1),
            stored_entry("a.txt", 2),
            stored_entry("a.txt", 3),
            stored_entry("a (1).txt", 4),
        ],
        0,
    );
    assert_eq!(infos[0].unselectable_reason, None);
    assert_eq!(&*infos[0].display_path, "a_b__c.txt");
    assert_eq!(&*infos[1].display_path, "a.txt");
    assert_eq!(&*infos[2].display_path, "a (1).txt");
    assert_eq!(infos[2].unselectable_reason, None);
    assert_eq!(&*infos[3].display_path, "a (2).txt");
}

// LG-R15-001: the next-index dedup must emit exactly the paths the old linear probe did,
// including taken suffixes claimed out of order, case-folded collisions, sanitized-name
// collisions, and non-canonical ` (001)` lookalikes that do not occupy index 1.
#[test]
fn preview_infos_dedup_matches_linear_probe_on_collision_sequences() {
    let path = |relative: &str| {
        relative
            .split('/')
            .collect::<PathBuf>()
            .to_string_lossy()
            .into_owned()
    };
    let infos = preview_entry_infos(
        &[
            stored_entry("a (2).txt", 1),
            stored_entry("a.txt", 2),
            stored_entry("a.txt", 3),
            stored_entry("a.txt", 4),
            stored_entry("a (3).txt", 5),
            stored_entry("a (1).txt", 6),
            stored_entry("A.TXT", 7),
            stored_entry("b<c.txt", 8),
            stored_entry("b?c.txt", 9),
            stored_entry("b_c.txt", 10),
            stored_entry("b>c.txt", 20),
            stored_entry("b_c.txt", 21),
            stored_entry("c (001).txt", 11),
            stored_entry("c.txt", 12),
            stored_entry("c.txt", 13),
            stored_entry("c.txt", 14),
            stored_entry("noext", 15),
            stored_entry("noext", 16),
            stored_entry("noext (1)", 17),
            stored_entry("sub/a.txt", 18),
            stored_entry("SUB/a.txt", 19),
        ],
        0,
    );
    let expected = [
        "a (2).txt",
        "a.txt",
        "a (1).txt",
        "a (3).txt",
        "a (4).txt",
        "a (5).txt",
        "A (6).TXT",
        "b_c.txt",
        "b_c (1).txt",
        "b_c (2).txt",
        "b_c (3).txt",
        "b_c (4).txt",
        "c (001).txt",
        "c.txt",
        "c (1).txt",
        "c (2).txt",
        "noext",
        "noext (1)",
        "noext (2)",
    ];
    for (info, expected) in infos[..expected.len()].iter().zip(expected) {
        assert_eq!(info.unselectable_reason, None);
        assert_eq!(&*info.display_path, expected);
    }
    assert_eq!(&*infos[19].display_path, path("sub/a.txt"));
    assert_eq!(&*infos[20].display_path, path("SUB/a (1).txt"));
}

#[test]
fn preview_next_free_skips_taken_runs_and_keeps_gaps_free() {
    let mut next: std::collections::HashMap<u32, u32> =
        [(1, 2), (2, 3), (3, 4)].into_iter().collect();
    assert_eq!(find_next_free(&mut next, 1), 4);
    assert_eq!(find_next_free(&mut next, 2), 4);
    assert_eq!(find_next_free(&mut next, 4), 4);
    assert_eq!(find_next_free(&mut next, 5), 5);
    assert_eq!(next.get(&1), Some(&4));

    // A taken run starting at 2 leaves 1 (and 3, before the run is reached) free.
    let mut next: std::collections::HashMap<u32, u32> = [(2, 4)].into_iter().collect();
    assert_eq!(find_next_free(&mut next, 1), 1);
    assert_eq!(find_next_free(&mut next, 3), 3);
    assert_eq!(find_next_free(&mut next, 2), 4);
}

// PREVCACHE-001: the pure decision behind the one-byte revalidation probe.
#[test]
fn revalidation_unchanged_requires_a_confirming_identity() {
    // Validator cached: the 206 probe must echo the same validator; a missing
    // or differing validator or differing total is a changed archive.
    assert!(!revalidation_unchanged(Some("v1"), Some(10), None, None));
    assert!(revalidation_unchanged(
        Some("v1"),
        None,
        Some("v1"),
        Some(10)
    ));
    assert!(!revalidation_unchanged(Some("v1"), None, Some("v2"), None));
    assert!(!revalidation_unchanged(
        Some("v1"),
        Some(10),
        None,
        Some(11)
    ));
    // No validator: only an equal numeric total confirms; `*` cannot.
    assert!(revalidation_unchanged(None, Some(10), None, Some(10)));
    assert!(!revalidation_unchanged(None, Some(10), None, Some(11)));
    assert!(!revalidation_unchanged(None, Some(10), Some("v1"), None));
    // Neither cached: never reusable (splice-safe gate).
    assert!(!revalidation_unchanged(None, None, None, None));
    assert!(!revalidation_unchanged(None, None, Some("v1"), Some(10)));
}
// LG-R20-003: an entry that fits under an empty root but not once the real
// destination root's length is counted is unselectable in the preview.
#[test]
fn preview_over_cap_with_long_root_prefix_is_unselectable() {
    let long = "a".repeat(200);
    let infos = preview_entry_infos(&[stored_entry(&long, 1), stored_entry("ok.txt", 2)], 900);
    assert_eq!(infos[0].unselectable_reason, Some("Unsafe path"));
    assert_eq!(infos[1].unselectable_reason, None);
    let infos = preview_entry_infos(&[stored_entry(&long, 1)], 0);
    assert_eq!(infos[0].unselectable_reason, None);
}

// LG-R20-002: the claim still atomically dedupes to the next free name and the
// returned placeholder is the verified one.
#[test]
fn claim_write_target_dedupes_and_creates_the_placeholder() {
    let dir = temp_zip_dir("claim_verify");
    let (claimed, claimed_identity) =
        claim_write_target(&dir, &dir.join("a.txt"), &dir).expect("claim");
    assert!(claimed.exists());
    assert!(claimed_identity.is_some());
    let (claimed2, _) = claim_write_target(&dir, &dir.join("a.txt"), &dir).expect("second claim");
    assert_ne!(claimed, claimed2);
    assert!(claimed2.exists());
    let _ = std::fs::remove_dir_all(&dir);
}

// LG-R20-001: a symlinked destination-root component below the trusted base
// refuses the entry before anything is written.
#[cfg(unix)]
fn create_dir_symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(windows)]
fn create_dir_symlink(target: &std::path::Path, link: &std::path::Path) -> std::io::Result<()> {
    std::os::windows::fs::symlink_dir(target, link)
}

#[cfg(unix)]
fn remove_dir_symlink(link: &std::path::Path) {
    let _ = std::fs::remove_file(link);
}

#[cfg(windows)]
fn remove_dir_symlink(link: &std::path::Path) {
    let _ = std::fs::remove_dir(link);
}

#[cfg(any(unix, windows))]
#[test]
fn a_symlinked_dest_root_is_refused_before_writing() {
    let dir = temp_zip_dir("ziproot_refuse");
    let base = dir.join("base");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&base).expect("base");
    std::fs::create_dir_all(&outside).expect("outside");
    create_dir_symlink(&outside, &base.join("stem")).expect("stem link");
    let root = base.join("stem");
    let mut crc = flate2::Crc::new();
    crc.update(b"abcd");
    let entry = stored_entry("x.txt", crc.sum());
    let (tx, rx) = mpsc::channel(2);
    tx.try_send(Ok(bytes::Bytes::from_static(b"abcd")))
        .expect("send");
    drop(tx);
    let (_cancel_tx, cancel) = watch::channel(());
    let result =
        write_entry_from_stream(&entry, &root, &base, root.join("x.txt"), None, rx, &cancel);
    assert!(
        matches!(result, Err(RemoteZipError::Write(..))),
        "{result:?}"
    );
    assert!(!outside.join("x.txt").exists());
    assert_eq!(
        std::fs::read_dir(&outside).expect("outside").count(),
        0,
        "nothing may be written through a reparse dest root"
    );
    remove_dir_symlink(&base.join("stem"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(any(unix, windows))]
#[test]
fn a_symlinked_dest_subdir_is_refused_before_writing() {
    let dir = temp_zip_dir("zipsub_refuse");
    let base = dir.join("base");
    let root = base.join("stem");
    let outside = dir.join("outside");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&outside).expect("outside");
    let sub = root.join("sub");
    create_dir_symlink(&outside, &sub).expect("sub link");

    let mut crc = flate2::Crc::new();
    crc.update(b"abcd");
    let entry = stored_entry("sub/x.txt", crc.sum());
    let (tx, rx) = mpsc::channel(2);
    tx.try_send(Ok(bytes::Bytes::from_static(b"abcd")))
        .expect("send");
    drop(tx);
    let (_cancel_tx, cancel) = watch::channel(());
    let result =
        write_entry_from_stream(&entry, &root, &base, sub.join("x.txt"), None, rx, &cancel);
    assert!(
        matches!(result, Err(RemoteZipError::Write(..))),
        "{result:?}"
    );
    assert!(!outside.join("x.txt").exists());
    assert_eq!(
        std::fs::read_dir(&outside).expect("outside").count(),
        0,
        "nothing may be written through a reparse subdirectory"
    );
    remove_dir_symlink(&sub);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preview_marks_file_dir_collisions_and_non_files_unselectable() {
    let mut dir_entry = stored_entry("a/", 0);
    dir_entry.is_dir = true;
    let file_at_dir = stored_entry("a", 0);
    let below_file = stored_entry("a/b.txt", 0);
    let mut fifo = stored_entry("pipe", 0);
    fifo.is_non_file = true;
    let mut bomb = stored_entry("bomb.bin", 0);
    bomb.compressed_size = 100 * 1024;
    bomb.uncompressed_size = 100 * 1024 * 1024;
    let infos = preview_entry_infos(
        &[
            dir_entry,
            file_at_dir,
            below_file,
            fifo.clone(),
            bomb.clone(),
        ],
        0,
    );
    assert!(
        infos[1].display_path.contains("(1)"),
        "file at dir name deduped: {:?}",
        infos[1]
    );
    assert_eq!(
        infos[2].unselectable_reason,
        Some("Path is below another file")
    );
    assert_eq!(infos[3].unselectable_reason, Some("Not a regular file"));
    assert!(!fifo.is_selectable());
    assert_eq!(
        infos[4].unselectable_reason,
        Some("Implausible expansion ratio")
    );
    assert!(!bomb.is_selectable());
}

#[test]
fn selectable_and_preview_reason_never_disagree_on_mutated_entries() {
    // Parser-fuzz invariant over entry metadata: is_selectable() is true
    // exactly when the inherent preview reason is None.
    let names = [
        "a.txt",
        "../evil",
        "/abs",
        "a//b",
        "a\\b",
        "",
        "dir/",
        "ok/name.bin",
    ];
    let mut state = 0x2545_f491u32;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state
    };
    for _ in 0..500 {
        let mut entry = stored_entry(names[(next() as usize) % names.len()], next());
        entry.is_dir = next() % 4 == 0;
        entry.is_symlink = next() % 5 == 0;
        entry.is_non_file = next() % 5 == 0;
        entry.method = [METHOD_STORED, METHOD_DEFLATE, 99][(next() as usize) % 3];
        entry.flags = if next() % 4 == 0 { FLAG_ENCRYPTED } else { 0 };
        entry.compressed_size = u64::from(next() % 1_000_000);
        entry.uncompressed_size = u64::from(next() % 200_000_000);
        assert_eq!(
            entry.is_selectable(),
            inherent_unselectable_reason(&entry).is_none(),
            "disagreement for {entry:?}"
        );
    }
}

fn build_stored_single_file_zip(name: &str, payload: &[u8]) -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.start_file(name, stored).unwrap();
        writer.write_all(payload).unwrap();
        writer.finish().unwrap();
    }
    buf.into_inner()
}

#[tokio::test]
async fn remote_zip_rejects_206_without_echoed_validator_on_same_size_swap() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let archive_a = build_stored_single_file_zip("payload.txt", b"AAAAAAAAAAAAAAAA");
    let archive_b = build_stored_single_file_zip("payload.txt", b"BBBBBBBBBBBBBBBB");
    assert_eq!(archive_a.len(), archive_b.len());

    let swapped = Arc::new(AtomicBool::new(false));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_swapped = Arc::clone(&swapped);
    let server_a = archive_a.clone();
    let server_b = archive_b.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 4096];
            let Ok(n) = stream.read(&mut buf).await else {
                continue;
            };
            if n == 0 {
                continue;
            }
            let req = String::from_utf8_lossy(&buf[..n]);
            let is_swapped = server_swapped.load(Ordering::SeqCst);
            let body_src = if is_swapped { &server_b } else { &server_a };
            let total = body_src.len() as u64;
            let mut start = 0u64;
            let mut end = total - 1;
            let mut has_range = false;
            for line in req.lines() {
                if let Some(val) = line
                    .strip_prefix("Range: bytes=")
                    .or_else(|| line.strip_prefix("range: bytes="))
                {
                    has_range = true;
                    let val = val.trim();
                    if let Some(suffix) = val.strip_prefix('-') {
                        let count: u64 = suffix.parse().unwrap_or(1);
                        start = total.saturating_sub(count);
                        end = total - 1;
                    } else if let Some((s, e)) = val.split_once('-') {
                        start = s.parse().unwrap_or(0);
                        end = e.parse().unwrap_or(total - 1).min(total - 1);
                    }
                }
            }
            let slice = if has_range {
                &body_src[start as usize..=end as usize]
            } else {
                &body_src[..]
            };
            // Before swap: echo ETag "v1". After swap: ignore If-Range and omit ETag.
            let etag_header = if is_swapped { "" } else { "ETag: \"v1\"\r\n" };
            let response = if has_range {
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\n{etag_header}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                )
            } else {
                format!(
                    "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\n{etag_header}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                )
            };
            let _ = stream.write_all(response.as_bytes()).await;
            let _ = stream.write_all(slice).await;
            let _ = stream.shutdown().await;
        }
    });

    let url = format!("http://{addr}/archive.zip");
    let client = reqwest::Client::new();
    let headers = reqwest::header::HeaderMap::new();
    let (_tx, cancel) = watch::channel(());

    let index = inspect_remote_zip(&client, &url, &headers, &cancel)
        .await
        .expect("initial inspect of archive A");
    assert_eq!(index.validator.as_deref(), Some("\"v1\""));
    assert_eq!(index.total_bytes, Some(archive_a.len() as u64));

    // Replace A with same-size B; server ignores If-Range and omits validator on 206.
    swapped.store(true, Ordering::SeqCst);

    let reval = revalidate_remote_zip(
        &client,
        &url,
        &headers,
        &cancel,
        index.validator.as_deref(),
        index.total_bytes,
    )
    .await;
    assert!(
        matches!(reval, Err(RemoteZipError::ArchiveChanged)),
        "revalidate must reject 206 without echoed validator: {reval:?}"
    );

    let out_dir = std::env::temp_dir().join(format!("leanget_rzip_no_echo_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out_dir);
    std::fs::create_dir_all(&out_dir).unwrap();
    let extract = extract_entry(
        &client,
        &url,
        &headers,
        &index.entries[0],
        ExtractDestination {
            root: &out_dir,
            trusted_base: out_dir.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await;
    assert!(
        matches!(extract, Err(RemoteZipError::ArchiveChanged)),
        "extract must reject 206 without echoed validator: {extract:?}"
    );
    let remaining: Vec<_> = std::fs::read_dir(&out_dir)
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert!(
        remaining.is_empty(),
        "nothing may be published to destination dir: {remaining:?}"
    );

    server.abort();
    let _ = std::fs::remove_dir_all(&out_dir);
}

#[test]
fn remote_zip_decompress_survives_mutated_deflate_corpus() {
    use std::io::Write;

    struct FuzzRng(u64);
    impl FuzzRng {
        fn new(seed: u64) -> Self {
            Self(seed | 1)
        }
        fn next(&mut self) -> u64 {
            let mut x = self.0;
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            self.0 = x;
            x
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n.max(1) as u64) as usize
        }
        fn byte(&mut self) -> u8 {
            (self.next() >> 24) as u8
        }
    }

    let plain = b"LeanGet remote ZIP decompress fuzz payload!";
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(plain).expect("deflate write");
    let valid_deflate = encoder.finish().expect("deflate finish");
    let seeds: Vec<(u16, Vec<u8>)> = vec![
        (METHOD_DEFLATE, valid_deflate),
        (METHOD_STORED, plain.to_vec()),
        (METHOD_DEFLATE, vec![0xFF, 0x00, 0xAB, 0xCD, 0x12]),
    ];

    let iters = std::env::var("LEANGET_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(500);
    let mut rng = FuzzRng::new(0xD3F1_A7E0);
    for i in 0..iters {
        let (method, seed) = &seeds[i % seeds.len()];
        let mut mutant = seed.clone();
        if mutant.is_empty() {
            mutant.push(rng.byte());
        }
        let steps = 1 + rng.below(6);
        for _ in 0..steps {
            match rng.below(4) {
                0 => {
                    let idx = rng.below(mutant.len());
                    mutant[idx] ^= 1 << rng.below(8);
                }
                1 => {
                    let idx = rng.below(mutant.len());
                    mutant[idx] = rng.byte();
                }
                2 => {
                    let idx = rng.below(mutant.len() + 1);
                    mutant.insert(idx, rng.byte());
                }
                _ if mutant.len() > 1 => {
                    let idx = rng.below(mutant.len());
                    mutant.remove(idx);
                }
                _ => {}
            }
            if mutant.len() > 512 {
                mutant.truncate(512);
            }
        }

        let uncompressed_budget = 64 + (rng.below(193) as u64);
        let entry = RemoteZipEntry {
            name: "fuzz.bin".into(),
            compressed_size: mutant.len() as u64,
            uncompressed_size: uncompressed_budget,
            is_dir: false,
            is_symlink: false,
            is_non_file: false,
            method: *method,
            local_header_offset: 0,
            flags: 0,
            crc32: 0,
        };
        if let Ok(out) = decompress_entry(&entry, &mutant) {
            assert_eq!(out.len() as u64, entry.uncompressed_size);
        }
    }
}

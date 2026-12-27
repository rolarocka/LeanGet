//! End-to-end check of the Remote-ZIP inspector/extractor against a local HTTP range server.

use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;

use leanget::core::remote_zip::{
    ExtractDestination, RemoteZipError, ZoneMark, extract_entries,
    extract_entries_with_display_paths, inspect_remote_zip, preview_entry_infos,
};
use reqwest::header::HeaderMap;
use tokio::sync::watch;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn build_zip() -> Vec<u8> {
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
        writer.write_all(&[0xAB; 4096]).unwrap();
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn build_dup_zip() -> Vec<u8> {
    // zip 9.9 refuses duplicate names at write time, so this fixture is
    // assembled byte-wise: two stored entries both named a.txt.
    fn crc32(data: &[u8]) -> u32 {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *slot = c;
        }
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc = table[((crc ^ u32::from(byte)) & 0xFF) as usize] ^ (crc >> 8);
        }
        crc ^ 0xFFFF_FFFF
    }
    let entries: [(&[u8], &[u8]); 2] = [(b"a.txt", b"first copy"), (b"a.txt", b"second copy")];
    let mut out: Vec<u8> = Vec::new();
    let mut central: Vec<u8> = Vec::new();
    for (name, data) in entries {
        let crc = crc32(data);
        let offset = out.len() as u32;
        let size = data.len() as u32;
        out.extend_from_slice(&0x0403_4B50u32.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name);
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4B50u32.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&20u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u16.to_le_bytes());
        central.extend_from_slice(&0u32.to_le_bytes());
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name);
    }
    let cd_offset = out.len() as u32;
    let cd_size = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4B50u32.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&cd_size.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}
/// Minimal HTTP/1.1 server that only answers `GET` with a single `bytes=` range.
fn spawn_range_server(body: Arc<Vec<u8>>) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 4096];
            let mut raw = Vec::new();
            loop {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
                if raw.len() > 64 * 1024 {
                    break;
                }
            }
            let request = String::from_utf8_lossy(&raw).to_string();
            let range = request
                .lines()
                .find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case("range")
                        .then(|| value.trim().to_string())
                })
                .unwrap_or_default();
            let Some(spec) = range.strip_prefix("bytes=") else {
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            };
            let (start, end) = match spec.split_once('-') {
                Some(("", suffix)) => {
                    let n = suffix
                        .parse::<u64>()
                        .unwrap_or(0)
                        .min(body.len() as u64)
                        .max(1);
                    (body.len() as u64 - n, body.len() as u64 - 1)
                }
                Some((start, end)) => match (start.parse::<u64>(), end.parse::<u64>()) {
                    (Ok(a), Ok(b)) if b >= a => (a, b),
                    _ => (0, 0),
                },
                None => (0, 0),
            };
            let end = end.min(body.len() as u64 - 1);
            let slice = &body[start as usize..=end as usize];
            let header = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len(),
                slice.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(slice);
            let _ = stream.flush();
        }
    });
    (format!("http://{addr}/sample.zip"), handle)
}

fn unique_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "leanget-remote-zip-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[tokio::test]
async fn inspects_and_extracts_selected_entries_over_ranges() {
    let body = Arc::new(build_zip());
    let (url, server) = spawn_range_server(Arc::clone(&body));
    let client = reqwest::Client::new();

    let (_cancel_tx, cancel) = watch::channel(());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    // This server offers no validator; extraction must still work on CRC-32 alone.
    assert_eq!(index.validator, None);
    let entries = index.entries;
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[1].name, "docs/readme.txt");
    assert_eq!(entries[2].name, "bin/tool.bin");
    assert!(entries[1].is_selectable());
    assert!(entries[2].is_selectable());

    let dest = unique_dir("extract");
    let selected: Vec<_> = entries.iter().skip(1).cloned().collect();
    let zone = ZoneMark {
        referrer: None,
        host_url: Some(url.clone()),
    };
    let written = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &selected,
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: Some(&zone),
        },
        None,
        index.total_bytes,
        &cancel,
    )
    .await
    .expect("extract");
    assert_eq!(written.written.len(), 2);
    assert_eq!(written.skipped_existing, 0);
    assert_eq!(
        std::fs::read(dest.join("docs").join("readme.txt")).expect("readme"),
        b"Hello LeanGet Remote ZIP!"
    );
    assert_eq!(
        std::fs::read(dest.join("bin").join("tool.bin")).expect("tool"),
        vec![0xABu8; 4096]
    );
    // Security regression: extracted entries carry Mark-of-the-Web.
    for path in &written.written {
        let mut ads = path.as_os_str().to_os_string();
        ads.push(":Zone.Identifier");
        let stream = std::fs::read_to_string(PathBuf::from(ads)).expect("zone stream");
        assert!(stream.contains("ZoneId=3"), "{}: {stream}", path.display());
    }

    // Security regression: a second extraction never replaces an existing file.
    std::fs::write(dest.join("docs").join("readme.txt"), b"user edit").expect("edit");
    let again = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &selected[..1],
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        None,
        index.total_bytes,
        &cancel,
    )
    .await
    .expect("extract again");
    assert_eq!(
        std::fs::read(dest.join("docs").join("readme.txt")).expect("user file"),
        b"user edit"
    );
    assert_eq!(again.written[0], dest.join("docs").join("readme (1).txt"));
    assert_eq!(
        again.skipped_existing, 0,
        "a same-name file with different content must be fetched, not skipped (LG-R21-002)"
    );

    std::fs::remove_dir_all(&dest).ok();
    drop(server);
}

/// LG-R19-001: with the first duplicate deselected, extracting the second must
/// land it at its PREVIEWED name `a (1).txt` (what you see is what you get),
/// not at the unsuffixed name a raw-name re-derivation would produce.
#[tokio::test]
async fn subset_extraction_lands_second_duplicate_at_previewed_name() {
    let body = Arc::new(build_dup_zip());
    let (url, server) = spawn_range_server(Arc::clone(&body));
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    let infos = preview_entry_infos(&index.entries, 0);
    assert_eq!(infos.len(), 2);
    assert_eq!(&*infos[1].display_path, "a (1).txt");

    // Deselect the first duplicate: only the second is extracted, paired with
    // its preview display path exactly as `selected_entries()` hands it over.
    let planned = vec![(index.entries[1].clone(), infos[1].display_path.clone())];
    let dest = unique_dir("subset_dup");
    let written = extract_entries_with_display_paths(
        &client,
        &url,
        &HeaderMap::new(),
        &planned,
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        None,
        index.total_bytes,
        &cancel,
    )
    .await
    .expect("extract subset");
    assert_eq!(written.written, vec![dest.join("a (1).txt")]);
    assert_eq!(written.skipped_existing, 0);
    assert_eq!(
        std::fs::read(dest.join("a (1).txt")).expect("second copy"),
        b"second copy"
    );
    assert!(
        !dest.join("a.txt").exists(),
        "deselected first duplicate must not claim the unsuffixed name"
    );
    std::fs::remove_dir_all(&dest).ok();
    drop(server);
}

/// A range server whose archive and strong ETag can be swapped between requests. Like a real
/// server it answers `200` with the whole body when `If-Range` no longer matches.
struct Served {
    body: Vec<u8>,
    etag: &'static str,
    if_range_seen: Vec<Option<String>>,
    /// Replaces the `ETag` once the first logged request has been answered.
    etag_after_first: Option<&'static str>,
    /// Answers `bytes=-N` with `501`, as the storage behind GitHub release assets does. The
    /// refused request does not count as answered.
    rejects_suffix: bool,
    /// Serves a body one byte longer, under the same `ETag`, once the first request is answered.
    grows_after_first: bool,
}

fn spawn_mutable_server(served: Arc<Mutex<Served>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            let mut buf = [0u8; 4096];
            let mut raw = Vec::new();
            while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut buf).unwrap_or(0);
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let request = String::from_utf8_lossy(&raw).to_string();
            let header = |wanted: &str| {
                request.lines().find_map(|line| {
                    let (name, value) = line.split_once(':')?;
                    name.eq_ignore_ascii_case(wanted)
                        .then(|| value.trim().to_string())
                })
            };
            let if_range = header("if-range");
            let (body, etag, rejects_suffix) = {
                let mut served = served.lock().expect("served");
                served.if_range_seen.push(if_range.clone());
                let answered = served.if_range_seen.len() - usize::from(served.rejects_suffix);
                let etag = match served.etag_after_first {
                    Some(next) if answered > 1 => next,
                    _ => served.etag,
                };
                let mut body = served.body.clone();
                if served.grows_after_first && answered > 1 {
                    body.push(0);
                }
                (body, etag, served.rejects_suffix)
            };
            if rejects_suffix && header("range").is_some_and(|value| value.starts_with("bytes=-")) {
                let _ = stream.write_all(
                    b"HTTP/1.1 501 Unsupported client range\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
                continue;
            }
            let total = body.len() as u64;
            let range = header("range")
                .and_then(|value| value.strip_prefix("bytes=").map(str::to_string))
                .filter(|_| if_range.as_deref().is_none_or(|value| value == etag));
            let (head, slice) = match range.as_deref().and_then(|spec| spec.split_once('-')) {
                Some((start, end)) => {
                    let (start, end) = if start.is_empty() {
                        let n = end.parse::<u64>().unwrap_or(0).min(total).max(1);
                        (total - n, total - 1)
                    } else {
                        (
                            start.parse::<u64>().unwrap_or(0),
                            end.parse::<u64>().unwrap_or(0).min(total - 1),
                        )
                    };
                    (
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{total}\r\n"
                        ),
                        body[start as usize..=end as usize].to_vec(),
                    )
                }
                None => ("HTTP/1.1 200 OK\r\n".to_string(), body.clone()),
            };
            let head = format!(
                "{head}ETag: {etag}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                slice.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&slice);
            let _ = stream.flush();
        }
    });
    format!("http://{addr}/sample.zip")
}

/// Flips one byte inside the stored `bin/tool.bin` payload (a run of `0xAB`).
fn flip_stored_byte(body: &mut [u8]) {
    let at = body
        .windows(64)
        .position(|window| window.iter().all(|&byte| byte == 0xAB))
        .expect("stored payload");
    body[at + 10] ^= 0xFF;
}

#[tokio::test]
async fn corrupted_remote_bytes_are_rejected_and_not_written() {
    let served = Arc::new(Mutex::new(Served {
        body: build_zip(),
        etag: "\"v1\"",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: false,
        grows_after_first: false,
    }));
    let url = spawn_mutable_server(Arc::clone(&served));
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    flip_stored_byte(&mut served.lock().expect("served").body);

    let dest = unique_dir("corrupt");
    let result = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries[2..],
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await;
    assert!(
        matches!(result, Err(RemoteZipError::CrcMismatch { .. })),
        "corrupted bytes: {result:?}"
    );
    assert!(!dest.join("bin").join("tool.bin").exists());
    std::fs::remove_dir_all(&dest).ok();
}

#[tokio::test]
async fn archive_replaced_after_inspection_is_reported_and_not_written() {
    let served = Arc::new(Mutex::new(Served {
        body: build_zip(),
        etag: "\"v1\"",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: false,
        grows_after_first: false,
    }));
    let url = spawn_mutable_server(Arc::clone(&served));
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    {
        let mut served = served.lock().expect("served");
        served.etag = "\"v2\"";
        flip_stored_byte(&mut served.body);
    }

    let dest = unique_dir("changed");
    let result = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries[1..],
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await;
    assert!(
        matches!(result, Err(RemoteZipError::ArchiveChanged)),
        "replaced archive: {result:?}"
    );
    assert!(!dest.join("docs").join("readme.txt").exists());
    std::fs::remove_dir_all(&dest).ok();
}

#[tokio::test]
async fn unchanged_archive_extracts_with_its_validator_and_mark_of_the_web() {
    let served = Arc::new(Mutex::new(Served {
        body: build_zip(),
        etag: "\"v1\"",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: false,
        grows_after_first: false,
    }));
    let url = spawn_mutable_server(Arc::clone(&served));
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    assert_eq!(index.validator.as_deref(), Some("\"v1\""));

    let dest = unique_dir("validated");
    let zone = ZoneMark {
        referrer: None,
        host_url: Some(url.clone()),
    };
    let written = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries[1..],
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: Some(&zone),
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await
    .expect("extract");
    assert_eq!(written.written.len(), 2);
    assert_eq!(written.skipped_existing, 0);
    assert_eq!(
        std::fs::read(dest.join("bin").join("tool.bin")).expect("tool"),
        vec![0xABu8; 4096]
    );
    for path in &written.written {
        let mut ads = path.as_os_str().to_os_string();
        ads.push(":Zone.Identifier");
        let stream = std::fs::read_to_string(PathBuf::from(ads)).expect("zone stream");
        assert!(stream.contains("ZoneId=3"), "{}: {stream}", path.display());
    }
    let seen = served.lock().expect("served").if_range_seen.clone();
    assert_eq!(
        seen[0], None,
        "the first request has nothing to compare with"
    );
    assert!(seen.len() > 1);
    assert!(
        seen[1..]
            .iter()
            .all(|value| value.as_deref() == Some("\"v1\"")),
        "{seen:?}"
    );
    std::fs::remove_dir_all(&dest).ok();
}

/// One deflate entry (`literal.bin`, 512 x `0xCD`) whose stream is a literal block, so a flipped
/// payload byte still inflates and only the CRC can notice it. `zip` refuses to write level 0, so
/// the stream is written as a stored entry and both headers are relabelled to deflate.
fn build_literal_deflate_zip() -> Vec<u8> {
    let plain = [0xCDu8; 512];
    let mut encoder = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::none());
    encoder.write_all(&plain).unwrap();
    let stream = encoder.finish().unwrap();
    let mut crc = flate2::Crc::new();
    crc.update(&plain);

    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.start_file("literal.bin", stored).unwrap();
        writer.write_all(&stream).unwrap();
        writer.finish().unwrap();
    }
    let mut zip = buf.into_inner();
    let cd = zip
        .windows(4)
        .position(|window| window == b"PK\x01\x02")
        .expect("central directory");
    // Local header (offset 0) method field, then the CD method field: both must say deflate,
    // or the local/CD cross-check rejects the entry before its payload is read.
    zip[8..10].copy_from_slice(&8u16.to_le_bytes());
    zip[cd + 10..cd + 12].copy_from_slice(&8u16.to_le_bytes());
    zip[cd + 16..cd + 20].copy_from_slice(&crc.sum().to_le_bytes());
    zip[cd + 24..cd + 28].copy_from_slice(&(plain.len() as u32).to_le_bytes());
    zip
}

#[tokio::test]
async fn a_flipped_byte_in_a_deflated_entry_is_rejected_and_not_written() {
    let served = Arc::new(Mutex::new(Served {
        body: build_literal_deflate_zip(),
        etag: "\"v1\"",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: false,
        grows_after_first: false,
    }));
    let url = spawn_mutable_server(Arc::clone(&served));
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    assert_eq!(index.entries[0].method, 8);

    // Control: the untouched stream extracts.
    let control = unique_dir("deflate-control");
    extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries,
        ExtractDestination {
            root: &control,
            trusted_base: control.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await
    .expect("literal deflate extracts");
    assert_eq!(
        std::fs::read(control.join("literal.bin")).expect("literal"),
        vec![0xCDu8; 512]
    );
    std::fs::remove_dir_all(&control).ok();
    {
        let mut served = served.lock().expect("served");
        let at = served
            .body
            .windows(64)
            .position(|window| window.iter().all(|&byte| byte == 0xCD))
            .expect("literal payload");
        served.body[at + 10] ^= 0x01;
    }

    let dest = unique_dir("deflate");
    let result = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries,
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await;
    assert!(
        matches!(result, Err(RemoteZipError::CrcMismatch { .. })),
        "corrupted deflate entry: {result:?}"
    );
    assert!(!dest.join("literal.bin").exists());
    std::fs::remove_dir_all(&dest).ok();
}

#[tokio::test]
async fn archive_replaced_between_the_two_inspect_requests_is_reported() {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        // Enough long names to push the Central Directory beyond the tail request.
        for index in 0..700 {
            writer
                .start_file(format!("{index:0>100}.txt"), stored)
                .unwrap();
        }
        writer.finish().unwrap();
    }
    let served = Arc::new(Mutex::new(Served {
        body: buf.into_inner(),
        etag: "\"v1\"",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: false,
        grows_after_first: false,
    }));
    let url = spawn_mutable_server(Arc::clone(&served));
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());

    // Control: the unchanged archive needs the second request and parses completely.
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    assert_eq!(index.entries.len(), 700);
    assert_eq!(served.lock().expect("served").if_range_seen.len(), 2);

    {
        let mut served = served.lock().expect("served");
        served.if_range_seen.clear();
        served.etag_after_first = Some("\"v2\"");
    }
    let result = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel).await;
    assert!(
        matches!(result, Err(RemoteZipError::ArchiveChanged)),
        "{result:?}"
    );
}

// A later entry failing must not hide that earlier files were already written.
#[tokio::test]
async fn a_failure_after_the_first_file_names_what_was_kept() {
    let served = Arc::new(Mutex::new(Served {
        body: build_zip(),
        etag: "\"v1\"",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: false,
        grows_after_first: false,
    }));
    let url = spawn_mutable_server(Arc::clone(&served));
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    flip_stored_byte(&mut served.lock().expect("served").body);

    let dest = unique_dir("partial");
    let error = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries[1..],
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await
    .expect_err("the corrupted second entry fails");
    let message = error.to_string();
    assert!(
        matches!(
            &error,
            RemoteZipError::PartialExtraction { kept: 1, cause, .. }
                if matches!(**cause, RemoteZipError::CrcMismatch { .. })
        ),
        "{error:?}"
    );
    assert!(message.contains("CRC-32"), "{message}");
    assert!(message.contains("1 file(s)"), "{message}");
    assert!(message.contains(&dest.display().to_string()), "{message}");
    assert!(dest.join("docs").join("readme.txt").exists());
    assert!(!dest.join("bin").join("tool.bin").exists());
    std::fs::remove_dir_all(&dest).ok();
}

/// 700 long names: the Central Directory is larger than the tail request.
fn build_zip_with_a_large_directory() -> Vec<u8> {
    let mut buf = Cursor::new(Vec::new());
    {
        let mut writer = ZipWriter::new(&mut buf);
        let stored =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for index in 0..700 {
            writer
                .start_file(format!("{index:0>100}.txt"), stored)
                .unwrap();
        }
        writer.finish().unwrap();
    }
    buf.into_inner()
}

fn suffixless_server(body: Vec<u8>) -> (String, Arc<Mutex<Served>>) {
    let served = Arc::new(Mutex::new(Served {
        body,
        etag: "\"v1\"",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: true,
        grows_after_first: false,
    }));
    (spawn_mutable_server(Arc::clone(&served)), served)
}

#[tokio::test]
async fn a_server_without_suffix_ranges_is_inspected_and_extracted() {
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());

    let (url, served) = suffixless_server(build_zip());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    assert_eq!(index.entries.len(), 3);
    assert_eq!(index.validator.as_deref(), Some("\"v1\""));
    // Refused suffix, size probe, then the named tail under the validator.
    assert_eq!(
        served.lock().expect("served").if_range_seen,
        [None, None, Some("\"v1\"".to_string())]
    );
    let dest = unique_dir("suffixless");
    extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries[1..],
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await
    .expect("extract");
    assert_eq!(
        std::fs::read(dest.join("docs").join("readme.txt")).expect("readme"),
        b"Hello LeanGet Remote ZIP!"
    );
    std::fs::remove_dir_all(&dest).ok();

    // Larger than the tail window, so the tail starts past byte 0 and the directory needs its
    // own request.
    let (url, _served) = suffixless_server(build_zip_with_a_large_directory());
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect large directory");
    assert_eq!(index.entries.len(), 700);
}

#[tokio::test]
async fn an_archive_replaced_after_the_size_probe_is_reported() {
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());

    // A server that honours `If-Range`.
    let (url, served) = suffixless_server(build_zip());
    served.lock().expect("served").etag_after_first = Some("\"v2\"");
    let result = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel).await;
    assert!(
        matches!(result, Err(RemoteZipError::ArchiveChanged)),
        "{result:?}"
    );

    // One that does not notice (Azure Blob ignores a stale `If-Range`): the size gives it away.
    let (url, served) = suffixless_server(build_zip());
    served.lock().expect("served").grows_after_first = true;
    let result = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel).await;
    assert!(
        matches!(result, Err(RemoteZipError::ArchiveChanged)),
        "{result:?}"
    );
}

// LG-R12-002: without any validator, a changed total on the extraction range requests is
// the only signal that the archive was replaced after inspection.
#[tokio::test]
async fn a_grown_archive_without_a_validator_is_reported_on_extract() {
    let client = reqwest::Client::new();
    let (_cancel_tx, cancel) = watch::channel(());
    let body = build_zip();
    let served = Arc::new(Mutex::new(Served {
        body: body.clone(),
        etag: "",
        if_range_seen: Vec::new(),
        etag_after_first: None,
        rejects_suffix: false,
        grows_after_first: false,
    }));
    let url = spawn_mutable_server(Arc::clone(&served));
    let index = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
    assert_eq!(index.validator, None);
    assert_eq!(index.total_bytes, Some(body.len() as u64));

    served.lock().expect("served").grows_after_first = true;
    let dest = unique_dir("grown-no-validator");
    let result = extract_entries(
        &client,
        &url,
        &HeaderMap::new(),
        &index.entries[1..],
        ExtractDestination {
            root: &dest,
            trusted_base: dest.parent().unwrap(),
            zone: None,
        },
        index.validator.as_deref(),
        index.total_bytes,
        &cancel,
    )
    .await;
    assert!(
        matches!(result, Err(RemoteZipError::ArchiveChanged)),
        "grown archive: {result:?}"
    );
    assert!(!dest.join("docs").join("readme.txt").exists());
    std::fs::remove_dir_all(&dest).ok();
}

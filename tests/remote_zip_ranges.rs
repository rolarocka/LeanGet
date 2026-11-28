//! End-to-end check of the Remote-ZIP inspector/extractor against a local HTTP range server.

use std::io::{Cursor, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

use leanget::core::remote_zip::{ZoneMark, extract_entries, inspect_remote_zip};
use reqwest::header::HeaderMap;
use tokio::sync::watch;
use zip::write::SimpleFileOptions;
use zip::ZipWriter;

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
        writer
            .start_file("bin/tool.bin", stored)
            .unwrap();
        writer.write_all(&[0xAB; 4096]).unwrap();
        writer.finish().unwrap();
    }
    buf.into_inner()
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
    let entries = inspect_remote_zip(&client, &url, &HeaderMap::new(), &cancel)
        .await
        .expect("inspect");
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
        &dest,
        Some(&zone),
        &cancel,
    )
    .await
    .expect("extract");
    assert_eq!(written.len(), 2);
    assert_eq!(
        std::fs::read(dest.join("docs").join("readme.txt")).expect("readme"),
        b"Hello LeanGet Remote ZIP!"
    );
    assert_eq!(
        std::fs::read(dest.join("bin").join("tool.bin")).expect("tool"),
        vec![0xABu8; 4096]
    );
    // Security regression: extracted entries carry Mark-of-the-Web.
    for path in &written {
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
        &dest,
        None,
        &cancel,
    )
    .await
    .expect("extract again");
    assert_eq!(
        std::fs::read(dest.join("docs").join("readme.txt")).expect("user file"),
        b"user edit"
    );
    assert_eq!(again[0], dest.join("docs").join("readme (1).txt"));

    std::fs::remove_dir_all(&dest).ok();
    drop(server);
}

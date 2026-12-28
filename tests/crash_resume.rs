//! Crash-resume proof (LG-036): a download killed mid-transfer (runtime dropped without a
//! graceful pause) must come back from the persisted state as Paused with its `.part`/
//! `.meta` intact, and `DownloadEngine::resume` — the exact call behind the UI Resume
//! button — must finish it byte-identical via HTTP Range requests carrying `If-Range`,
//! not by restarting from zero.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use leanget::config::{Config, PersistedState};
use leanget::core::engine::DownloadEngine;
use leanget::core::model::{AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus};

const FILE_SIZE: usize = 8 * 1024 * 1024;

/// Every request the drip server saw: (Range header value, If-Range value).
type SeenRequests = Arc<Mutex<Vec<(String, Option<String>)>>>;
const ETAG: &str = "\"v1\"";

fn source_bytes() -> Vec<u8> {
    (0..FILE_SIZE).map(|i| (i % 251) as u8).collect()
}

/// One-shot-per-connection range server with a slow drip, serving `body`, recording every
/// request's Range and If-Range headers. Sequential accept loop is deliberate: it stretches
/// the transfer window so the crash can land mid-write.
fn spawn_drip_server(body: Arc<Vec<u8>>) -> (String, SeenRequests) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let addr = listener.local_addr().expect("addr");
    let seen: SeenRequests = Arc::new(Mutex::new(Vec::new()));
    let seen_thread = Arc::clone(&seen);
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            thread::spawn({
                let body = Arc::clone(&body);
                let seen = Arc::clone(&seen_thread);
                move || {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => {
                                raw.extend_from_slice(&buf[..n]);
                                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                                    break;
                                }
                            }
                        }
                    }
                    let request = String::from_utf8_lossy(&raw).to_string();
                    let is_head = request.starts_with("HEAD");
                    let header = |name: &str| {
                        request.lines().find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            k.eq_ignore_ascii_case(name).then(|| v.trim().to_string())
                        })
                    };
                    let range = header("range").unwrap_or_default();
                    let if_range = header("if-range");
                    seen.lock()
                        .expect("seen")
                        .push((range.clone(), if_range.clone()));
                    let size = body.len() as u64;
                    let mut start = 0u64;
                    let mut end = size - 1;
                    let mut status = 200;
                    if !range.is_empty() && if_range.as_deref().is_none_or(|v| v == ETAG) {
                        let spec = range.strip_prefix("bytes=").unwrap_or("");
                        if let Some((a, b)) = spec.split_once('-') {
                            if let Ok(s) = a.parse::<u64>() {
                                start = s;
                            }
                            if !b.is_empty()
                                && let Ok(e) = b.parse::<u64>()
                            {
                                end = e;
                            }
                            if start <= end && end < size {
                                status = 206;
                            } else {
                                start = 0;
                                end = size - 1;
                            }
                        }
                    }
                    let slice = &body[start as usize..=end as usize];
                    let mut head = format!(
                        "HTTP/1.1 {status} X\r\nETag: {ETAG}\r\nAccept-Ranges: bytes\r\nContent-Length: {}\r\n",
                        slice.len()
                    );
                    if status == 206 {
                        head.push_str(&format!("Content-Range: bytes {start}-{end}/{size}\r\n"));
                    }
                    head.push_str("\r\n");
                    if stream.write_all(head.as_bytes()).is_err() {
                        return;
                    }
                    if is_head {
                        return;
                    }
                    for chunk in slice.chunks(16 * 1024) {
                        if stream.write_all(chunk).is_err() {
                            return;
                        }
                        let _ = stream.flush();
                        // Slow enough that the download is still running when the periodic
                        // resume-metadata tick (10 s) records mid-transfer progress.
                        thread::sleep(Duration::from_millis(110));
                    }
                    seen.lock()
                        .expect("seen")
                        .push((format!("DONE {start}-{end}"), None));
                }
            });
        }
    });
    (format!("http://{addr}/big.bin"), seen)
}

fn unique_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "leanget-crash-resume-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

async fn wait_until(mut check: impl FnMut() -> bool, secs: u64, what: &str) {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(150)).await;
    }
    panic!("timed out waiting for {what}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn kill_mid_write_then_resume_completes_byte_identical_via_ranges() {
    let body = Arc::new(source_bytes());
    let (url, seen) = spawn_drip_server(Arc::clone(&body));
    let dir = unique_dir("kill");
    let state_path = dir.join("state.toml");
    let config = Config {
        download_dir: dir.clone(),
        ..Default::default()
    };

    // Engine 1 on its own runtime: start the download and let it run mid-transfer.
    let runtime1 = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime1");
    let engine1 = DownloadEngine::new(
        runtime1.handle().clone(),
        &config,
        PersistedState::default(),
        state_path.clone(),
    )
    .expect("engine1");
    let id = engine1
        .add_download(AddDownloadRequest {
            url: url.clone(),
            ..Default::default()
        })
        .expect("add");
    // Wait until the .meta file itself records real progress (it flushes on the periodic
    // 10 s tick), so the crash lands with meta offsets worth resuming from - not just live
    // counters.
    let engine1_poll = Arc::clone(&engine1);
    let meta_downloaded_of = |engine: &DownloadEngine| -> u64 {
        let Some(item) = engine.snapshot().items.iter().find(|i| i.id == id).cloned() else {
            return 0;
        };
        let Ok(text) = std::fs::read_to_string(&item.meta_path) else {
            return 0;
        };
        let Ok(meta) = serde_json::from_str::<serde_json::Value>(&text) else {
            return 0;
        };
        meta["segments"]
            .as_array()
            .map(|segs| segs.iter().filter_map(|s| s["downloaded"].as_u64()).sum())
            .unwrap_or(0)
    };
    wait_until(
        || meta_downloaded_of(&engine1_poll) >= 512 * 1024,
        30,
        "meta-recorded mid-transfer progress",
    )
    .await;

    // Simulated crash: kill the runtime without pausing or flushing anything gracefully.
    drop(engine1);
    runtime1.shutdown_background();
    tokio::time::sleep(Duration::from_millis(400)).await;

    // The persisted state must survive: row loads as Paused (normalization), .part/.meta
    // still on disk with real progress recorded.
    let persisted = PersistedState::load_from(&state_path);
    let row = persisted
        .items
        .iter()
        .find(|i| i.id == id)
        .expect("row survived the crash");
    // A real SIGKILL leaves the row `Downloading`, which load normalizes to Paused; this
    // in-process runtime abort instead cooperates through the panic guard and lands on
    // Failed. Both are resumable — what matters is that .part/.meta survived with real
    // progress and the row did not vanish or complete.
    assert!(
        matches!(
            row.status,
            DownloadStatus::Paused | DownloadStatus::Failed { .. }
        ),
        "interrupted row must be resumable (Paused after load or Failed via guard), got {:?}",
        row.status
    );
    assert!(row.part_path.exists(), ".part must survive the crash");
    assert!(row.meta_path.exists(), ".meta must survive the crash");
    let meta_text = std::fs::read_to_string(&row.meta_path).expect("read meta");
    let meta: serde_json::Value = serde_json::from_str(&meta_text).expect("meta is JSON");
    let mut meta_downloaded: u64 = 0;
    let mut kill_offsets: Vec<u64> = Vec::new();
    for seg in meta["segments"].as_array().expect("segments") {
        let downloaded = seg["downloaded"].as_u64().expect("downloaded");
        meta_downloaded += downloaded;
        if downloaded > 0 {
            kill_offsets.push(seg["start"].as_u64().expect("start") + downloaded);
        }
    }
    assert!(
        meta_downloaded >= 512 * 1024,
        "meta must record real progress, got {meta_downloaded}"
    );
    let requests_before_resume = seen.lock().expect("seen").len();

    // Engine 2 resumes exactly like the UI Resume button does.
    let runtime2 = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime2");
    let engine2 = DownloadEngine::new(
        runtime2.handle().clone(),
        &config,
        persisted,
        state_path.clone(),
    )
    .expect("engine2");
    engine2.resume(id);
    let engine2_poll = Arc::clone(&engine2);
    wait_until(
        || {
            engine2_poll
                .snapshot()
                .items
                .iter()
                .find(|i| i.id == id)
                .is_some_and(|i| matches!(i.status, DownloadStatus::Completed))
        },
        90,
        "resumed download to complete",
    )
    .await;

    let target = dir.join("big.bin");
    assert_eq!(
        std::fs::read(&target).expect("final file"),
        *body,
        "resumed file must be byte-identical"
    );

    // The resume must have gone over the wire as ranged requests continuing exactly at
    // the meta-recorded offsets (segment start + downloaded at kill time) with If-Range —
    // a restart from zero would re-request the segment boundaries instead.
    let seen_after = seen.lock().expect("seen");
    let resumed_starts: Vec<u64> = seen_after[requests_before_resume..]
        .iter()
        .filter(|(range, if_range)| {
            range.starts_with("bytes=") && if_range.as_deref() == Some(ETAG)
        })
        .filter_map(|(range, _)| {
            range
                .strip_prefix("bytes=")?
                .split('-')
                .next()?
                .parse()
                .ok()
        })
        .filter(|start| kill_offsets.contains(start))
        .collect();
    assert!(
        !resumed_starts.is_empty(),
        "expected resumed requests at kill offsets {kill_offsets:?} with If-Range {ETAG}"
    );

    drop(engine2);
    runtime2.shutdown_background();
    let _ = std::fs::remove_dir_all(&dir);
}

// R11: deterministic normalization pin, independent of the drop-based test above (whose
// in-process abort can land on Failed via the panic guard). A row persisted as
// Downloading — exactly what a real SIGKILL leaves behind — must load via
// PersistedState::load_from as Paused, every time.
#[test]
fn persisted_downloading_row_loads_as_paused() {
    let dir = unique_dir("normalize");
    let state_path = dir.join("state.toml");
    let state = PersistedState {
        items: vec![DownloadItem {
            id: DownloadId(1),
            url: "https://example.com/big.bin".into(),
            filename: "big.bin".into(),
            target_path: dir.join("big.bin"),
            part_path: dir.join("big.bin.leanget.part"),
            meta_path: dir.join("big.bin.leanget.meta"),
            status: DownloadStatus::Downloading,
            total_bytes: Some(1000),
            downloaded_bytes: 500,
            speed_bps: 12345,
            eta_secs: Some(10),
            supports_ranges: true,
            etag: None,
            last_modified: None,
            referrer: None,
            user_agent: None,
            cookies: None,
            had_cookies: false,
            url_auth_header: None,
            had_url_auth: false,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: 1,
            segment_progress: Vec::new(),
            expected_sha256: None,
            sha256_verified: None,
            sha256_error: None,
            extract_error: None,
            post_extract_done: false,
            extracted_dir: None,
            extracted_dir_identity: None,
            recycle_pending: false,
            recycle_error: None,
        }],
        ..Default::default()
    };
    state.save_to(&state_path).expect("save state");

    let loaded = PersistedState::load_from(&state_path);
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(
        loaded.items[0].status,
        DownloadStatus::Paused,
        "a Downloading row persisted before a crash must load as Paused"
    );

    let _ = std::fs::remove_dir_all(&dir);
}

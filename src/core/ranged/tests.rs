use super::*;
use crate::config::*;
use crate::core::model::*;
use crate::core::test_support::*;
use std::fs;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[test]
fn response_validator_mismatch_compares_the_same_kind() {
    // ETag validator vs changed ETag: mismatch. Same value: ok.
    assert!(response_validator_mismatch(
        Some("\"abc\""),
        Some("\"def\""),
        None
    ));
    assert!(!response_validator_mismatch(
        Some("\"abc\""),
        Some("\"abc\""),
        Some("Wed, 21 Oct 2015 07:28:00 GMT")
    ));
    // Date validator vs changed Last-Modified: mismatch; an ETag on the
    // response alone cannot be compared against a date.
    assert!(response_validator_mismatch(
        Some("Wed, 21 Oct 2015 07:28:00 GMT"),
        Some("\"abc\""),
        Some("Thu, 22 Oct 2015 07:28:00 GMT")
    ));
    assert!(!response_validator_mismatch(
        Some("Wed, 21 Oct 2015 07:28:00 GMT"),
        Some("\"abc\""),
        None
    ));
    // Nothing sent / nothing returned: no check possible.
    assert!(!response_validator_mismatch(None, Some("\"abc\""), None));
    assert!(!response_validator_mismatch(Some("\"abc\""), None, None));
}

#[test]
fn response_validator_missing_requires_the_same_kind_we_sent() {
    let lm = "Wed, 21 Oct 2015 07:28:00 GMT";
    assert!(response_validator_missing(Some("\"abc\""), None, Some(lm)));
    assert!(!response_validator_missing(
        Some("\"abc\""),
        Some("\"abc\""),
        None
    ));
    assert!(response_validator_missing(Some(lm), Some("\"abc\""), None));
    assert!(!response_validator_missing(Some(lm), None, Some(lm)));
    assert!(!response_validator_missing(None, None, None));
}

fn active_segment(downloaded: u64) -> Arc<ActiveSegment> {
    Arc::new(ActiveSegment {
        bounds: Mutex::new(SegmentBounds {
            start: 0,
            pos: downloaded,
            end: 255,
        }),
        downloaded: Arc::new(AtomicU64::new(downloaded)),
        len: Arc::new(AtomicU64::new(256)),
    })
}

// RB-24 sibling case: the segment asking for a 206 may still be at zero
// while a sibling has already committed bytes to the .part. The validator
// requirement must trigger on the sibling's bytes, not only on the
// requesting segment's own progress.
#[test]
fn any_segment_committed_covers_sibling_progress() {
    assert!(!any_segment_committed(&[]));
    assert!(!any_segment_committed(&[
        active_segment(0),
        active_segment(0)
    ]));
    // Own segment (first) at zero, sibling already committed.
    assert!(any_segment_committed(&[
        active_segment(0),
        active_segment(10)
    ]));
    assert!(any_segment_committed(&[active_segment(1)]));
}

#[test]
fn body_exceeds_declared_range_only_past_the_declared_end() {
    // Declared range length 100: exactly filling it is fine, one byte
    // more is a protocol error, however the bytes are chunked.
    assert!(!body_exceeds_declared_range(0, 100, 100));
    assert!(!body_exceeds_declared_range(99, 1, 100));
    assert!(body_exceeds_declared_range(0, 101, 100));
    assert!(body_exceeds_declared_range(100, 1, 100));
    assert!(body_exceeds_declared_range(u64::MAX, 1, 100));
}

#[test]
fn single_stream_exceeds_total_counts_pending_and_buffered_bytes() {
    // Unknown total: never bounded.
    assert!(!single_stream_exceeds_total(None, 10, 5, 5, 1_000));
    // Committed 900 + in-flight 50 + buffered 49 + chunk 1 == total.
    assert!(!single_stream_exceeds_total(Some(1_000), 900, 50, 49, 1));
    assert!(single_stream_exceeds_total(Some(1_000), 900, 50, 49, 2));
    assert!(single_stream_exceeds_total(Some(1_000), 1_000, 0, 0, 1));
    assert!(single_stream_exceeds_total(Some(1_000), u64::MAX, 0, 0, 1));
}

#[tokio::test]
async fn multi_segment_download_completes_and_cleans_meta() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_multi_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let payload: Vec<u8> = (0..180_000usize).map(|i| (i % 251) as u8).collect();
    let range_requests = Arc::new(AtomicUsize::new(0));
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload.clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::ZERO,
        range_requests: Arc::clone(&range_requests),
    })
    .await;

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();

    let id = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add");

    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), payload);
    assert!(!done.part_path.exists());
    assert!(!done.meta_path.exists());
    assert!(range_requests.load(Ordering::Relaxed) >= 4);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// P-01: double-buffered segment workers hand off full 512 KiB buffers to the blocking
// pool while reading the next bytes. A payload larger than one buffer per segment must
// come out byte-identical across all segments.
#[tokio::test]
async fn double_buffered_multi_segment_download_is_byte_identical() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_dblbuf_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    // 4 segments, > 512 KiB each: every worker hands off at least one full buffer and
    // flushes the remainder at EOF.
    let total = 3 * 1024 * 1024 + 7_777;
    let payload: Vec<u8> = (0..total).map(|i| ((i * 17 + 3) % 251) as u8).collect();
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload.clone())),
        etag: Arc::new(Mutex::new("\"dbl1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(1),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add");

    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), payload);
    assert!(!done.part_path.exists());
    assert!(!done.meta_path.exists());

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// P-18: the chunk cap must not read the segment bounds mutex that an in-flight 512 KiB
// blocking write holds, and must not subtract the pending write twice. With the old
// `remaining() - write_buf - pending` cap, a pending write that committed before the lock
// was read was subtracted twice; near segment end this could drop the sub-buffer tail, hit
// unexpected EOF and retry with an extra Range request after a 1 s backoff.
#[tokio::test]
async fn double_buffered_multi_segment_download_does_not_retry_the_sub_buffer_tail() {
    let dir = fresh_dir("dblbuf_tail");
    let total = 3 * 1024 * 1024 + 7_777;
    let payload: Vec<u8> = (0..total).map(|i| ((i * 29 + 5) % 251) as u8).collect();
    let range_requests = Arc::new(AtomicUsize::new(0));
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload.clone())),
        etag: Arc::new(Mutex::new("\"dbl-tail\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::ZERO,
        range_requests: Arc::clone(&range_requests),
    })
    .await;

    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), payload);
    assert!(!done.part_path.exists());
    assert!(!done.meta_path.exists());
    // 4 segments of ~788 KiB each: above the 512 KiB write buffer (so each worker hands
    // off a full buffer and has a tail) and below the work-steal split threshold (so
    // exactly one Range request per segment when no tail retry happens).
    assert_eq!(range_requests.load(Ordering::Relaxed), 4);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// P-01: pausing mid-transfer with double-buffered writes keeps every committed byte and a
// resumed download finishes byte-identical; cancel_remove mid-transfer leaves no .part/.meta
// behind and no blocking write outlives its worker to race the removal.
#[tokio::test]
async fn double_buffered_download_pause_resume_and_cancel_leave_clean_state() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_dblbuf_pr_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let total = 4 * 1024 * 1024 + 12_345;
    let payload: Vec<u8> = (0..total).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload.clone())),
        etag: Arc::new(Mutex::new("\"dbl2\"".to_string())),
        accept_ranges: true,
        // 8 KiB per 4 ms per segment (~2 MB/s per segment, 4 segments): long enough to
        // pause after the first hand-offs while the rest is still streaming.
        chunk_delay: Duration::from_millis(4),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url: url.clone(),
            ..Default::default()
        })
        .expect("add");
    wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
    // Wait until at least one 512 KiB hand-off committed, then pause while the remaining
    // chunks are still arriving.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let downloaded = rx
            .borrow()
            .items
            .iter()
            .find(|i| i.id == id)
            .map_or(0, |i| i.downloaded_bytes);
        if downloaded >= 1024 * 1024 || Instant::now() >= deadline {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
    }
    engine.pause(id);
    let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
    assert!(
        paused.part_path.exists(),
        "paused partial must stay on disk"
    );
    assert!(paused.meta_path.exists(), "paused meta must stay on disk");

    engine.resume(id);
    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), payload);

    // A second download cancelled mid-transfer must leave no .part or .meta behind, and no
    // blocking write may recreate the .part after removal.
    let id2 = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add second");
    wait_for_status(&mut rx, id2, |s| matches!(s, DownloadStatus::Downloading)).await;
    tokio::time::sleep(Duration::from_millis(80)).await;
    let paths2 = {
        let snap = engine.snapshot();
        snap.items
            .iter()
            .find(|i| i.id == id2)
            .map(|i| (i.part_path.clone(), i.meta_path.clone()))
    };
    let Some((part_path2, meta_path2)) = paths2 else {
        panic!("second row vanished before cancel");
    };
    engine.cancel_remove(id2, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = engine.snapshot();
        let row_gone = !snap.items.iter().any(|i| i.id == id2);
        let tasks_done = snap.running_tasks == 0;
        let deletes_done = engine.deletion_jobs_in_flight.load(Ordering::SeqCst) == 0;
        if row_gone && tasks_done && deletes_done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancelled row or its cleanup did not finish in time (row_gone={row_gone}, tasks_done={tasks_done}, deletes_done={deletes_done})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !part_path2.exists(),
        "no .part may remain after cancel_remove (no orphaned write)"
    );
    assert!(
        !meta_path2.exists(),
        "no .meta may remain after cancel_remove"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// P-14: a single-stream download larger than one 512 KiB buffer hands full buffers to the
// blocking pool while reading the next bytes; the non-multiple tail and every earlier
// hand-off must come out byte-identical.
#[tokio::test]
async fn double_buffered_single_stream_download_is_byte_identical() {
    let dir = fresh_dir("dblbuf_single");
    let total = 2 * 1024 * 1024 + 7_777;
    let body: Vec<u8> = (0..total).map(|i| ((i * 19 + 5) % 251) as u8).collect();
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(body.clone())),
        etag: Arc::new(Mutex::new("\"dbl-s1\"".to_string())),
        accept_ranges: false,
        chunk_delay: Duration::ZERO,
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert!(!done.supports_ranges);
    assert_eq!(done.downloaded_bytes, total as u64);
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);
    assert!(!done.part_path.exists());
    assert!(!done.meta_path.exists());
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// P-14: pausing mid-transfer drains the in-flight write and flushes the front buffer, keeps
// every committed byte visible and on disk, and resuming finishes byte-identical with no
// .part/.meta left; cancel_remove drains before deleting so no blocking write outlives the
// worker and no .part/.meta is recreated.
#[tokio::test]
async fn double_buffered_single_stream_pause_resume_and_cancel_leave_clean_state() {
    let dir = fresh_dir("dblbuf_single_pr");
    let total = 4 * 1024 * 1024 + 12_345;
    let body: Vec<u8> = (0..total).map(|i| ((i * 29 + 11) % 251) as u8).collect();
    let handler_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(handler_body.len(), ""))];
        }
        if req.range().is_some() {
            // RB-22 confirmation probe: a 200 without Accept-Ranges keeps single-stream.
            return vec![Step::Write(head_ok(handler_body.len(), ""))];
        }
        let mut steps = vec![Step::Write(head_ok(handler_body.len(), ""))];
        // 16 KiB per 5 ms: long enough to pause/cancel after the first 512 KiB hand-offs.
        for chunk in handler_body.chunks(16 * 1024) {
            steps.push(Step::Write(chunk.to_vec()));
            steps.push(Step::Sleep(Duration::from_millis(5)));
        }
        steps
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
    // Wait until at least one 512 KiB hand-off committed, then pause while the rest is
    // still streaming.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let downloaded = rx
            .borrow()
            .items
            .iter()
            .find(|i| i.id == id)
            .map_or(0, |i| i.downloaded_bytes);
        if downloaded >= 512 * 1024 || Instant::now() >= deadline {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
    }
    engine.pause(id);
    let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
    assert!(
        paused.downloaded_bytes > 0,
        "paused single-stream must keep its committed bytes"
    );
    assert_eq!(
        paused.downloaded_bytes,
        fs::metadata(&paused.part_path).expect("part file").len(),
        "reported progress must match the bytes written to .part"
    );
    assert!(
        paused.part_path.exists(),
        "paused partial must stay on disk"
    );
    assert!(
        !paused.meta_path.exists(),
        "single-stream has no resume metadata to leave behind"
    );

    engine.resume(id);
    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);
    assert!(!done.part_path.exists());
    assert!(!done.meta_path.exists());

    // A second download cancelled mid-transfer must leave no .part or .meta behind, and no
    // blocking write may recreate the .part after removal.
    let id2 = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add second");
    wait_for_status(&mut rx, id2, |s| matches!(s, DownloadStatus::Downloading)).await;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let downloaded = rx
            .borrow()
            .items
            .iter()
            .find(|i| i.id == id2)
            .map_or(0, |i| i.downloaded_bytes);
        if downloaded >= 512 * 1024 || Instant::now() >= deadline {
            break;
        }
        let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
    }
    let paths2 = {
        let snap = engine.snapshot();
        snap.items
            .iter()
            .find(|i| i.id == id2)
            .map(|i| (i.part_path.clone(), i.meta_path.clone()))
    };
    let Some((part_path2, meta_path2)) = paths2 else {
        panic!("second row vanished before cancel");
    };
    engine.cancel_remove(id2, false);
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let snap = engine.snapshot();
        let row_gone = !snap.items.iter().any(|i| i.id == id2);
        let tasks_done = snap.running_tasks == 0;
        let deletes_done = engine.deletion_jobs_in_flight.load(Ordering::SeqCst) == 0;
        if row_gone && tasks_done && deletes_done {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancelled row or its cleanup did not finish in time (row_gone={row_gone}, tasks_done={tasks_done}, deletes_done={deletes_done})"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(
        !part_path2.exists(),
        "no .part may remain after cancel_remove (no orphaned write)"
    );
    assert!(
        !meta_path2.exists(),
        "no .meta may remain after cancel_remove"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pause_and_resume_with_if_range_match_completes() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_resume_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let payload: Vec<u8> = (0..160_000usize).map(|i| ((i * 7) % 256) as u8).collect();
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload.clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(12),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();

    let id = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add");

    wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
    tokio::time::sleep(Duration::from_millis(35)).await;
    engine.pause(id);
    let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
    assert!(paused.part_path.exists());

    engine.resume(id);
    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), payload);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn if_range_mismatch_restarts_cleanly_from_200_ok() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_ifrange_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let old_payload = vec![0xAAu8; 140_000];
    let new_payload = vec![0x55u8; 90_000];
    let body_arc = Arc::new(Mutex::new(old_payload));
    let etag_arc = Arc::new(Mutex::new("\"v1\"".to_string()));

    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::clone(&body_arc),
        etag: Arc::clone(&etag_arc),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(12),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();

    let id = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add");

    wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
    tokio::time::sleep(Duration::from_millis(30)).await;
    engine.pause(id);
    wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;

    // Mutate server payload + ETag while paused -> If-Range must trigger clean 200 OK restart.
    *body_arc.lock().expect("lock body") = new_payload.clone();
    *etag_arc.lock().expect("lock etag") = "\"v2\"".to_string();

    engine.resume(id);
    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(
        fs::read(&done.target_path).expect("read target"),
        new_payload
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R12-001: a 206 whose ETag changed (same total) must restart cleanly as a single
// stream, like a missing validator, instead of failing the download.
#[tokio::test]
async fn changed_etag_on_206_restarts_as_single_stream_same_size() {
    let dir = fresh_dir("r12_changed_etag_206");
    let new_body = vec![0x5Au8; 180_000];
    let handler_body = new_body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                handler_body.len(),
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        match req.range() {
            Some((s, e)) => {
                let e = e.min(handler_body.len() - 1);
                vec![
                    Step::Write(partial_head(s, e, handler_body.len(), "ETag: \"v2\"\r\n")),
                    Step::Write(handler_body[s..=e].to_vec()),
                ]
            }
            None => vec![
                Step::Write(head_ok(handler_body.len(), "ETag: \"v2\"\r\n")),
                Step::Write(handler_body.clone()),
            ],
        }
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 15).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert!(
        !done.supports_ranges,
        "validator mismatch must fall back to a single stream"
    );
    assert_eq!(fs::read(&done.target_path).expect("read target"), new_body);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R12-003: the single-stream fallback honors Retry-After on 429 instead of failing.
#[tokio::test]
async fn single_stream_429_with_retry_after_retries_and_completes() {
    let dir = fresh_dir("r12_single_stream_429");
    let body = payload(20_000);
    let gets = Arc::new(AtomicUsize::new(0));
    let handler_gets = Arc::clone(&gets);
    let handler_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(handler_body.len(), ""))];
        }
        if handler_gets.fetch_add(1, Ordering::Relaxed) == 0 {
            return vec![Step::Write(
                b"HTTP/1.1 429 Too Many Requests\r\nRetry-After: 1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )];
        }
        vec![
            Step::Write(head_ok(handler_body.len(), "")),
            Step::Write(handler_body.clone()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 15).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);
    assert!(
        gets.load(Ordering::Relaxed) >= 2,
        "the 429 must have been retried"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_stream_fallback_when_ranges_unsupported() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_single_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let payload = vec![0x3Cu8; 100_000];
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload.clone())),
        etag: Arc::new(Mutex::new("\"s1\"".to_string())),
        accept_ranges: false,
        chunk_delay: Duration::ZERO,
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();

    let id = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add");

    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), payload);
    assert!(!done.supports_ranges);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// RB-22: HEAD omits Accept-Ranges but GET honours Range; the probe confirms with a one-byte
// Range GET and the download runs multi-segment instead of single-stream.
#[tokio::test]
async fn range_get_confirms_ranges_when_head_omits_accept_ranges() {
    let dir = fresh_dir("rb22_no_accept_ranges");
    let body = payload(100_000);
    let handler_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        // ETag keeps this on the ranged path (LG-004: validatorless -> single-stream).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(handler_body.len(), "ETag: \"v1\"\r\n"))];
        }
        match req.range() {
            Some((s, e)) => {
                let e = e.min(handler_body.len() - 1);
                vec![
                    Step::Write(partial_head(s, e, handler_body.len(), "ETag: \"v1\"\r\n")),
                    Step::Write(handler_body[s..=e].to_vec()),
                ]
            }
            None => vec![
                Step::Write(head_ok(handler_body.len(), "")),
                Step::Write(handler_body.clone()),
            ],
        }
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 15).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert!(
        done.supports_ranges,
        "a confirming Range GET must enable the multi-segment path"
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// RB-20: HEAD advertises ranges but reports a lying Content-Length; the confirming Range
// GET's 206 Content-Range total is authoritative, so the download completes instead of
// failing on a HEAD/GET total conflict and looping on every retry.
#[tokio::test]
async fn head_total_conflict_uses_the_get_range_total() {
    let dir = fresh_dir("rb20_head_total_conflict");
    let body = payload(180_000);
    let handler_body = body.clone();
    let lying_total = handler_body.len() + 50_000;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                lying_total,
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        match req.range() {
            Some((s, e)) => {
                let e = e.min(handler_body.len() - 1);
                vec![
                    Step::Write(partial_head(s, e, handler_body.len(), "ETag: \"v1\"\r\n")),
                    Step::Write(handler_body[s..=e].to_vec()),
                ]
            }
            None => vec![
                Step::Write(head_ok(handler_body.len(), "ETag: \"v1\"\r\n")),
                Step::Write(handler_body.clone()),
            ],
        }
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 15).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(done.total_bytes, Some(body.len() as u64));
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn pausing_a_single_stream_keeps_received_progress_visible() {
    let dir = fresh_dir("single_pause");
    let body = payload(1024 * 1024);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            // No Accept-Ranges: the engine must take the single-stream path.
            return vec![Step::Write(head_ok(body.len(), ""))];
        }
        let mut steps = vec![Step::Write(head_ok(body.len(), ""))];
        for chunk in body.chunks(32 * 1024) {
            steps.push(Step::Write(chunk.to_vec()));
            steps.push(Step::Sleep(Duration::from_millis(40)));
        }
        steps
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    // Wait until bytes are flowing, then pause mid-transfer.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let progressed = rx
            .borrow()
            .items
            .iter()
            .find(|i| i.id == id)
            .is_some_and(|i| i.downloaded_bytes > 0 && i.status.is_active());
        if progressed {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "single-stream download never started"
        );
        let _ = tokio::time::timeout(Duration::from_millis(50), rx.changed()).await;
    }
    engine.pause(id);
    let paused = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Paused)).await;
    assert!(
        paused.downloaded_bytes > 0,
        "paused single-stream must keep its received bytes, got {}",
        paused.downloaded_bytes
    );
    assert_eq!(
        paused.downloaded_bytes,
        fs::metadata(&paused.part_path).expect("part file").len(),
        "reported progress must match the bytes written to .part"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn multi_segment_download_survives_meta_flush_over_1s() {
    // Unique dir per run (fresh_dir), not a fixed pid name: a leftover
    // state.toml/.part from an earlier run whose removal failed would
    // otherwise be adopted as resume state for this download.
    let dir = fresh_dir("slow_meta_flush");

    // 160 KiB across 4 segments (~40 KiB/seg -> 5 chunks of 8 KiB * 250ms = ~1.25s,
    // spanning the coordinator's periodic meta-flush bookkeeping).
    let payload: Vec<u8> = (0..160_000usize).map(|i| ((i * 13) % 251) as u8).collect();
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload.clone())),
        etag: Arc::new(Mutex::new("\"slow1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(250),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();

    let id = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add");

    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(fs::read(&done.target_path).expect("read target"), payload);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn truncated_segment_eof_fails_instead_of_corrupting() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_eof_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let url = format!("http://{addr}/trunc.bin");
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                if req.starts_with("HEAD") {
                    let resp = "HTTP/1.1 200 OK\r\nContent-Length: 100000\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes()).await;
                } else {
                    // Claim 25000 bytes in Content-Length, but close after 100 bytes.
                    let resp = "HTTP/1.1 206 Partial Content\r\nContent-Length: 25000\r\nContent-Range: bytes 0-24999/100000\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes()).await;
                    let _ = stream.write_all(&[0xABu8; 100]).await;
                }
            });
        }
    });

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();

    let id = engine
        .add_download(AddDownloadRequest {
            url,
            ..Default::default()
        })
        .expect("add");

    let failed = wait_for_status(&mut rx, id, |s| {
        matches!(s, DownloadStatus::Failed { .. } | DownloadStatus::Completed)
    })
    .await;
    assert!(matches!(failed.status, DownloadStatus::Failed { .. }));

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E3a: a stalled body must fail after the read-idle timeout instead of hanging forever.
#[tokio::test]
async fn stalled_body_fails_after_read_idle_timeout() {
    let dir = fresh_dir("e3a");
    let handler: Handler = Arc::new(|req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(5000, ""))];
        }
        vec![
            Step::Write(head_ok(5000, "")),
            Step::Write(vec![1u8; 100]),
            Step::Hang,
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let cfg = test_config(&dir);
    let engine = DownloadEngine::new_with_read_timeout(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
        Duration::from_millis(300),
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let failed = wait_within(&mut rx, id, is_final, 5).await;
    assert!(
        failed.is_some_and(|i| is_failed(&i.status)),
        "stalled download did not fail within the idle timeout"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E3b: the first non-pause segment failure must cancel stalled sibling segments.
#[tokio::test]
async fn segment_failure_cancels_stalled_siblings() {
    let dir = fresh_dir("e3b");
    let handler: Handler = Arc::new(|req: &ParsedReq| {
        // ETag keeps this on the ranged path (validatorless fresh downloads
        // fall back to a single stream, which has no siblings to cancel).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                100_000,
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, e) = req.range().unwrap_or((0, 99_999));
        if s == 0 {
            // Claims a full segment, delivers 100 bytes and closes: unexpected EOF.
            vec![
                Step::Write(partial_head(0, 24_999, 100_000, "ETag: \"v1\"\r\n")),
                Step::Write(vec![9u8; 100]),
            ]
        } else {
            vec![
                Step::Write(partial_head(s, e, 100_000, "ETag: \"v1\"\r\n")),
                Step::Hang,
            ]
        }
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let failed = wait_within(&mut rx, id, is_final, 5).await;
    assert!(
        failed.is_some_and(|i| is_failed(&i.status)),
        "stalled siblings were not cancelled after a segment failure"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E7: pause must interrupt a throttle wait instead of waiting for the bucket to refill.
#[tokio::test]
async fn pause_interrupts_throttle_wait() {
    let dir = fresh_dir("e7");
    let (url, _log, server) =
        spawn_script_server(ranged_handler(payload(100_000), "ETag: \"v1\"\r\n")).await;
    let engine = engine_for(&dir, |c| c.global_speed_limit_bps = 500);
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading), 5)
        .await
        .expect("downloading");
    tokio::time::sleep(Duration::from_millis(600)).await;
    engine.pause(id);
    let paused = wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 3).await;
    assert!(paused.is_some(), "pause was not honoured while throttled");
    engine.cancel_remove(id, false);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E8: a body shorter than the advertised total must not complete as a valid file.
#[tokio::test]
async fn single_stream_length_mismatch_fails() {
    let dir = fresh_dir("e8b");
    let (url, _log, server) = spawn_script_server(chunked_get_handler(1000, payload(800))).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(is_failed(&done.status), "{:?}", done.status);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// A chunked body longer than the probed total must abort as soon as it
// crosses the total, not write the whole overlong body and fail at EOF:
// the server hangs after the overlong chunk, so only the early abort can
// finish this download, and the .part must never grow past the total.
#[tokio::test]
async fn single_stream_overlong_chunked_body_aborts_at_known_total() {
    let dir = fresh_dir("overlong_chunked");
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(1000, ""))];
        }
        let body = payload(2000);
        let mut out =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        out.extend_from_slice(format!("{:x}\r\n", body.len()).as_bytes());
        out.extend_from_slice(&body);
        out.extend_from_slice(b"\r\n");
        vec![Step::Write(out), Step::Hang]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 5)
        .await
        .expect("overlong chunked body must abort without waiting for EOF");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert!(!done.target_path.exists());
    if let Ok(meta) = fs::metadata(&done.part_path) {
        assert!(
            meta.len() <= 1000,
            ".part grew past the known total: {} bytes",
            meta.len()
        );
    }
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E8 control: a chunked body matching the advertised total still completes.
#[tokio::test]
async fn single_stream_matching_length_completes() {
    let dir = fresh_dir("e8c");
    let body = payload(1000);
    let (url, _log, server) = spawn_script_server(chunked_get_handler(1000, body.clone())).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// RB-19: a 206 to a rangeless GET whose Content-Range total is unknown (`*`) does not
// prove the body is the whole representation. Accepting it would publish a truncated file
// as complete, so the transfer must fail and leave no target behind.
#[tokio::test]
async fn single_stream_partial_response_with_unknown_total_fails() {
    let dir = fresh_dir("rb19_star");
    let body = payload(100);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            // No Accept-Ranges: the engine probes a plain length and takes the single-stream path.
            return vec![Step::Write(head_ok(body.len(), ""))];
        }
        let mut out = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-99/*\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        out.extend_from_slice(&body);
        vec![Step::Write(out)]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert!(
        !done.target_path.exists(),
        "a partial response with an unknown total must not publish a target"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// RB-19 control: a 206 with a numeric total that covers the body from byte 0 is still a
// complete single-stream download (this is the non-conforming-server leniency we keep).
#[tokio::test]
async fn single_stream_partial_response_with_numeric_total_completes() {
    let dir = fresh_dir("rb19_num");
    let body = payload(100);
    let server_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(server_body.len(), ""))];
        }
        let mut out = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes 0-99/100\r\nConnection: close\r\n\r\n",
            server_body.len()
        )
        .into_bytes();
        out.extend_from_slice(&server_body);
        vec![Step::Write(out)]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E9: a pause requested while a segment error races in must not turn into Failed.
#[test]
fn pause_racing_segment_error_is_not_failed() {
    let failed = || SegmentErr::Failed("boom".to_string());
    assert!(matches!(
        map_segment_err(failed(), StopReason::Pause),
        TaskAbort::Paused
    ));
    assert!(matches!(
        map_segment_err(failed(), StopReason::CancelRemove),
        TaskAbort::Removed
    ));
    // Control: a genuine failure stays a failure.
    assert!(matches!(
        map_segment_err(failed(), StopReason::Running),
        TaskAbort::Failed(m) if m == "boom"
    ));
    assert!(matches!(
        map_segment_err(SegmentErr::Paused, StopReason::Running),
        TaskAbort::Paused
    ));
    // A sibling restart is only a symptom of another segment's error. When the user paused or
    // removed at the same time, the user action must win instead of becoming a hard failure.
    assert!(matches!(
        map_segment_err(SegmentErr::SiblingRestarted, StopReason::Pause),
        TaskAbort::Paused
    ));
    assert!(matches!(
        map_segment_err(SegmentErr::SiblingRestarted, StopReason::CancelRemove),
        TaskAbort::Removed
    ));
    assert!(matches!(
        map_segment_err(SegmentErr::SiblingRestarted, StopReason::Running),
        TaskAbort::Failed(_)
    ));
}

// A failing session must not wait for a rate-limited sibling's full throttle sleep before the
// download can report the failure.
#[tokio::test]
async fn sibling_failure_interrupts_a_throttled_peer() {
    let dir = fresh_dir("e_throttle_restart");
    let total = 100_000usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        // ETag keeps this on the ranged path (validatorless fresh downloads
        // fall back to a single stream, which has no throttled peer).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                total,
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, e) = req.range().unwrap_or((0, total - 1));
        if s == 0 {
            // Fail just after the peer has read its first chunk and entered the throttle.
            return vec![
                Step::Sleep(Duration::from_millis(150)),
                Step::Write(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                ),
            ];
        }
        // Healthy range: hand over one chunk immediately, then stall while throttled.
        vec![
            Step::Write(partial_head(s, e, total, "ETag: \"v1\"\r\n")),
            Step::Write(vec![0x5Au8; 8 * 1024]),
            Step::Hang,
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| {
        cfg.segments_per_download = 2;
        // ~16 s to acquire one 8 KiB chunk at 500 B/s without the restart wake-up.
        cfg.global_speed_limit_bps = 500;
    });
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    let started = Instant::now();
    let failed = wait_within(&mut rx, id, is_final, 3).await;
    assert!(
        failed.is_some_and(|item| is_failed(&item.status)),
        "download did not fail within 3 s (took {:?}); a throttled sibling kept it alive",
        started.elapsed()
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// A failing segment must also wake siblings that are still waiting for response headers.
#[tokio::test]
async fn sibling_restart_interrupts_a_header_wait() {
    let dir = fresh_dir("sibling_header_restart");
    let total = 100_000usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        // ETag keeps this on the ranged path (validatorless fresh downloads
        // fall back to a single stream, which has no header-wait sibling).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                total,
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, _e) = req.range().unwrap_or((0, total - 1));
        if s == 0 {
            return vec![Step::Write(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )];
        }
        // Never send response headers: the old code waited the full 10 s header timeout.
        vec![Step::Hang]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let mut cfg = test_config(&dir);
    cfg.segments_per_download = 2;
    let engine = DownloadEngine::new_with_timeouts(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
        Duration::from_secs(30),
        Duration::from_secs(10),
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    let started = Instant::now();
    let failed = wait_within(&mut rx, id, is_final, 3).await;
    assert!(
        failed.is_some_and(|item| is_failed(&item.status)),
        "header-wait sibling kept the failed download alive"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "header-wait sibling delayed the failure for {:?}",
        started.elapsed()
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// A server may answer a range request with a body that runs past the requested end (some
// ignore the end offset). The worker must keep the extra bytes out of neighbouring segments.
#[tokio::test]
async fn overlong_206_body_is_capped_to_the_requested_range() {
    let dir = fresh_dir("long_206");
    let payload = payload(1024 * 1024);
    let body_for_handler = payload.clone();
    let total = body_for_handler.len();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        // ETag keeps this on the ranged path (LG-004: validatorless -> single-stream,
        // which would never exercise the per-segment cap this test pins).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                total,
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, _e) = req.range().unwrap_or((0, total - 1));
        // Content-Range and body both extend to EOF, not just to the requested end.
        vec![
            Step::Write(partial_head(s, total - 1, total, "ETag: \"v1\"\r\n")),
            Step::Write(body_for_handler[s..].to_vec()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| cfg.segments_per_download = 4);
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    let done = wait_within(&mut rx, id, is_final, 20)
        .await
        .expect("long-body 206 download must finish");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(
        fs::read(&done.target_path).expect("read target"),
        payload,
        "an overlong 206 body must not splice bytes past the segment boundary"
    );
    assert!(!done.part_path.exists());
    assert!(!done.meta_path.exists());

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// A body longer than the declared Content-Range end is a protocol error,
// even when the surplus would exactly fill the segment: the declared
// range is bytes <start>-<start+99>, but Content-Length and body run to
// EOF. Accepting the surplus would splice undeclared bytes into the
// .part; the download must fail and publish nothing.
#[tokio::test]
async fn body_longer_than_declared_content_range_fails() {
    let dir = fresh_dir("long_declared_range");
    let body = payload(100_000);
    let total = body.len();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                total,
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, _e) = req.range().unwrap_or((0, total - 1));
        let head = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
            total - s,
            s,
            s + 99,
            total
        )
        .into_bytes();
        vec![Step::Write(head), Step::Write(body[s..].to_vec())]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| cfg.segments_per_download = 1);
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    let done = wait_within(&mut rx, id, is_final, 10)
        .await
        .expect("overlong declared-range download must finish");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert!(
        !done.target_path.exists(),
        "bytes past the declared Content-Range end must not publish a target"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// Fresh validatorless single segment: no ETag/Last-Modified anywhere, so
// the ranged retry could splice a changed same-size file. The download
// must restart as a rangeless single stream instead of issuing a Range
// request, and still complete byte-identical.
#[tokio::test]
async fn validatorless_fresh_single_segment_uses_rangeless_single_stream() {
    let dir = fresh_dir("validatorless_single");
    let body = payload(100_000);
    let total = body.len();
    let handler_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(total, "Accept-Ranges: bytes\r\n"))];
        }
        if req.range().is_some() {
            // A ranged answer here would let the old single-segment path
            // complete; fail it so only the single-stream restart can.
            return vec![Step::Write(
                b"HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )];
        }
        let mut out = head_ok(total, "");
        // head_ok is a 200 head; reuse it as the GET response head.
        out.extend_from_slice(&handler_body);
        vec![Step::Write(out)]
    });
    let (url, log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| cfg.segments_per_download = 1);
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    let done = wait_within(&mut rx, id, is_final, 10)
        .await
        .expect("validatorless single-segment download must finish");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);
    let ranged_gets = log
        .lock()
        .expect("log")
        .iter()
        .filter(|req| req.method.eq_ignore_ascii_case("GET") && req.range().is_some())
        .count();
    assert_eq!(
        ranged_gets, 0,
        "no Range GET may be issued without a validator"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// R11: when the probe followed a redirect but ranged GETs on the redirect target are
// rejected (401/403/404/410), each worker retries on the original URL with its Range and
// If-Range headers intact and the download still completes byte-identical. The script
// servers cannot script per-path status sequences on one server (ParsedReq carries no
// path), so the origin and the redirect target are two script servers: the origin 302s
// HEAD probes to the target, the target answers HEAD but rejects every ranged GET, and
// the origin itself serves the ranges on GET.
#[tokio::test]
async fn redirect_target_range_rejection_retries_on_original_url() {
    for target_status in [401u16, 403, 404, 410] {
        let dir = fresh_dir(&format!("redir_fallback_{target_status}"));
        let body = payload(200_000);
        let target_body = body.clone();
        let (target_url, target_log, target_server) =
            spawn_script_server(Arc::new(move |req: &ParsedReq| {
                if req.method.eq_ignore_ascii_case("HEAD") {
                    return vec![Step::Write(head_ok(
                        target_body.len(),
                        "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                    ))];
                }
                vec![Step::Write(
                    format!(
                        "HTTP/1.1 {target_status} Rejected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .into_bytes(),
                )]
            }))
            .await;

        let location = target_url.clone();
        let source_body = body.clone();
        let (source_url, source_log, source_server) =
            spawn_script_server(Arc::new(move |req: &ParsedReq| {
                if req.method.eq_ignore_ascii_case("HEAD") {
                    return vec![Step::Write(
                        format!(
                            "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        )
                        .into_bytes(),
                    )];
                }
                match req.range() {
                    Some((s, e)) => {
                        let e = e.min(source_body.len() - 1);
                        vec![
                            Step::Write(partial_head(s, e, source_body.len(), "ETag: \"v1\"\r\n")),
                            Step::Write(source_body[s..=e].to_vec()),
                        ]
                    }
                    None => vec![
                        Step::Write(head_ok(source_body.len(), "ETag: \"v1\"\r\n")),
                        Step::Write(source_body.clone()),
                    ],
                }
            }))
            .await;

        let engine = engine_for(&dir, |_| {});
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &source_url);
        let done = wait_within(&mut rx, id, is_final, 15)
            .await
            .unwrap_or_else(|| panic!("redirect fallback (target {target_status}) never settled"));
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "target {target_status}: {:?}",
            done.status
        );
        assert_eq!(
            fs::read(&done.target_path).expect("read target"),
            body,
            "target {target_status}: fallback file must be byte-identical"
        );

        let target_gets: Vec<ParsedReq> = target_log
            .lock()
            .expect("target log")
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case("GET"))
            .cloned()
            .collect();
        assert!(
            !target_gets.is_empty(),
            "target {target_status}: ranged GETs must have hit the redirect target first"
        );
        assert!(
            target_gets.iter().all(|r| r.range().is_some()),
            "target {target_status}: target GETs must carry Range"
        );

        let source_gets: Vec<ParsedReq> = source_log
            .lock()
            .expect("source log")
            .iter()
            .filter(|r| r.method.eq_ignore_ascii_case("GET"))
            .cloned()
            .collect();
        assert!(
            !source_gets.is_empty(),
            "target {target_status}: retry must hit the original URL"
        );
        for req in &source_gets {
            assert!(
                req.range().is_some(),
                "target {target_status}: original-URL retry must carry Range, got {:?}",
                req.header("range")
            );
            assert_eq!(
                req.header("if-range"),
                Some("\"v1\""),
                "target {target_status}: original-URL retry must carry the probe If-Range"
            );
        }

        source_server.abort();
        target_server.abort();
        let _ = fs::remove_dir_all(&dir);
    }
}

// LG-R12-004 (R13): the probe's redirect target expires (ranged GETs get 403). The first
// worker claims the one-shot re-probe; the origin's second HEAD redirects to a fresh target
// whose validators/total match the probe, so the coordinator only observes the fresh URL
// into the shared cell and the ranged download completes byte-identical — exactly two HEADs
// reach the origin (probe + re-probe) and the fresh server serves the ranges.
#[tokio::test]
async fn redirect_expiry_reprobe_refreshes_target_and_completes() {
    let dir = fresh_dir("redir_reprobe_ok");
    let body = payload(200_000);

    let stale_body = body.clone();
    let (stale_url, _stale_log, stale_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    stale_body.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            vec![Step::Write(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )]
        }))
        .await;

    let fresh_body = body.clone();
    let (fresh_url, fresh_log, fresh_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    fresh_body.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            match req.range() {
                Some((s, e)) => {
                    let e = e.min(fresh_body.len() - 1);
                    vec![
                        Step::Write(partial_head(s, e, fresh_body.len(), "ETag: \"v1\"\r\n")),
                        Step::Write(fresh_body[s..=e].to_vec()),
                    ]
                }
                None => vec![
                    Step::Write(head_ok(fresh_body.len(), "ETag: \"v1\"\r\n")),
                    Step::Write(fresh_body.clone()),
                ],
            }
        }))
        .await;

    let head_counter = Arc::new(AtomicUsize::new(0));
    let stale_loc = stale_url.clone();
    let fresh_loc = fresh_url.clone();
    let heads_for_origin = Arc::clone(&head_counter);
    let (origin_url, origin_log, origin_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            let location = if req.method.eq_ignore_ascii_case("HEAD") {
                if heads_for_origin.fetch_add(1, Ordering::Relaxed) == 0 {
                    &stale_loc
                } else {
                    &fresh_loc
                }
            } else if heads_for_origin.load(Ordering::Relaxed) >= 2 {
                &fresh_loc
            } else {
                &stale_loc
            };
            vec![Step::Write(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes(),
            )]
        }))
        .await;

    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &origin_url);
    let done = wait_within(&mut rx, id, is_final, 15)
        .await
        .expect("re-probe download must settle");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(
        fs::read(&done.target_path).expect("read target"),
        body,
        "re-probed download must be byte-identical"
    );
    let origin_heads = origin_log
        .lock()
        .expect("origin log")
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("HEAD"))
        .count();
    assert_eq!(origin_heads, 2, "probe HEAD plus exactly one re-probe HEAD");
    let fresh_gets = fresh_log
        .lock()
        .expect("fresh log")
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("GET"))
        .count();
    assert!(fresh_gets > 0, "fresh target must serve the ranged GETs");

    origin_server.abort();
    stale_server.abort();
    fresh_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R12-004 (R13) + LG-R12-001 carry: the re-probe lands on a changed representation
// (etag v2, same total). The coordinator restarts single-stream and carries the fresh
// final URL through `RangedOutcome`, so the caller's rangeless retry GETs the fresh
// server — never the stale probe target.
#[tokio::test]
async fn redirect_reprobe_validator_change_carries_fresh_url_to_single_stream() {
    let dir = fresh_dir("redir_reprobe_carry");
    let stale_body = payload(200_000);
    let fresh_body = vec![0x5Au8; 200_000];

    let sb = stale_body.clone();
    let (stale_url, stale_log, stale_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    sb.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            match req.range() {
                Some(_) => vec![Step::Write(
                    b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                )],
                None => vec![
                    Step::Write(head_ok(sb.len(), "ETag: \"v1\"\r\n")),
                    Step::Write(sb.clone()),
                ],
            }
        }))
        .await;

    let fb = fresh_body.clone();
    let (fresh_url, _fresh_log, fresh_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    fb.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v2\"\r\n",
                ))];
            }
            match req.range() {
                Some((s, e)) => {
                    let e = e.min(fb.len() - 1);
                    vec![
                        Step::Write(partial_head(s, e, fb.len(), "ETag: \"v2\"\r\n")),
                        Step::Write(fb[s..=e].to_vec()),
                    ]
                }
                None => vec![
                    Step::Write(head_ok(fb.len(), "ETag: \"v2\"\r\n")),
                    Step::Write(fb.clone()),
                ],
            }
        }))
        .await;

    let head_counter = Arc::new(AtomicUsize::new(0));
    let stale_loc = stale_url.clone();
    let fresh_loc = fresh_url.clone();
    let heads = Arc::clone(&head_counter);
    let (origin_url, _origin_log, origin_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            let location = if req.method.eq_ignore_ascii_case("HEAD") {
                if heads.fetch_add(1, Ordering::Relaxed) == 0 {
                    &stale_loc
                } else {
                    &fresh_loc
                }
            } else if heads.load(Ordering::Relaxed) >= 2 {
                &fresh_loc
            } else {
                &stale_loc
            };
            vec![Step::Write(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes(),
            )]
        }))
        .await;

    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &origin_url);
    let done = wait_within(&mut rx, id, is_final, 15)
        .await
        .expect("validator-change re-probe download must settle");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert!(
        !done.supports_ranges,
        "single-stream restart must report supports_ranges == false"
    );
    assert_eq!(
        fs::read(&done.target_path).expect("read target"),
        fresh_body,
        "rangeless retry must deliver the fresh representation"
    );
    let stale_gets: Vec<ParsedReq> = stale_log
        .lock()
        .expect("stale log")
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("GET"))
        .cloned()
        .collect();
    assert!(
        stale_gets.iter().all(|r| r.range().is_some()),
        "stale target must see no rangeless GET, got {} GETs",
        stale_gets.len()
    );

    origin_server.abort();
    stale_server.abort();
    fresh_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R12-004 (R13) cap: the re-probed target also always rejects (403). The claim is
// one-shot and never reset, so the download fails bounded after at most the probe HEAD
// plus the single re-probe HEAD reach the origin.
#[tokio::test]
async fn redirect_reprobe_cap_fresh_target_always_rejects() {
    let dir = fresh_dir("redir_reprobe_cap");
    let body = payload(200_000);

    let stale_body = body.clone();
    let (stale_url, _stale_log, stale_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    stale_body.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            vec![Step::Write(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )]
        }))
        .await;

    let fresh_body = body.clone();
    let (fresh_url, _fresh_log, fresh_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(
                    fresh_body.len(),
                    "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
                ))];
            }
            vec![Step::Write(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )]
        }))
        .await;

    let head_counter = Arc::new(AtomicUsize::new(0));
    let stale_loc = stale_url.clone();
    let fresh_loc = fresh_url.clone();
    let heads = Arc::clone(&head_counter);
    let (origin_url, origin_log, origin_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            let location = if req.method.eq_ignore_ascii_case("HEAD") {
                if heads.fetch_add(1, Ordering::Relaxed) == 0 {
                    &stale_loc
                } else {
                    &fresh_loc
                }
            } else if heads.load(Ordering::Relaxed) >= 2 {
                &fresh_loc
            } else {
                &stale_loc
            };
            vec![Step::Write(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes(),
            )]
        }))
        .await;

    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &origin_url);
    let done = wait_within(&mut rx, id, is_final, 15)
        .await
        .expect("always-rejecting re-probe download must settle");
    assert!(
        matches!(done.status, DownloadStatus::Failed { .. }),
        "{:?}",
        done.status
    );
    let origin_heads = origin_log
        .lock()
        .expect("origin log")
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("HEAD"))
        .count();
    assert!(
        origin_heads <= 2,
        "re-probe must be capped at one extra HEAD, got {origin_heads}"
    );

    origin_server.abort();
    stale_server.abort();
    fresh_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claim_or_steal_segment_claims_unclaimed_segments_in_order() {
    let seg0 = Arc::new(ActiveSegment {
        bounds: Mutex::new(SegmentBounds {
            start: 0,
            pos: 100,
            end: 255,
        }),
        downloaded: Arc::new(AtomicU64::new(0)),
        len: Arc::new(AtomicU64::new(256)),
    });
    let seg1 = Arc::new(ActiveSegment {
        bounds: Mutex::new(SegmentBounds {
            start: 256,
            pos: 256,
            end: 511,
        }),
        downloaded: Arc::new(AtomicU64::new(0)),
        len: Arc::new(AtomicU64::new(256)),
    });
    let table = Mutex::new(WorkTable {
        segments: vec![Arc::clone(&seg0), Arc::clone(&seg1)],
        next_unclaimed: 0,
    });

    let first = claim_or_steal_segment(&table, None)
        .ok()
        .expect("first claim result")
        .expect("first claim");
    assert!(Arc::ptr_eq(&first.0, &seg0));
    assert_eq!((first.1, first.2), (100, 255));

    let second = claim_or_steal_segment(&table, None)
        .ok()
        .expect("second claim result")
        .expect("second claim");
    assert!(Arc::ptr_eq(&second.0, &seg1));
    assert_eq!((second.1, second.2), (256, 511));

    // Both remainders are below the split floor, so nothing is stolen.
    assert!(
        claim_or_steal_segment(&table, None)
            .ok()
            .expect("third claim result")
            .is_none()
    );
    assert_eq!(table.lock().expect("table").next_unclaimed, 2);
}

#[test]
fn claim_or_steal_segment_splits_tail_without_overlap() {
    let seg0 = Arc::new(ActiveSegment {
        bounds: Mutex::new(SegmentBounds {
            start: 0,
            pos: 100,
            end: (4 * 1024 * 1024) - 1,
        }),
        downloaded: Arc::new(AtomicU64::new(100)),
        len: Arc::new(AtomicU64::new(4 * 1024 * 1024)),
    });
    let table = Mutex::new(WorkTable {
        segments: vec![Arc::clone(&seg0)],
        next_unclaimed: 1,
    });
    let counters: SegmentCounterList = Arc::new(Mutex::new(vec![(
        Arc::clone(&seg0.downloaded),
        Arc::clone(&seg0.len),
    )]));

    let stolen = claim_or_steal_segment(&table, Some(&counters))
        .ok()
        .expect("steal result")
        .expect("steal");
    let b0 = seg0.bounds.lock().expect("b0");
    assert_eq!(b0.end + 1, stolen.1, "disjoint boundary");
    assert_eq!(stolen.2, (4 * 1024 * 1024) - 1);
    assert_eq!(counters.lock().expect("counters").len(), 2);
    // The returned Arc is the very segment stored in the table (moved in,
    // cloned once for the caller) and the counters entry points at the
    // same downloaded/len atomics as that stored segment.
    {
        let table_guard = table.lock().expect("table");
        let stored = table_guard.segments.last().expect("stolen segment stored");
        assert!(Arc::ptr_eq(&stolen.0, stored));
        let counters_guard = counters.lock().expect("counters");
        assert!(Arc::ptr_eq(&counters_guard[1].0, &stored.downloaded));
        assert!(Arc::ptr_eq(&counters_guard[1].1, &stored.len));
    }
}

// LG-R14-P3: generation versioning on the redirect-target cell. A worker observe tagged
// with the generation read at its attempt start applies only while the cell is still on
// that generation; the coordinator's re-probe observe (`observe_fresh`) bumps the
// generation, after which stale in-flight worker observes are ignored.
#[test]
fn redirect_target_cell_generation_guards_stale_worker_observe() {
    let cell = RedirectTargetCell::new(Arc::from("https://example.test/old"));
    let (gen0, url) = cell
        .current_with_generation()
        .expect("initial target present");
    assert_eq!(gen0, 0);
    assert_eq!(&*url, "https://example.test/old");
    assert_eq!(cell.current().as_deref(), Some("https://example.test/old"));

    // Same-generation worker observe applies and does not bump the generation.
    cell.observe(Arc::from("https://example.test/worker"), gen0);
    let (generation, url) = cell.current_with_generation().expect("target present");
    assert_eq!(generation, 0);
    assert_eq!(&*url, "https://example.test/worker");

    // Coordinator re-probe refresh increments the generation.
    cell.observe_fresh(Arc::from("https://example.test/fresh"));
    let (gen1, url) = cell.current_with_generation().expect("target present");
    assert_eq!(gen1, 1);
    assert_eq!(&*url, "https://example.test/fresh");

    // A stale worker observe from an attempt started at gen0 is ignored.
    cell.observe(Arc::from("https://example.test/stale"), gen0);
    let (generation, url) = cell.current_with_generation().expect("target present");
    assert_eq!(generation, 1);
    assert_eq!(&*url, "https://example.test/fresh");

    // A worker observe at the current generation applies again.
    cell.observe(Arc::from("https://example.test/newer"), gen1);
    let (generation, url) = cell.current_with_generation().expect("target present");
    assert_eq!(generation, 1);
    assert_eq!(&*url, "https://example.test/newer");

    // A second fresh observe bumps again and invalidates gen1 stragglers.
    cell.observe_fresh(Arc::from("https://example.test/fresh-2"));
    let (gen2, url) = cell.current_with_generation().expect("target present");
    assert_eq!(gen2, 2);
    assert_eq!(&*url, "https://example.test/fresh-2");
    cell.observe(Arc::from("https://example.test/stale-2"), gen1);
    assert_eq!(
        cell.current().as_deref(),
        Some("https://example.test/fresh-2")
    );

    // Generation versioning must not disturb the one-shot re-probe claim.
    assert!(cell.try_claim_reprobe());
    assert!(!cell.try_claim_reprobe());
}

// LG-R17-002: the outcome fill prefers the coordinator's stored fresh target (pinned with
// the generation its `observe_fresh` produced) over a same-generation worker observe that
// overwrote the slot without bumping the generation; a newer `observe_fresh` still wins,
// and with no stored fresh target the cell's current target is used unchanged.
#[test]
fn redirect_target_cell_outcome_fill_prefers_coordinator_fresh() {
    let cell = RedirectTargetCell::new(Arc::from("https://example.test/old"));
    assert_eq!(
        cell.outcome_final_url(None).as_deref(),
        Some("https://example.test/old")
    );

    assert!(cell.try_claim_reprobe());
    let generation = cell.observe_fresh(Arc::from("https://example.test/fresh"));
    assert_eq!(generation, 1);

    // A worker attempt started at the fresh generation observes a different target into
    // the slot (same generation, no bump): the cell moves, the stored fresh target does not.
    cell.observe(Arc::from("https://example.test/worker"), generation);
    assert_eq!(
        cell.current().as_deref(),
        Some("https://example.test/worker")
    );
    assert_eq!(
        cell.outcome_final_url(Some((generation, Arc::from("https://example.test/fresh"))))
            .as_deref(),
        Some("https://example.test/fresh"),
        "the coordinator's differ-branch fresh target must win the outcome fill"
    );

    // A newer coordinator observe moves the cell past the stored generation and wins.
    let newer_generation = cell.observe_fresh(Arc::from("https://example.test/fresh-2"));
    assert_eq!(newer_generation, 2);
    assert_eq!(
        cell.outcome_final_url(Some((generation, Arc::from("https://example.test/fresh"))))
            .as_deref(),
        Some("https://example.test/fresh-2")
    );
    assert_eq!(
        cell.outcome_final_url(None).as_deref(),
        Some("https://example.test/fresh-2")
    );
}

// LG-R19 rider (LOW-7): ignored micro-harness timing the per-attempt header
// setup. Compares (a) the legacy inline sequence - `same_origin` twice (cookie
// + auth gates) plus `referer_for_request` plus `header_value_is_valid` on the
// ua/referer/cookie/auth/validator values - against (b) the factored
// `attempt_header_setup` (one `same_origin`, one referer, spawn-fixed validity
// bools passed in) and (c) the cache-hit path of
// `cached_attempt_header_setup` (full active-URL string equality only, after
// the first fill). Run explicitly:
//   cargo test --release measure_attempt_header_setup -- --ignored --nocapture
#[test]
#[ignore = "micro-harness: run explicitly with --ignored --nocapture"]
fn measure_attempt_header_setup() {
    const ITERATIONS: usize = 100_000;
    let original_url = "https://example.test/file.zip?token=secret";
    let active_url = "https://cdn.example.test/file.zip";
    let referrer = "https://example.test/watch?v=1";
    let user_agent = "LeanGet/1.0";
    let cookies = "session=abc";
    let auth = "Bearer xyz";
    let validator = "\"etag123\"";
    // Spawn-fixed validity bools, as precomputed once per worker spawn.
    let ua_valid = header_value_is_valid(user_agent);
    let cookie_valid = header_value_is_valid(cookies);
    let auth_valid = header_value_is_valid(auth);
    let validator_valid = header_value_is_valid(validator);

    // (a) legacy inline sequence
    let legacy_start = Instant::now();
    for _ in 0..ITERATIONS {
        let _ua = header_value_is_valid(user_agent);
        let send_referer = referer_for_request(referrer, active_url);
        let _referer = send_referer.as_deref().is_some_and(header_value_is_valid);
        let _cookie_gate = same_origin(original_url, active_url) && header_value_is_valid(cookies);
        let _auth_gate = same_origin(original_url, active_url) && header_value_is_valid(auth);
        let _validator = header_value_is_valid(validator);
        std::hint::black_box((send_referer, _cookie_gate, _auth_gate));
    }
    let legacy = legacy_start.elapsed();

    // (b) factored fn, recomputed every attempt
    let factored_start = Instant::now();
    for _ in 0..ITERATIONS {
        let setup = attempt_header_setup(
            original_url,
            active_url,
            Some(referrer),
            ua_valid,
            cookie_valid,
            auth_valid,
            validator_valid,
        );
        std::hint::black_box(&setup.send_referer);
    }
    let factored = factored_start.elapsed();

    // (c) factored fn with the worker cache (same active URL every attempt)
    let mut cache: Option<AttemptHeaderCache> = None;
    let cached_start = Instant::now();
    for _ in 0..ITERATIONS {
        let setup = cached_attempt_header_setup(
            &mut cache,
            original_url,
            active_url,
            Some(referrer),
            ua_valid,
            cookie_valid,
            auth_valid,
            validator_valid,
        );
        std::hint::black_box(&setup.send_referer);
    }
    let cached = cached_start.elapsed();

    eprintln!(
        "attempt header setup x{ITERATIONS}: legacy={:?} factored={:?} cached={:?}",
        legacy, factored, cached
    );
}
#[test]
fn validatorless_fresh_download_always_falls_back_to_single_stream() {
    // Deliberately changed from the old multi-segment-only rule: a fresh
    // single segment splices just the same on its retry after a
    // mid-transfer drop, because no If-Range validator exists to prove
    // the representation stayed the same. Segment count no longer
    // matters; every fresh validatorless download restarts at byte 0 as
    // a single stream.
    assert!(validatorless_fresh_fallback(None, false));
    assert!(validatorless_fresh_fallback(Some("  "), false));
    assert!(!validatorless_fresh_fallback(Some("\"v1\""), false));
    // LG-004: resumed downloads keep the ranged path even without a
    // validator, so the strict total-conflict failure still fires.
    assert!(!validatorless_fresh_fallback(None, true));
    assert!(!validatorless_fresh_fallback(Some("  "), true));
}

#[test]
fn poisoned_segment_bounds_fail_instead_of_silently_skipping() {
    let seg = Arc::new(ActiveSegment {
        bounds: Mutex::new(SegmentBounds {
            start: 0,
            pos: 0,
            end: 255,
        }),
        downloaded: Arc::new(AtomicU64::new(0)),
        len: Arc::new(AtomicU64::new(256)),
    });
    let seg2 = Arc::clone(&seg);
    let joined = std::thread::spawn(move || {
        let _guard = seg2.bounds.lock().expect("lock bounds");
        panic!("poison the bounds lock");
    })
    .join();
    assert!(joined.is_err());
    assert!(matches!(seg.current_range(), Err(SegmentErr::Failed(_))));
    let table = Mutex::new(WorkTable {
        segments: vec![seg],
        next_unclaimed: 0,
    });
    assert!(matches!(
        claim_or_steal_segment(&table, None),
        Err(SegmentErr::Failed(_))
    ));
}

fn test_download_item(
    dir: &std::path::Path,
    id: u64,
    url: String,
    filename: &str,
    total_bytes: Option<u64>,
    supports_ranges: bool,
    etag: Option<String>,
) -> DownloadItem {
    DownloadItem {
        id: DownloadId(id),
        url,
        filename: filename.to_string(),
        target_path: dir.join(filename),
        part_path: dir.join(format!("{filename}.leanget.part")),
        meta_path: dir.join(format!("{filename}.leanget.meta")),
        status: DownloadStatus::Downloading,
        total_bytes,
        downloaded_bytes: 0,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges,
        etag,
        last_modified: None,
        referrer: None,
        user_agent: None,
        cookies: None,
        had_cookies: false,
        url_auth_header: None,
        had_url_auth: false,
        post_phase: None,
        post_started_unix: None,
        created_at_unix: 0,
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
    }
}

#[tokio::test]
async fn ranged_segment_flush_disk_full_keeps_committed_progress() {
    let dir = fresh_dir("ranged_flush_disk_full");
    let part_path = dir.join("payload.bin.leanget.part");
    let file = Arc::new(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&part_path)
            .expect("open part"),
    );
    let seg = Arc::new(ActiveSegment {
        bounds: Mutex::new(SegmentBounds {
            start: 0,
            pos: 0,
            end: 63,
        }),
        downloaded: Arc::new(AtomicU64::new(0)),
        len: Arc::new(AtomicU64::new(64)),
    });
    let total_live = Arc::new(AtomicU64::new(0));

    let mut first_chunk = b"0123456789abcdef".to_vec();
    let done = match flush_segment_buf(&file, &seg, &mut first_chunk, &total_live).await {
        Ok(done) => done,
        Err(_) => panic!("first flush should succeed"),
    };
    assert!(!done);
    assert_eq!(seg.bounds.lock().expect("bounds").pos, 16);
    assert_eq!(seg.downloaded.load(Ordering::Relaxed), 16);
    assert_eq!(total_live.load(Ordering::Relaxed), 16);

    let _fault =
        fault_inject::inject_write_faults(&file, vec![fault_inject::WriteFault::Error(112)], None);
    let mut second_chunk = b"ghijklmnopqrstuv".to_vec();
    let err = flush_segment_buf(&file, &seg, &mut second_chunk, &total_live).await;
    assert!(
        matches!(err, Err(SegmentErr::Failed(_))),
        "disk full flush must fail"
    );
    assert_eq!(seg.bounds.lock().expect("bounds").pos, 16);
    assert_eq!(seg.downloaded.load(Ordering::Relaxed), 16);
    assert_eq!(total_live.load(Ordering::Relaxed), 16);
    assert_eq!(fs::metadata(&part_path).expect("meta").len(), 16);

    drop(file);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_stream_write_disk_full_truncates_to_committed_offset() {
    let dir = fresh_dir("ss_write_disk_full");
    let part_path = dir.join("payload.bin.leanget.part");
    let committed = b"0123456789abcdef";
    let file = Arc::new(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&part_path)
            .expect("open part"),
    );
    write_all_at(&file, committed, 0).expect("commit initial bytes");

    let _fault = fault_inject::inject_write_faults(
        &file,
        vec![
            fault_inject::WriteFault::Short(6),
            fault_inject::WriteFault::Error(112),
        ],
        None,
    );
    let mut write_buf = b"ghijklmnopqrstuv".to_vec();
    let mut spare_buf = Vec::new();
    let mut offset = committed.len() as u64;
    let live_bytes = Arc::new(AtomicU64::new(offset));
    let mut pending = Some(PendingSingleStreamWrite {
        bytes: write_buf.len(),
        handle: spawn_flush_single_stream_buf(&file, &mut write_buf, offset),
    });

    let err = drain_pending_single_stream_or_truncate(
        &file,
        &mut pending,
        &mut spare_buf,
        &mut offset,
        &live_bytes,
    )
    .await;
    assert!(
        matches!(err, Err(TaskAbort::Failed(_))),
        "partial write + disk full must fail"
    );
    assert_eq!(offset, committed.len() as u64);
    assert_eq!(live_bytes.load(Ordering::Relaxed), committed.len() as u64);
    assert_eq!(
        fs::read(&part_path).expect("read part after truncate"),
        committed,
        "failed single-stream write must truncate .part back to committed offset"
    );

    drop(file);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_stream_final_sync_failure_aborts_without_publishing() {
    let dir = fresh_dir("ss_final_sync_fail");
    let body = payload(64);
    let (url, _log, server) = spawn_script_server(chunked_get_handler(64, body)).await;
    let engine = engine_for(&dir, |_| {});
    let mut item = test_download_item(&dir, 1, url.clone(), "payload.bin", Some(64), false, None);
    let part_handle = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&item.part_path)
        .expect("pre-create part");
    let _sync_fault = fault_inject::inject_sync_faults(&part_handle, vec![Some(112)], Some(112));

    let resp = reqwest::Client::new().get(&url).send().await.expect("GET");
    let (_tx, cancel_rx) = watch::channel(StopReason::Running);
    let live_bytes = Arc::new(AtomicU64::new(0));
    let res = engine
        .run_single_stream_from_response(&mut item, resp, &cancel_rx, &live_bytes)
        .await;
    assert!(
        matches!(res, Err(TaskAbort::Failed(ref msg)) if msg.contains("failed to flush")),
        "expected final sync failure"
    );
    assert!(!item.target_path.exists(), "target must not be published");

    drop(part_handle);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ranged_final_sync_failure_returns_unsynced_abort() {
    let dir = fresh_dir("ranged_final_sync_fail");
    let body = payload(128);
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(body)),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::ZERO,
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;
    let engine = engine_for(&dir, |_| {});
    let item = test_download_item(
        &dir,
        2,
        url.clone(),
        "ranged.bin",
        Some(128),
        true,
        Some("\"v1\"".to_string()),
    );
    let probe = ProbeResult {
        final_url: url.clone(),
        total_bytes: Some(128),
        supports_ranges: true,
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        date: None,
        content_disposition: None,
        content_type: None,
    };
    let mut meta = PartMeta {
        url,
        total_bytes: Some(128),
        supports_ranges: true,
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        segments: vec![SegmentState {
            index: 0,
            start: 0,
            end: 127,
            downloaded: 0,
        }],
        integrity: None,
    };
    let shared_file = Arc::new(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&item.part_path)
            .expect("open part"),
    );
    let _sync_fault = fault_inject::inject_sync_faults(&shared_file, vec![Some(112)], Some(112));
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");
    let (_tx, cancel_rx) = watch::channel(StopReason::Running);
    let context = RangedContext {
        max_segments: 1,
        shared_file: Arc::clone(&shared_file),
        cancel_rx,
        live_bytes: Arc::new(AtomicU64::new(0)),
        expected_dir,
    };

    let res = engine
        .run_ranged_segments(&item, &probe, &mut meta, context)
        .await;
    assert!(
        matches!(
            res,
            Err(RangedOutcome::Abort {
                abort: TaskAbort::Failed(_),
                part_synced: false,
            })
        ),
        "ranged final sync failure must abort with part_synced = false"
    );
    assert!(!item.target_path.exists(), "target must not be published");

    drop(shared_file);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn periodic_meta_flush_skips_save_when_sync_fails() {
    let dir = fresh_dir("periodic_sync_fail");
    let part_path = dir.join("payload.bin.leanget.part");
    let meta_path = dir.join("payload.bin.leanget.meta");
    let shared_file = Arc::new(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&part_path)
            .expect("open part"),
    );
    let meta = PartMeta {
        url: "https://example.invalid/payload.bin".to_string(),
        total_bytes: Some(128),
        supports_ranges: true,
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        segments: vec![SegmentState {
            index: 0,
            start: 0,
            end: 127,
            downloaded: 64,
        }],
        integrity: None,
    };
    let _sync_fault = fault_inject::inject_sync_faults(&shared_file, vec![Some(112)], Some(112));
    let mut saved = false;
    if sync_part_file(&shared_file).await {
        saved = save_part_meta_presealed_async(meta_path.clone(), &meta, None).await;
    }
    assert!(
        !saved,
        "meta save must be skipped when sync_part_file fails"
    );
    assert!(
        !meta_path.exists(),
        "no .leanget.meta may be written on sync failure"
    );

    drop(shared_file);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn ranged_dir_swap_skips_meta_save_and_leaves_replacement_empty() {
    let dir = fresh_dir("ranged_dir_swap");
    let dir_a = dir.join("dir_a");
    let dir_b = dir.join("dir_b");
    fs::create_dir_all(&dir_a).expect("create dir_a");
    fs::create_dir_all(&dir_b).expect("create dir_b");
    let work_dir = dir.join("work");
    std::os::windows::fs::symlink_dir(&dir_a, &work_dir).expect("work -> dir_a");

    // Capture `expected_dir` while `work_dir` resolves to `dir_a`.
    let expected_dir = crate::io::win32_file::dir_identity(&work_dir).expect("dir_a identity");
    let body = payload(128);
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let url = format!("http://{addr}/ranged.bin");

    let swapped = Arc::new(AtomicBool::new(false));
    let swapped_srv = Arc::clone(&swapped);
    let work_dir_srv = work_dir.clone();
    let dir_b_srv = dir_b.clone();
    let body_srv = body.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let mut req_buf = [0u8; 4096];
            let Ok(n) = socket.read(&mut req_buf).await else {
                break;
            };
            if n == 0 {
                continue;
            }
            if !swapped_srv.swap(true, Ordering::SeqCst) {
                // Swap `work` from `dir_a` -> `dir_b` on the first range request
                // while `shared_file` remains open inside `dir_a`.
                let _ = fs::remove_dir(&work_dir_srv);
                let _ = std::os::windows::fs::symlink_dir(&dir_b_srv, &work_dir_srv);
            }
            let headers = format!(
                "HTTP/1.1 206 Partial Content\r\n\
                 Content-Length: {}\r\n\
                 Content-Range: bytes 0-{}/{}\r\n\
                 ETag: \"v1\"\r\n\
                 Connection: close\r\n\r\n",
                body_srv.len(),
                body_srv.len() - 1,
                body_srv.len()
            );
            let _ = socket.write_all(headers.as_bytes()).await;
            let _ = socket.write_all(&body_srv).await;
            let _ = socket.shutdown().await;
        }
    });

    let engine = engine_for(&dir, |_| {});
    let item = test_download_item(
        &work_dir,
        7,
        url.clone(),
        "ranged.bin",
        Some(body.len() as u64),
        true,
        Some("\"v1\"".to_string()),
    );
    let probe = ProbeResult {
        final_url: url.clone(),
        total_bytes: Some(body.len() as u64),
        supports_ranges: true,
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        date: None,
        content_disposition: None,
        content_type: None,
    };
    let mut meta = PartMeta {
        url,
        total_bytes: Some(body.len() as u64),
        supports_ranges: true,
        etag: Some("\"v1\"".to_string()),
        last_modified: None,
        segments: vec![SegmentState {
            index: 0,
            start: 0,
            end: (body.len() - 1) as u64,
            downloaded: 0,
        }],
        integrity: None,
    };
    let shared_file = Arc::new(
        fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&item.part_path)
            .expect("open part in dir_a"),
    );
    let (_tx, cancel_rx) = watch::channel(StopReason::Running);
    let context = RangedContext {
        max_segments: 1,
        shared_file: Arc::clone(&shared_file),
        cancel_rx,
        live_bytes: Arc::new(AtomicU64::new(0)),
        expected_dir,
    };

    let _ = engine
        .run_ranged_segments(&item, &probe, &mut meta, context)
        .await;
    drop(shared_file);
    server.abort();

    assert!(
        swapped.load(Ordering::SeqCst),
        "directory swap must have fired"
    );
    assert_ne!(
        crate::io::win32_file::dir_identity(&work_dir),
        Some(expected_dir),
        "work_dir must now point to dir_b"
    );
    assert!(
        !dir_b.join("ranged.bin.leanget.meta").exists(),
        "no .leanget.meta may be written into the replacement directory"
    );
    assert!(
        !dir_b.join("ranged.bin").exists(),
        "nothing may be published into dir_b"
    );
    assert_eq!(
        fs::read_dir(&dir_b).expect("read dir_b").count(),
        0,
        "dir_b must remain empty"
    );
    assert_eq!(
        fs::read(dir_a.join("ranged.bin.leanget.part")).expect("dir_a part"),
        body,
        "open .part handle must keep writing to dir_a"
    );

    drop(engine);
    let _ = fs::remove_dir(&work_dir);
    let _ = fs::remove_dir_all(&dir);
}

fn slow_drip_steps(total: usize, byte: u8, interval: Duration) -> Vec<Step> {
    let mut steps = Vec::with_capacity(total * 2);
    for _ in 0..total {
        steps.push(Step::Write(vec![byte]));
        steps.push(Step::Sleep(interval));
    }
    steps
}

#[tokio::test]
async fn ranged_slow_drip_aborts_at_connection_time_budget() {
    let dir = fresh_dir("slow_drip_ranged");
    let total = 100usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                total,
                "Accept-Ranges: bytes\r\nETag: \"drip-v1\"\r\n",
            ))];
        }
        let (s, e) = req.range().unwrap_or((0, total - 1));
        let len = e - s + 1;
        let mut steps = vec![Step::Write(partial_head(
            s,
            e,
            total,
            "ETag: \"drip-v1\"\r\n",
        ))];
        steps.extend(slow_drip_steps(len, 0x41, Duration::from_millis(80)));
        steps
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let mut cfg = test_config(&dir);
    cfg.segments_per_download = 1;
    let engine = DownloadEngine::new_with_timeouts_and_budget(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
        Duration::from_secs(2),
        Duration::from_secs(2),
        Some(Duration::from_millis(250)),
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let failed = wait_within(&mut rx, id, is_final, 5)
        .await
        .expect("ranged slow-drip download should abort at budget");
    match &failed.status {
        DownloadStatus::Failed { error: reason } => {
            assert!(
                reason.contains("connection time budget exceeded"),
                "unexpected failure reason: {reason}"
            );
            assert!(
                !reason.contains("read idle timeout"),
                "must not misreport as read idle timeout: {reason}"
            );
        }
        other => panic!("expected Failed status, got {other:?}"),
    }
    assert!(
        !failed.target_path.exists(),
        "incomplete target must not be published"
    );
    assert!(
        failed.downloaded_bytes > 0 && failed.downloaded_bytes < total as u64,
        "expected partial committed progress, got {}",
        failed.downloaded_bytes
    );
    let part_len = fs::metadata(&failed.part_path)
        .expect("part file should remain for resume")
        .len();
    assert!(
        part_len >= failed.downloaded_bytes && part_len < total as u64,
        "part len {part_len} should preserve committed bytes {}",
        failed.downloaded_bytes
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_stream_slow_drip_aborts_at_connection_time_budget() {
    let dir = fresh_dir("slow_drip_single");
    let total = 100usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(total, ""))];
        }
        let mut steps = vec![Step::Write(head_ok(total, ""))];
        steps.extend(slow_drip_steps(total, 0x42, Duration::from_millis(80)));
        steps
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let cfg = test_config(&dir);
    let engine = DownloadEngine::new_with_timeouts_and_budget(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
        Duration::from_secs(2),
        Duration::from_secs(2),
        Some(Duration::from_millis(250)),
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let failed = wait_within(&mut rx, id, is_final, 5)
        .await
        .expect("single-stream slow-drip download should abort at budget");
    match &failed.status {
        DownloadStatus::Failed { error: reason } => {
            assert!(
                reason.contains("connection time budget exceeded"),
                "unexpected failure reason: {reason}"
            );
            assert!(
                !reason.contains("read idle timeout"),
                "must not misreport as read idle timeout: {reason}"
            );
        }
        other => panic!("expected Failed status, got {other:?}"),
    }
    assert!(
        !failed.target_path.exists(),
        "incomplete target must not be published"
    );
    assert!(
        failed.downloaded_bytes > 0 && failed.downloaded_bytes < total as u64,
        "expected partial committed progress, got {}",
        failed.downloaded_bytes
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn disabled_connection_time_budget_allows_slow_drip() {
    let dir = fresh_dir("slow_drip_disabled");
    let total = 6usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(total, ""))];
        }
        let mut steps = vec![Step::Write(head_ok(total, ""))];
        steps.extend(slow_drip_steps(total, 0x43, Duration::from_millis(80)));
        steps
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let mut cfg = test_config(&dir);
    cfg.global_speed_limit_bps = 2 * 1024 * 1024;
    cfg.focus_active = Some(true);
    let engine = DownloadEngine::new_with_timeouts_and_budget(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
        Duration::from_secs(2),
        Duration::from_secs(2),
        None,
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 5)
        .await
        .expect("slow-drip download with disabled budget should finish");
    assert_eq!(done.status, DownloadStatus::Completed);
    assert_eq!(
        fs::read(&done.target_path).expect("read target"),
        vec![0x43u8; total]
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn idle_timeout_still_reports_read_idle_timeout() {
    let dir = fresh_dir("idle_timeout_distinct");
    let handler: Handler = Arc::new(|req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(5000, ""))];
        }
        vec![
            Step::Write(head_ok(5000, "")),
            Step::Write(vec![1u8; 100]),
            Step::Hang,
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let cfg = test_config(&dir);
    let engine = DownloadEngine::new_with_timeouts_and_budget(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
        Duration::from_millis(200),
        Duration::from_secs(2),
        Some(Duration::from_secs(5)),
    )
    .expect("engine");
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let failed = wait_within(&mut rx, id, is_final, 5)
        .await
        .expect("stalled download should fail on read idle timeout");
    match &failed.status {
        DownloadStatus::Failed { error: reason } => {
            assert!(
                reason.contains("read idle timeout"),
                "unexpected failure reason: {reason}"
            );
            assert!(
                !reason.contains("connection time budget exceeded"),
                "must not misreport as budget error: {reason}"
            );
        }
        other => panic!("expected Failed status, got {other:?}"),
    }
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

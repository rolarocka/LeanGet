//! Shared mock HTTP servers and engine fixtures for the `core` test modules.

use std::collections::HashMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::watch;

use crate::config::{Config, PersistedState};
use crate::core::engine::{DownloadEngine, READ_IDLE_TIMEOUT};
use crate::core::model::{
    AddDownloadRequest, DownloadId, DownloadItem, DownloadStatus, EngineSnapshot,
};

#[derive(Clone)]
pub(crate) struct MockServerConfig {
    pub(crate) body: Arc<Mutex<Vec<u8>>>,
    pub(crate) etag: Arc<Mutex<String>>,
    pub(crate) accept_ranges: bool,
    pub(crate) chunk_delay: Duration,
    pub(crate) range_requests: Arc<AtomicUsize>,
}

pub(crate) async fn spawn_mock_server(
    cfg: MockServerConfig,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let base_url = format!("http://{addr}/payload.bin");

    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let cfg = cfg.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = stream.read(&mut buf).await.unwrap_or(0);
                if n == 0 {
                    return;
                }
                let req_text = String::from_utf8_lossy(&buf[..n]);
                let mut lines = req_text.lines();
                let first_line = lines.next().unwrap_or("");
                let method = first_line.split_whitespace().next().unwrap_or("GET");

                let mut range_hdr: Option<String> = None;
                let mut if_range_hdr: Option<String> = None;
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        if k.eq_ignore_ascii_case("range") {
                            range_hdr = Some(v.trim().to_string());
                        } else if k.eq_ignore_ascii_case("if-range") {
                            if_range_hdr = Some(v.trim().to_string());
                        }
                    }
                }

                let body = cfg.body.lock().expect("body").clone();
                let etag = cfg.etag.lock().expect("etag").clone();

                if method.eq_ignore_ascii_case("HEAD") {
                    let accept = if cfg.accept_ranges {
                        "Accept-Ranges: bytes\r\n"
                    } else {
                        ""
                    };
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {}\r\n{}Connection: close\r\n\r\n",
                        body.len(),
                        etag,
                        accept
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }

                let if_range_ok = if_range_hdr.as_deref().is_none_or(|v| v == etag);

                if cfg.accept_ranges
                    && if_range_ok
                    && let Some(range) = range_hdr
                    && let Some(spec) = range.strip_prefix("bytes=")
                    && let Some((s, e)) = spec.split_once('-')
                    && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                {
                    cfg.range_requests.fetch_add(1, Ordering::Relaxed);
                    let end = end.min(body.len().saturating_sub(1));
                    let slice = &body[start..=end];
                    let resp = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {}-{}/{}\r\nETag: {}\r\nConnection: close\r\n\r\n",
                        slice.len(),
                        start,
                        end,
                        body.len(),
                        etag
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    for chunk in slice.chunks(8192) {
                        if !cfg.chunk_delay.is_zero() {
                            tokio::time::sleep(cfg.chunk_delay).await;
                        }
                        if stream.write_all(chunk).await.is_err() {
                            return;
                        }
                    }
                    return;
                }

                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nETag: {}\r\nConnection: close\r\n\r\n",
                    body.len(),
                    etag
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.write_all(&body).await;
            });
        }
    });

    (base_url, handle)
}

pub(crate) async fn wait_for_status(
    rx: &mut watch::Receiver<EngineSnapshot>,
    id: DownloadId,
    pred: impl Fn(&DownloadStatus) -> bool,
) -> DownloadItem {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(item) = rx
            .borrow()
            .items
            .iter()
            .find(|i| i.id == id)
            .map(|i| (**i).clone())
            && pred(&item.status)
        {
            return item;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for download status"
        );
        let _ = tokio::time::timeout(Duration::from_millis(200), rx.changed()).await;
    }
}

pub(crate) fn test_config(dir: &Path) -> Config {
    Config {
        download_dir: dir.to_path_buf(),
        global_speed_limit_bps: 0,
        max_concurrent_downloads: 3,
        segments_per_download: 4,
        ..Config::default()
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedReq {
    pub(crate) method: String,
    pub(crate) headers: HashMap<String, String>,
}

impl ParsedReq {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    pub(crate) fn range(&self) -> Option<(usize, usize)> {
        let spec = self.header("range")?.strip_prefix("bytes=")?;
        let (s, e) = spec.split_once('-')?;
        Some((s.parse().ok()?, e.parse().ok()?))
    }
}

pub(crate) enum Step {
    Write(Vec<u8>),
    Sleep(Duration),
    Hang,
}

pub(crate) type Handler = Arc<dyn Fn(&ParsedReq) -> Vec<Step> + Send + Sync>;

pub(crate) type ReqLog = Arc<Mutex<Vec<ParsedReq>>>;

pub(crate) async fn spawn_script_server(
    handler: Handler,
) -> (String, ReqLog, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let log: ReqLog = Arc::new(Mutex::new(Vec::new()));
    let log_for_server = Arc::clone(&log);
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let handler = Arc::clone(&handler);
            let log = Arc::clone(&log_for_server);
            tokio::spawn(async move {
                let mut raw = Vec::new();
                let mut buf = [0u8; 2048];
                while !raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    raw.extend_from_slice(&buf[..n]);
                }
                let text = String::from_utf8_lossy(&raw).into_owned();
                let mut lines = text.split("\r\n");
                let method = lines
                    .next()
                    .unwrap_or("")
                    .split_whitespace()
                    .next()
                    .unwrap_or("")
                    .to_string();
                let mut headers = HashMap::new();
                for line in lines {
                    if let Some((k, v)) = line.split_once(':') {
                        headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
                    }
                }
                let req = ParsedReq { method, headers };
                log.lock().expect("log").push(req.clone());
                for step in handler(&req) {
                    match step {
                        Step::Write(bytes) => {
                            if stream.write_all(&bytes).await.is_err() {
                                return;
                            }
                        }
                        Step::Sleep(d) => tokio::time::sleep(d).await,
                        Step::Hang => tokio::time::sleep(Duration::from_secs(3600)).await,
                    }
                }
                let _ = stream.shutdown().await;
            });
        }
    });
    (format!("http://{addr}/payload.bin"), log, handle)
}

pub(crate) fn head_ok(len: usize, extra: &str) -> Vec<u8> {
    format!("HTTP/1.1 200 OK\r\nContent-Length: {len}\r\n{extra}Connection: close\r\n\r\n")
        .into_bytes()
}

pub(crate) fn partial_head(start: usize, end: usize, total: usize, extra: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{total}\r\n{extra}Connection: close\r\n\r\n",
        end - start + 1
    )
    .into_bytes()
}

/// Honest range-capable server: HEAD advertises ranges, GET honours `Range`.
pub(crate) fn ranged_handler(body: Vec<u8>, extra: &'static str) -> Handler {
    Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                body.len(),
                &format!("Accept-Ranges: bytes\r\n{extra}"),
            ))];
        }
        match req.range() {
            Some((s, e)) => {
                let e = e.min(body.len() - 1);
                vec![
                    Step::Write(partial_head(s, e, body.len(), extra)),
                    Step::Write(body[s..=e].to_vec()),
                ]
            }
            None => vec![
                Step::Write(head_ok(body.len(), extra)),
                Step::Write(body.clone()),
            ],
        }
    })
}

pub(crate) fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

pub(crate) fn fresh_dir(tag: &str) -> PathBuf {
    static DIR_SEQ: AtomicUsize = AtomicUsize::new(0);
    let seq = DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("leanget_eng_{tag}_{}_{seq}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    dir
}

pub(crate) fn engine_for(dir: &Path, tweak: impl FnOnce(&mut Config)) -> Arc<DownloadEngine> {
    let mut cfg = test_config(dir);
    tweak(&mut cfg);
    DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine")
}

pub(crate) async fn wait_within(
    rx: &mut watch::Receiver<EngineSnapshot>,
    id: DownloadId,
    pred: impl Fn(&DownloadStatus) -> bool,
    secs: u64,
) -> Option<DownloadItem> {
    wait_for_item_within(rx, id, |item| pred(&item.status), secs).await
}

/// Waits for a snapshot whose item matches `pred`, not just its status. A finished transfer is
/// `Finalizing` during post-processing (SHA-256/extraction) and `Completed` afterwards.
pub(crate) async fn wait_for_item_within(
    rx: &mut watch::Receiver<EngineSnapshot>,
    id: DownloadId,
    pred: impl Fn(&DownloadItem) -> bool,
    secs: u64,
) -> Option<DownloadItem> {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if let Some(item) = rx
            .borrow()
            .items
            .iter()
            .find(|i| i.id == id)
            .map(|i| (**i).clone())
            && pred(&item)
        {
            return Some(item);
        }
        if Instant::now() >= deadline {
            return None;
        }
        let _ = tokio::time::timeout(Duration::from_millis(100), rx.changed()).await;
    }
}

pub(crate) fn is_failed(s: &DownloadStatus) -> bool {
    matches!(s, DownloadStatus::Failed { .. })
}

pub(crate) fn is_final(s: &DownloadStatus) -> bool {
    matches!(s, DownloadStatus::Failed { .. } | DownloadStatus::Completed)
}

pub(crate) fn add_url(engine: &Arc<DownloadEngine>, url: &str) -> DownloadId {
    engine
        .add_download(AddDownloadRequest {
            url: url.to_string(),
            ..Default::default()
        })
        .expect("add")
}

pub(crate) fn engine_with_header_timeout(
    dir: &Path,
    header_timeout: Duration,
) -> Arc<DownloadEngine> {
    let cfg = test_config(dir);
    DownloadEngine::new_with_timeouts(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
        READ_IDLE_TIMEOUT,
        header_timeout,
    )
    .expect("engine")
}

pub(crate) async fn if_range_values(
    etag: Option<&'static str>,
    last_modified: Option<&'static str>,
) -> Vec<Option<String>> {
    let dir = fresh_dir("e6");
    let body = payload(100_000);
    let mut extra = String::new();
    if let Some(e) = etag {
        extra.push_str(&format!("ETag: {e}\r\n"));
    }
    if let Some(l) = last_modified {
        extra.push_str(&format!("Last-Modified: {l}\r\n"));
    }
    let extra: &'static str = Box::leak(extra.into_boxed_str());
    let (url, log, server) = spawn_script_server(ranged_handler(body.clone(), extra)).await;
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
    let values = log
        .lock()
        .expect("log")
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("GET"))
        .map(|r| r.header("if-range").map(str::to_string))
        .collect();
    server.abort();
    let _ = fs::remove_dir_all(&dir);
    values
}

pub(crate) fn chunked_get_handler(head_len: usize, body: Vec<u8>) -> Handler {
    Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(head_len, ""))];
        }
        let mut out =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n".to_vec();
        out.extend_from_slice(format!("{:x}\r\n", body.len()).as_bytes());
        out.extend_from_slice(&body);
        out.extend_from_slice(b"\r\n0\r\n\r\n");
        vec![Step::Write(out)]
    })
}

pub(crate) fn write_test_zip(path: &Path, files: &[(&str, &[u8])], links: &[(&str, &str)]) {
    use std::io::Write as _;
    let file = File::create(path).expect("zip create");
    let mut writer = zip::ZipWriter::new(file);
    let options = zip::write::SimpleFileOptions::default();
    for (name, data) in files {
        writer.start_file(*name, options).expect("zip entry");
        writer.write_all(data).expect("zip write");
    }
    for (name, target) in links {
        writer
            .add_symlink(*name, *target, options)
            .expect("zip symlink");
    }
    writer.finish().expect("zip finish");
}

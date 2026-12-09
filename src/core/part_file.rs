//! Crash-safe `.leanget.part` / `.leanget.meta` persistence and positional writes.

use std::fs::{self, File};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use crate::core::model::{PartMeta, SegmentState};
use crate::io::atomic_fs;
use crate::core::ranged::WorkTable;

pub(in crate::core) fn write_all_at(file: &File, mut buf: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !buf.is_empty() {
        let written = file.seek_write(buf, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "seek_write returned 0 bytes",
            ));
        }
        offset = offset.saturating_add(written as u64);
        buf = &buf[written..];
    }
    Ok(())
}

pub(in crate::core) fn sync_meta_from_work(table: &Mutex<WorkTable>, meta: &mut PartMeta) {
    let Ok(wt) = table.lock() else {
        return;
    };
    let mut segments = Vec::with_capacity(wt.segments.len());
    for (idx, seg) in wt.segments.iter().enumerate() {
        if let Ok(b) = seg.bounds.lock() {
            segments.push(SegmentState {
                index: idx as u8,
                start: b.start,
                end: b.end,
                downloaded: b.pos.saturating_sub(b.start),
            });
        }
    }
    if !segments.is_empty() {
        meta.segments = segments;
    }
}

/// Flushes the part file to stable storage off the async threads. Returns `false` on failure.
pub(in crate::core) async fn sync_part_file(file: &Arc<File>) -> bool {
    let file = Arc::clone(file);
    matches!(
        tokio::task::spawn_blocking(move || file.sync_data()).await,
        Ok(Ok(()))
    )
}

pub(in crate::core) fn load_part_meta(path: &Path) -> Option<PartMeta> {
    let raw = fs::read(path).ok()?;
    serde_json::from_slice(&raw).ok()
}

/// Reads resume metadata on the blocking pool so the 2-worker network runtime keeps servicing
/// in-flight bodies while the file is opened.
pub(in crate::core) async fn load_part_meta_async(path: PathBuf) -> Option<PartMeta> {
    tokio::task::spawn_blocking(move || load_part_meta(&path))
        .await
        .unwrap_or(None)
}

/// Persists resume metadata via [`write_atomic`](crate::io::atomic_fs::write_atomic) on the
/// blocking pool. The caller awaits it, so meta writes stay ordered behind the data sync.
pub(in crate::core) async fn save_part_meta_async(path: PathBuf, meta: PartMeta) -> bool {
    tokio::task::spawn_blocking(move || save_part_meta(&path, &meta))
        .await
        .unwrap_or(false)
}

/// Best-effort removal off the async worker threads.
pub(in crate::core) async fn remove_file_async(path: PathBuf) {
    let _ = tokio::task::spawn_blocking(move || fs::remove_file(path)).await;
}

/// `fs::create_dir_all` on the blocking pool.
pub(in crate::core) async fn create_dir_all_async(path: PathBuf) -> std::io::Result<()> {
    tokio::task::spawn_blocking(move || fs::create_dir_all(path))
        .await
        .map_err(std::io::Error::other)?
}

/// Positional write on the blocking pool, returning `buf` to the caller so the 256 KiB write
/// buffer keeps its allocation. Ordered per segment because each worker awaits its own future.
pub(in crate::core) async fn write_buf_at_async(
    file: &Arc<File>,
    buf: &mut Vec<u8>,
    offset: u64,
) -> std::io::Result<()> {
    if buf.is_empty() {
        return Ok(());
    }
    let file = Arc::clone(file);
    let bytes = std::mem::take(buf);
    let res = tokio::task::spawn_blocking(move || {
        let result = write_all_at(&file, &bytes, offset);
        (result, bytes)
    })
    .await;
    match res {
        Ok((result, mut returned)) => {
            returned.clear();
            *buf = returned;
            result
        }
        Err(join_err) => Err(std::io::Error::other(join_err)),
    }
}

/// Persists resume metadata. Failures are logged and reported to the caller via `false`.
pub(in crate::core) fn save_part_meta(path: &Path, meta: &PartMeta) -> bool {
    let bytes = match serde_json::to_vec(meta) {
        Ok(bytes) => bytes,
        Err(err) => {
            crate::io::diag::note(&format!("failed to encode resume metadata: {err}"));
            return false;
        }
    };
    match atomic_fs::write_atomic(path, &bytes) {
        Ok(()) => true,
        Err(err) => {
            crate::io::diag::note(&format!(
                "failed to save resume metadata for {}: {err}",
                path.display()
            ));
            false
        }
    }
}

pub(in crate::core) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::model::SegmentState;

    fn sample_meta() -> PartMeta {
        PartMeta {
            url: "https://example.com/file.bin".to_string(),
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            total_bytes: Some(1024),
            supports_ranges: true,
            segments: vec![SegmentState {
                index: 0,
                start: 0,
                end: 511,
                downloaded: 128,
            }],
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("leanget_part_{tag}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    #[tokio::test]
    async fn part_meta_roundtrips_through_the_blocking_helpers() {
        let dir = temp_dir("meta");
        create_dir_all_async(dir.clone()).await.expect("mkdir");
        let path = dir.join("download.leanget.meta");
        let meta = sample_meta();

        assert!(save_part_meta_async(path.clone(), meta.clone()).await);
        assert_eq!(load_part_meta_async(path.clone()).await, Some(meta));

        remove_file_async(path.clone()).await;
        assert!(!path.exists(), "remove_file_async must delete the file");

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn write_buf_at_async_writes_at_the_offset_and_reuses_the_buffer() {
        let dir = temp_dir("buf");
        create_dir_all_async(dir.clone()).await.expect("mkdir");
        let path = dir.join("download.leanget.part");
        let file = Arc::new(
            std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&path)
                .expect("open part"),
        );

        let mut buf = b"hello".to_vec();
        write_buf_at_async(&file, &mut buf, 4).await.expect("write");
        assert!(buf.is_empty(), "the buffer must be cleared for the next chunk");
        assert!(
            buf.capacity() >= 5,
            "the write buffer allocation must be reused, not dropped"
        );
        drop(file);

        let written = fs::read(&path).expect("read part");
        assert_eq!(&written[4..9], b"hello", "bytes must land at the given offset");
        assert_eq!(&written[..4], &[0, 0, 0, 0], "bytes before the offset stay zero");

        let _ = fs::remove_dir_all(&dir);
    }
}

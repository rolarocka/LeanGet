//! Crash-safe `.leanget.part` / `.leanget.meta` persistence and positional writes.

use std::fs::{self, File};
use std::os::windows::fs::FileExt;
use std::path::Path;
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

/// Persists resume metadata. Failures are logged and reported to the caller via `false`.
pub(in crate::core) fn save_part_meta(path: &Path, meta: &PartMeta) -> bool {
    let bytes = match serde_json::to_vec(meta) {
        Ok(bytes) => bytes,
        Err(err) => {
            eprintln!("[leanget] failed to encode resume metadata: {err}");
            return false;
        }
    };
    match atomic_fs::write_atomic(path, &bytes) {
        Ok(()) => true,
        Err(err) => {
            eprintln!("[leanget] failed to save resume metadata: {err}");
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

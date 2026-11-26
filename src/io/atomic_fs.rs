use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, thiserror::Error)]
pub enum FsError {
    #[error("I/O error on {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("failed to rename {from} -> {to}: {source}")]
    RenameFailed {
        from: PathBuf,
        to: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn is_transient_windows_lock(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::PermissionDenied {
        return true;
    }
    // ERROR_ACCESS_DENIED (5) or ERROR_SHARING_VIOLATION (32) from Windows Defender / indexers.
    matches!(err.raw_os_error(), Some(5) | Some(32))
}

/// Renames `from` to `to` with a short exponential backoff for transient Windows Defender
/// or file-watcher locks (`ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`).
pub fn rename_with_retry(from: &Path, to: &Path) -> Result<(), FsError> {
    const BACKOFF_MS: [u64; 8] = [25, 50, 75, 100, 150, 200, 300, 400];

    if let Some(parent) = to.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| FsError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let mut last_err = None;
    for (attempt, delay_ms) in BACKOFF_MS.iter().enumerate() {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(err) if is_transient_windows_lock(&err) && attempt + 1 < BACKOFF_MS.len() => {
                last_err = Some(err);
                std::thread::sleep(Duration::from_millis(*delay_ms));
            }
            Err(err) => {
                return Err(FsError::RenameFailed {
                    from: from.to_path_buf(),
                    to: to.to_path_buf(),
                    source: err,
                });
            }
        }
    }

    Err(FsError::RenameFailed {
        from: from.to_path_buf(),
        to: to.to_path_buf(),
        source: last_err.unwrap_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "rename retries exhausted")
        }),
    })
}

/// Atomically writes `bytes` to `path` by flushing a unique sibling `.tmp` file and renaming it.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), FsError> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|source| FsError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    let file_name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_string());
    let tmp_path = path.with_file_name(format!("{file_name}.tmp.{pid}.{seq}"));

    let write_result = (|| -> Result<(), FsError> {
        let mut file = File::create(&tmp_path).map_err(|source| FsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.write_all(bytes).map_err(|source| FsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.flush().map_err(|source| FsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        file.sync_data().map_err(|source| FsError::Io {
            path: tmp_path.clone(),
            source,
        })?;
        Ok(())
    })();

    if let Err(err) = write_result {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    if let Err(err) = rename_with_retry(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_creates_and_overwrites_file() {
        let dir = std::env::temp_dir().join(format!("leanget_atomic_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let target = dir.join("nested").join("config.toml");

        write_atomic(&target, b"first = 1\n").expect("first write");
        assert_eq!(fs::read(&target).expect("read first"), b"first = 1\n");

        write_atomic(&target, b"second = 2\n").expect("second write");
        assert_eq!(fs::read(&target).expect("read second"), b"second = 2\n");

        let _ = fs::remove_dir_all(&dir);
    }
}

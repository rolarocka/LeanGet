use super::*;
use crate::core::model::DownloadId;

#[test]
fn unc_download_folder_survives_state_load() {
    assert!(parent_is_local_disk_path(Path::new(
        r"\\nas\share\Downloads"
    )));
    assert!(parent_is_local_disk_path(Path::new(r"C:\Downloads")));
    assert!(!parent_is_local_disk_path(Path::new(r"\\?\C:\Downloads")));
    assert!(!parent_is_local_disk_path(Path::new(r"\\.\Downloads")));
    assert!(!parent_is_local_disk_path(Path::new(r"\Downloads")));
}

#[test]
fn config_round_trip_and_clamping() {
    let dir = std::env::temp_dir().join(format!("leanget_cfg_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("config.toml");

    let cfg = Config {
        download_dir: dir.clone(),
        global_speed_limit_bps: 5_000_000,
        max_concurrent_downloads: 99,
        segments_per_download: 0,
        theme: ThemeMode::OledDark,
        close_behavior: CloseBehavior::Quit,
        extension_id: "abcdefghijklmnop".to_string(),
        mini_window_pos: Some(MiniWindowPos {
            x: 100,
            y: 200,
            width: None,
            height: None,
        }),
        last_visible_mode: LastVisibleMode::Mini,
        ..Config::default()
    };
    cfg.save_to(&path).expect("save config");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.max_concurrent_downloads, 6);
    assert_eq!(loaded.segments_per_download, 1);
    assert_eq!(loaded.global_speed_limit_bps, 5_000_000);
    assert_eq!(loaded.theme, ThemeMode::OledDark);
    assert_eq!(
        loaded.mini_window_pos,
        Some(MiniWindowPos {
            x: 100,
            y: 200,
            width: None,
            height: None,
        })
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn main_window_size_round_trips_and_is_clamped() {
    let dir = std::env::temp_dir().join(format!("leanget_winsize_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("config.toml");

    let cfg = Config {
        download_dir: dir.clone(),
        main_window_size: Some(MainWindowSize {
            width: 1100,
            height: 700,
        }),
        ..Config::default()
    };
    cfg.save_to(&path).expect("save config");
    let loaded = Config::load_from(&path);
    assert_eq!(
        loaded.main_window_size,
        Some(MainWindowSize {
            width: 1100,
            height: 700
        })
    );

    let absurd = Config {
        download_dir: dir.clone(),
        main_window_size: Some(MainWindowSize {
            width: 10,
            height: 99_999,
        }),
        ..Config::default()
    };
    absurd.save_to(&path).expect("save config");
    let loaded = Config::load_from(&path);
    assert_eq!(
        loaded.main_window_size,
        Some(MainWindowSize {
            width: 640,
            height: 4320
        })
    );

    let _ = fs::remove_dir_all(&dir);
}

fn fresh_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("leanget_{tag}_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    dir
}

fn count_backups(dir: &Path, prefix: &str) -> usize {
    fs::read_dir(dir)
        .expect("read_dir")
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().starts_with(prefix))
        .count()
}

#[test]
fn non_utf8_config_is_backed_up_not_silently_overwritten() {
    let dir = fresh_dir("cfg_nonutf8");
    let path = dir.join("config.toml");
    let original: &[u8] = &[0xff, 0xfe, 0x00, 0x9f, b'x'];
    fs::write(&path, original).expect("write non-utf8");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.max_concurrent_downloads, 3);
    // The user's bytes must survive somewhere before any later save replaces config.toml.
    loaded.save_to(&path).expect("save defaults");
    let backup = dir.join("config.toml.corrupt");
    assert_eq!(fs::read(&backup).expect("backup exists"), original);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn unreadable_config_that_is_not_missing_is_preserved() {
    // A directory at the config path makes `read` fail with a non-NotFound error.
    // Documented data-loss semantics (CHANGELOG Unreleased, `load_blocked`):
    // a config that could not be read at load is never overwritten with
    // defaults and never moved aside — defaults live in memory, the save
    // is refused, and the unread original stays exactly where it was.
    let dir = fresh_dir("cfg_unreadable");
    let path = dir.join("config.toml");
    fs::create_dir_all(&path).expect("dir as config");
    fs::write(path.join("marker.txt"), b"keep me").expect("marker");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.max_concurrent_downloads, 3);
    assert!(loaded.load_blocked, "unreadable config must block saves");
    assert!(
        loaded.save_to(&path).is_err(),
        "save over the unread original must be refused"
    );
    assert_eq!(
        fs::read(path.join("marker.txt")).expect("marker kept"),
        b"keep me",
        "the unreadable original must be preserved in place, not overwritten or moved"
    );
    assert!(
        !dir.join("config.toml.corrupt").exists(),
        "a directory is never exiled as a corrupt backup"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn read_error_classification_retries_only_transient_errors() {
    use std::io::{Error, ErrorKind};
    assert!(is_retryable_read_error(&Error::from(
        ErrorKind::PermissionDenied
    )));
    assert!(is_retryable_read_error(&Error::from_raw_os_error(32)));
    assert!(is_retryable_read_error(&Error::from_raw_os_error(33)));
    assert!(!is_retryable_read_error(&Error::from(ErrorKind::NotFound)));
    assert!(!is_retryable_read_error(&Error::from(
        ErrorKind::InvalidData
    )));
}

// P3-9: a locked config must not stall startup for five seconds before the UI exists.
#[test]
fn startup_read_retry_budget_stays_under_one_second() {
    assert_eq!(READ_ATTEMPTS, 2);
    assert!(
        READ_RETRY_DELAY * (READ_ATTEMPTS - 1) <= std::time::Duration::from_secs(1),
        "the startup read retry must stay short"
    );
}

#[test]
fn missing_config_is_not_backed_up() {
    let dir = fresh_dir("cfg_missing");
    let path = dir.join("config.toml");
    let loaded = Config::load_from(&path);
    assert_eq!(loaded.max_concurrent_downloads, 3);
    assert_eq!(count_backups(&dir, "config.toml"), 0);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn repeated_corruption_keeps_every_backup() {
    let dir = fresh_dir("cfg_repeat");
    let path = dir.join("config.toml");
    fs::write(&path, "first = [bad").expect("write 1");
    let _ = Config::load_from(&path);
    fs::write(&path, "second = [bad").expect("write 2");
    let _ = Config::load_from(&path);

    assert_eq!(count_backups(&dir, "config.toml.corrupt"), 2);
    let contents: Vec<String> = fs::read_dir(&dir)
        .expect("read_dir")
        .filter_map(Result::ok)
        .map(|e| fs::read_to_string(e.path()).expect("read backup"))
        .collect();
    assert!(contents.iter().any(|c| c == "first = [bad"));
    assert!(contents.iter().any(|c| c == "second = [bad"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_load_returns_backup_notice_and_clean_load_returns_none() {
    // LG-R13-010: the corruption backup path is threaded out of the load
    // (loudly logged inside the load, returned for main to surface).
    let dir = fresh_dir("cfg_notice");
    let path = dir.join("config.toml");
    fs::write(&path, "not = [valid toml").expect("write corrupt");
    let (loaded, notice) = Config::load_from_with_notice(&path);
    assert_eq!(loaded.max_concurrent_downloads, 3, "defaults on corruption");
    assert_eq!(
        notice,
        Some(dir.join("config.toml.corrupt")),
        "notice must name the backup path"
    );

    // Clean load: no notice.
    loaded.save_to(&path).expect("save defaults");
    let (_clean, notice) = Config::load_from_with_notice(&path);
    assert_eq!(notice, None);

    // Missing file (first run): no notice, no backup.
    let missing = dir.join("absent.toml");
    let (_fresh, notice) = Config::load_from_with_notice(&missing);
    assert_eq!(notice, None);
    assert!(!dir.join("absent.toml.corrupt").exists());

    // State follows the same threading.
    let spath = dir.join("state.toml");
    fs::write(&spath, [0xffu8, 0xfe, 0x00]).expect("write corrupt state");
    let (state, notice) = PersistedState::load_from_with_notice(&spath);
    assert!(state.items.is_empty());
    assert_eq!(notice, Some(dir.join("state.toml.corrupt")));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn dismissed_corrupt_backups_roundtrip_and_dedup() {
    // LG-R15-008: dismissal persists per backup path and survives a
    // save/load roundtrip; re-dismissing the same path is a no-op and a
    // legacy config without the field loads with an empty list.
    let dir = fresh_dir("cfg_dismissed");
    let path = dir.join("config.toml");
    let backup = dir.join("config.toml.corrupt");

    let mut cfg = Config::default();
    assert!(!cfg.corrupt_backup_dismissed(&backup));
    cfg.dismiss_corrupt_backup(&backup);
    cfg.dismiss_corrupt_backup(&backup);
    assert!(cfg.corrupt_backup_dismissed(&backup));
    assert_eq!(cfg.dismissed_corrupt_backups.len(), 1, "duplicate-safe");
    cfg.queue_corrupt_notice("config", &backup);
    cfg.queue_corrupt_notice("config", &backup);
    assert_eq!(cfg.pending_corrupt_notices.len(), 1, "duplicate-safe");
    cfg.save_to(&path).expect("save");

    let loaded = Config::load_from(&path);
    assert!(
        loaded.corrupt_backup_dismissed(&backup),
        "roundtrip keeps dismissal"
    );
    assert_eq!(
        loaded.pending_corrupt_notices.len(),
        1,
        "roundtrip keeps pending"
    );
    let mut loaded = loaded;
    let drained = loaded.take_pending_corrupt_notices();
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].kind, "config");
    assert_eq!(drained[0].backup_path, backup.display().to_string());
    assert!(
        loaded.take_pending_corrupt_notices().is_empty(),
        "drain empties"
    );

    // Legacy config predating the fields: both default to empty.
    let legacy = dir.join("legacy.toml");
    fs::write(&legacy, "max_concurrent_downloads = 2\n").expect("write legacy");
    let loaded = Config::load_from(&legacy);
    assert!(loaded.dismissed_corrupt_backups.is_empty());
    assert!(loaded.pending_corrupt_notices.is_empty());
    assert_eq!(loaded.max_concurrent_downloads, 2);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_state_is_backed_up_too() {
    let dir = fresh_dir("state_nonutf8");
    let path = dir.join("state.toml");
    fs::write(&path, [0xffu8, 0xfe, 0x00]).expect("write non-utf8");
    let state = PersistedState::load_from(&path);
    assert!(state.items.is_empty());
    assert!(dir.join("state.toml.corrupt").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corruption_backup_message_redacts_token_and_userinfo() {
    // LG-R15-002: a reason quoting file content (parse errors can embed a signed URL or a
    // proxy URL) must reach neither the stderr nor the diag copy of the notice.
    let msg = corruption_backup_message(
        Path::new("config.toml"),
        Path::new("config.toml.corrupt"),
        "parse failed at https://user:pass@example.com/dl?token=SECRET and http://user:pass@host",
    );
    assert!(!msg.contains("SECRET"), "token survived redaction: {msg}");
    assert!(!msg.contains("pass"), "userinfo survived redaction: {msg}");
    assert!(
        msg.contains("config.toml.corrupt"),
        "backup path missing from notice: {msg}"
    );
}

#[test]
fn corrupt_config_recovers_with_backup() {
    let dir = std::env::temp_dir().join(format!("leanget_corrupt_cfg_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("config.toml");
    fs::write(&path, "not = [valid toml").expect("write corrupt");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.max_concurrent_downloads, 3);
    assert!(dir.join("config.toml.corrupt").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn credentialed_proxy_seal_failure_aborts_the_save() {
    // AR-009: a seal failure must abort the save, never store plaintext.
    let err = seal_proxy_for_save(
        "http://user:secret@proxy.example:8080",
        Path::new("config.toml"),
        |_| Err("boom".to_string()),
    )
    .expect_err("seal failure must abort");
    assert!(matches!(err, ConfigError::Fs(_)), "{err:?}");
    let sealed = seal_proxy_for_save(
        "http://user:secret@proxy.example:8080",
        Path::new("config.toml"),
        |plain| Ok(format!("sealed:{plain}")),
    )
    .expect("seal ok");
    assert_eq!(sealed, "sealed:http://user:secret@proxy.example:8080");
}

#[test]
fn referrer_seal_failure_drops_the_referrer() {
    // AR-009: a seal failure drops the referrer (and the row URL, sealed
    // the same way) for this save; the row survives, and no plaintext
    // token is persisted.
    let mut items = vec![DownloadItem {
        id: DownloadId(1),
        url: "https://example.com/file.zip".into(),
        filename: "file.zip".into(),
        target_path: PathBuf::from("file.zip"),
        part_path: PathBuf::from("file.zip.leanget.part"),
        meta_path: PathBuf::from("file.zip.leanget.meta"),
        status: DownloadStatus::Paused,
        total_bytes: None,
        downloaded_bytes: 0,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges: false,
        etag: None,
        last_modified: None,
        referrer: Some("https://example.com/page?token=SECRET".into()),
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
    }];
    seal_referrers_with(&mut items, |_| Err("boom".to_string()));
    assert_eq!(items[0].referrer, None);
    // Row URLs are sealed at rest like referrers (CHANGELOG Unreleased),
    // so a seal failure drops the URL too instead of persisting a
    // possibly token-bearing URL in plaintext.
    assert_eq!(items[0].url, "");
}

#[test]
fn state_load_normalizes_in_flight_to_paused() {
    let dir = std::env::temp_dir().join(format!("leanget_state_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("state.toml");

    let state = PersistedState {
        items: vec![DownloadItem {
            id: DownloadId(1),
            url: "https://example.com/file.zip".into(),
            filename: "file.zip".into(),
            target_path: dir.join("file.zip"),
            part_path: dir.join("file.zip.leanget.part"),
            meta_path: dir.join("file.zip.leanget.meta"),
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
        stats: PersistedStats::default(),
        ..Default::default()
    };
    state.save_to(&path).expect("save state");

    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.items[0].status, DownloadStatus::Paused);
    assert_eq!(loaded.items[0].speed_bps, 0);
    assert_eq!(loaded.items[0].eta_secs, None);

    // A quit or crash during post-processing: the file is already in place, so the row must
    // come back as finished instead of being downloaded again. On disk it reads as
    // `Completed`, which older builds understand, plus the pending entry.
    let mut finalizing = state.clone();
    finalizing.items[0].status = DownloadStatus::Finalizing;
    finalizing.post_processing = vec![PendingPostProcessing {
        id: DownloadId(1),
        resumes: 1,
        target_path: finalizing.items[0].target_path.clone(),
    }];
    finalizing.save_to(&path).expect("save finalizing state");
    let saved = fs::read_to_string(&path).expect("saved text");
    assert!(!saved.contains("Finalizing"), "{saved}");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.items[0].status, DownloadStatus::Completed);
    assert_eq!(loaded.items[0].speed_bps, 0);
    assert_eq!(loaded.post_processing, finalizing.post_processing);

    // A file that carries the variant name itself is normalized the same way.
    fs::write(&path, saved.replace("\"Completed\"", "\"Finalizing\"")).expect("rewrite");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].status, DownloadStatus::Completed);
    assert_eq!(loaded.items[0].speed_bps, 0);
    assert_eq!(loaded.items[0].eta_secs, Some(0));
    assert_eq!(loaded.post_processing.len(), 1);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn state_load_drops_planted_credentials_and_keeps_had_markers() {
    // Credentials are memory-only: a legacy/hand-planted `cookies` or
    // `url_auth_header` key in state.toml must load as `None`, never to be
    // sent on resume. Only the `had_*` markers survive (upgraded when a
    // legacy file carried the credential without the marker).
    let dir = std::env::temp_dir().join(format!("leanget_state_cred_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("state.toml");

    let mut state = PersistedState::default();
    state.items.push(DownloadItem {
        id: DownloadId(1),
        url: "https://example.com/file.zip".into(),
        filename: "file.zip".into(),
        target_path: dir.join("file.zip"),
        part_path: dir.join("file.zip.leanget.part"),
        meta_path: dir.join("file.zip.leanget.meta"),
        status: DownloadStatus::Paused,
        total_bytes: Some(1000),
        downloaded_bytes: 500,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges: true,
        etag: None,
        last_modified: None,
        referrer: None,
        user_agent: None,
        cookies: Some("sid=in-memory-only".into()),
        had_cookies: true,
        url_auth_header: Some("Basic in-memory-only".into()),
        had_url_auth: true,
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
    });
    state.save_to(&path).expect("save state");
    let saved = fs::read_to_string(&path).expect("saved text");
    assert!(!saved.contains("in-memory-only"), "{saved}");

    // Plant both credentials into the item table, as a legacy build or a
    // hand edit would leave them.
    let planted = saved.replacen(
        "[[items]]\n",
        "[[items]]\ncookies = \"sid=planted\"\nurl_auth_header = \"Basic planted\"\n",
        1,
    );
    assert_ne!(planted, saved);
    fs::write(&path, &planted).expect("plant credentials");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.items[0].cookies, None);
    assert_eq!(loaded.items[0].url_auth_header, None);
    assert!(loaded.items[0].had_cookies);
    assert!(loaded.items[0].had_url_auth);

    // Legacy file without the markers: presence of the credential upgrades
    // `had_*` so resume fails cleanly instead of probing unauthenticated.
    let legacy = planted
        .replace("had_cookies = true", "had_cookies = false")
        .replace("had_url_auth = true", "had_url_auth = false");
    fs::write(&path, &legacy).expect("legacy state");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].cookies, None);
    assert_eq!(loaded.items[0].url_auth_header, None);
    assert!(loaded.items[0].had_cookies);
    assert!(loaded.items[0].had_url_auth);

    // LG-R22: empty legacy credential values carry no credential, so
    // they must not upgrade the markers (resume would fail forever).
    let empty = planted
        .replace("cookies = \"sid=planted\"", "cookies = \"  \"")
        .replace(
            "url_auth_header = \"Basic planted\"",
            "url_auth_header = \"\"",
        )
        .replace("had_cookies = true", "had_cookies = false")
        .replace("had_url_auth = true", "had_url_auth = false");
    fs::write(&path, &empty).expect("empty legacy credentials");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].cookies, None);
    assert_eq!(loaded.items[0].url_auth_header, None);
    assert!(!loaded.items[0].had_cookies);
    assert!(!loaded.items[0].had_url_auth);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_state_resanitizes_traversal_and_reserved_targets_on_load() {
    // LG-010: stored filename/target are never trusted. Legitimate custom
    // folders load unchanged; traversal, device-name and ADS leaves are
    // rebuilt sanitized, and part/meta follow the sanitized target.
    let dir = std::env::temp_dir().join(format!("leanget_state_sanitize_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let row = |id: u64, filename: &str, target_path: PathBuf| DownloadItem {
        id: DownloadId(id),
        url: "https://example.com/file.zip".into(),
        filename: filename.into(),
        part_path: PathBuf::from("stored.part"),
        meta_path: PathBuf::from("stored.meta"),
        target_path,
        status: DownloadStatus::Paused,
        total_bytes: Some(1000),
        downloaded_bytes: 0,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges: false,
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
    };
    let state = PersistedState {
        items: vec![
            row(1, "file.zip", PathBuf::from(r"C:\Custom\Sub\file.zip")),
            row(2, r"..\evil.exe", PathBuf::from(r"C:\Dl\..\evil.exe")),
            row(3, "CON.txt", dir.join("CON.txt")),
            // String-built, like a tampered state.toml row: `dir.join` would
            // treat `a:` as a drive prefix and replace the whole path.
            row(
                4,
                "a:stream.exe",
                PathBuf::from(format!("{}\\a:stream.exe", dir.display())),
            ),
            row(5, "rel.zip", PathBuf::from(r"C:rel.zip")),
        ],
        post_processing: vec![
            PendingPostProcessing {
                id: DownloadId(2),
                resumes: 0,
                target_path: PathBuf::from(r"C:\Dl\..\evil.exe"),
            },
            PendingPostProcessing {
                id: DownloadId(3),
                resumes: 1,
                target_path: PathBuf::from(r"C:\wrong\CON.txt"),
            },
        ],
        ..Default::default()
    };
    state.save_to(&path).expect("save state");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 5);

    let legit = &loaded.items[0];
    assert_eq!(legit.filename, "file.zip");
    assert_eq!(legit.target_path, PathBuf::from(r"C:\Custom\Sub\file.zip"));
    assert_eq!(
        legit
            .part_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some("file.zip.leanget.part".to_string())
    );
    assert_eq!(
        legit
            .meta_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some("file.zip.leanget.meta".to_string())
    );

    let traversal = &loaded.items[1];
    assert_eq!(traversal.filename, "evil.exe");
    assert_eq!(
        traversal
            .target_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some("evil.exe".to_string())
    );
    assert_eq!(
        traversal.target_path.parent(),
        Some(default_download_dir().as_path())
    );
    assert!(
        !traversal
            .target_path
            .components()
            .any(|c| matches!(c, Component::ParentDir)),
        "no parent-dir component may survive load"
    );
    assert_eq!(
        traversal
            .part_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some("evil.exe.leanget.part".to_string())
    );

    let device = &loaded.items[2];
    assert_eq!(device.filename, "_CON.txt");
    assert_eq!(device.target_path, dir.join("_CON.txt"));
    assert_eq!(
        device
            .part_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some("_CON.txt.leanget.part".to_string())
    );

    let ads = &loaded.items[3];
    assert_eq!(ads.filename, "a_stream.exe");
    assert_eq!(ads.target_path, dir.join("a_stream.exe"));
    assert_eq!(
        ads.meta_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some("a_stream.exe.leanget.meta".to_string())
    );

    // Drive-relative targets have no absolute parent and reset to the
    // default download directory (review P3-2).
    let drive_relative = &loaded.items[4];
    assert_eq!(drive_relative.filename, "rel.zip");
    assert_eq!(
        drive_relative.target_path,
        default_download_dir().join("rel.zip")
    );

    // Pending entries: traversal target dropped, surviving entry synced
    // to its row's sanitized target.
    assert_eq!(
        loaded.post_processing.len(),
        1,
        "traversal pending entry must be dropped"
    );
    assert_eq!(loaded.post_processing[0].id, DownloadId(3));
    assert_eq!(loaded.post_processing[0].target_path, dir.join("_CON.txt"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_state_discards_unc_and_device_target_parents() {
    let dir = std::env::temp_dir().join(format!("leanget_state_unc_parent_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let row = |id: u64, filename: &str, target_path: PathBuf| DownloadItem {
        id: DownloadId(id),
        url: "https://example.com/file.zip".into(),
        filename: filename.into(),
        part_path: PathBuf::from("stored.part"),
        meta_path: PathBuf::from("stored.meta"),
        target_path,
        status: DownloadStatus::Paused,
        total_bytes: Some(1000),
        downloaded_bytes: 0,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges: false,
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
    };
    let state = PersistedState {
        items: vec![
            row(1, "unc.zip", PathBuf::from(r"\\server\share\unc.zip")),
            row(2, "device.zip", PathBuf::from(r"\\?\C:\Windows\device.zip")),
            row(3, "ok.zip", PathBuf::from(r"C:\Downloads\ok.zip")),
        ],
        ..Default::default()
    };
    state.save_to(&path).expect("save state");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 3);
    assert_eq!(
        loaded.items[0].target_path,
        default_download_dir().join("unc.zip")
    );
    assert_eq!(
        loaded.items[1].target_path,
        default_download_dir().join("device.zip")
    );
    assert_eq!(
        loaded.items[2].target_path,
        PathBuf::from(r"C:\Downloads\ok.zip")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn persisted_state_preserves_valid_custom_target_paths() {
    let dir = std::env::temp_dir().join(format!("leanget_state_preserve_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let target = PathBuf::from(r"C:\Downloads\Sub\archive (1).zip");
    let state = PersistedState {
        items: vec![DownloadItem {
            id: DownloadId(1),
            url: "https://example.com/archive (1).zip".into(),
            filename: "archive (1).zip".into(),
            target_path: target.clone(),
            part_path: PathBuf::from("stored.part"),
            meta_path: PathBuf::from("stored.meta"),
            status: DownloadStatus::Paused,
            total_bytes: Some(1000),
            downloaded_bytes: 0,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: false,
            etag: None,
            last_modified: None,
            referrer: None,
            user_agent: None,
            cookies: None,
            had_url_auth: false,
            had_cookies: false,
            url_auth_header: None,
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
    state.save_to(&path).expect("save state");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.items[0].filename, "archive (1).zip");
    assert_eq!(
        loaded.items[0].target_path, target,
        "valid custom path must load unchanged"
    );
    assert_eq!(
        loaded.items[0]
            .part_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned()),
        Some("archive (1).zip.leanget.part".to_string())
    );
    let _ = fs::remove_dir_all(&dir);
}

fn state_with_referrer(dir: &Path, referrer: Option<&str>) -> PersistedState {
    PersistedState {
        items: vec![DownloadItem {
            id: DownloadId(1),
            url: "https://example.com/file.zip".into(),
            filename: "file.zip".into(),
            target_path: dir.join("file.zip"),
            part_path: dir.join("file.zip.leanget.part"),
            meta_path: dir.join("file.zip.leanget.meta"),
            status: DownloadStatus::Paused,
            total_bytes: Some(1000),
            downloaded_bytes: 500,
            speed_bps: 0,
            eta_secs: None,
            supports_ranges: true,
            etag: None,
            last_modified: None,
            referrer: referrer.map(str::to_string),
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
        stats: PersistedStats::default(),
        ..Default::default()
    }
}

#[test]
fn referrer_is_dpapi_sealed_on_disk_and_roundtrips() {
    let dir = std::env::temp_dir().join(format!("leanget_dpapi_test_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("state.toml");
    let referrer = "https://example.com/page?token=SECRET123";
    let state = state_with_referrer(&dir, Some(referrer));

    state.save_to(&path).expect("save state");
    let saved = fs::read_to_string(&path).expect("saved text");
    assert!(
        saved.contains("dpapi1:"),
        "referrer must be DPAPI-sealed: {saved}"
    );
    assert!(
        !saved.contains("SECRET123"),
        "plaintext token leaked to disk: {saved}"
    );

    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].referrer.as_deref(), Some(referrer));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn download_url_is_sealed_on_disk_and_plaintext_migrates() {
    let dir = std::env::temp_dir().join(format!("leanget_url_seal_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let url = "https://example.com/file.zip?token=SECRET123";
    let mut state = state_with_referrer(&dir, None);
    state.items[0].url = url.to_string();

    // Legacy plaintext (no sealed_url_v1 marker) loads as-is...
    fs::write(&path, toml::to_string_pretty(&state).expect("serialize")).expect("write legacy");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].url, url);
    assert!(!loaded.sealed_url_v1);

    // ...and the next save seals it and stamps the marker.
    loaded.save_to(&path).expect("save state");
    let saved = fs::read_to_string(&path).expect("saved text");
    assert!(saved.contains("sealed_url_v1 = true"), "{saved}");
    assert!(!saved.contains("SECRET123"), "url token leaked: {saved}");
    let reloaded = PersistedState::load_from(&path);
    assert_eq!(reloaded.items[0].url, url);
    assert!(reloaded.sealed_url_v1);

    // Post-marker plaintext is a downgrade: dropped, not trusted.
    let mut downgraded = state_with_referrer(&dir, None);
    downgraded.items[0].url = url.to_string();
    downgraded.sealed_url_v1 = true;
    fs::write(
        &path,
        toml::to_string_pretty(&downgraded).expect("serialize"),
    )
    .expect("write downgraded");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].url, "");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn plaintext_referrer_from_old_state_loads_and_resaves_sealed() {
    let dir = std::env::temp_dir().join(format!("leanget_dpapi_migrate_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let referrer = "https://example.com/page?token=SECRET123";
    // Pre-sealing format: write the TOML directly, bypassing save_to's sealing.
    let legacy = toml::to_string_pretty(&state_with_referrer(&dir, Some(referrer)))
        .expect("serialize legacy");
    fs::write(&path, legacy).expect("write legacy");

    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].referrer.as_deref(), Some(referrer));

    loaded.save_to(&path).expect("save migrated");
    let saved = fs::read_to_string(&path).expect("saved text");
    assert!(
        saved.contains("sealed_v1 = true"),
        "migrated state must stamp the LG-R17-004 marker: {saved}"
    );
    assert!(
        saved.contains("dpapi1:"),
        "migrated state must be sealed: {saved}"
    );
    let reloaded = PersistedState::load_from(&path);
    assert!(reloaded.sealed_v1, "marker must round-trip");
    assert_eq!(reloaded.items[0].referrer.as_deref(), Some(referrer));
    assert!(
        !saved.contains("SECRET123"),
        "plaintext token leaked after migration: {saved}"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn post_marker_plaintext_referrer_is_dropped_without_unsealing() {
    // LG-R17-004: with `sealed_v1` set, a plaintext referrer can only be a
    // hand-downgrade of a sealed file — drop it (row survives) and never
    // hand it to the unsealer as trusted plaintext.
    let dir = fresh_dir("r17_marker_state_drop");
    let path = dir.join("state.toml");
    let mut state = state_with_referrer(&dir, Some("https://example.com/page?token=SECRET123"));
    state.sealed_v1 = true;
    // Serialize directly, bypassing save_to's sealing (the downgrade shape).
    fs::write(&path, toml::to_string_pretty(&state).expect("serialize")).expect("write");

    let calls = std::cell::Cell::new(0usize);
    let (loaded, _notice, seed) = PersistedState::load_from_with_unsealer(&path, |blob| {
        calls.set(calls.get() + 1);
        Ok(Some(blob.to_string()))
    });
    assert_eq!(loaded.items.len(), 1, "row survives");
    assert_eq!(loaded.items[0].referrer, None, "plaintext referrer dropped");
    assert_eq!(
        calls.get(),
        0,
        "post-marker plaintext never reaches the unsealer"
    );
    assert!(loaded.sealed_v1);
    assert!(seed.is_empty(), "nothing sealed to seed");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_plaintext_referrer_save_stamps_marker_via_fake_sealer() {
    // LG-R17-004 save rule on the injectable-sealer seam (no DPAPI):
    // pre-marker in-memory state saves sealed + marker stamped on disk.
    let dir = fresh_dir("r17_marker_state_save");
    let path = dir.join("state.toml");
    let state = state_with_referrer(&dir, Some("https://example.com/page?token=SECRET123"));
    assert!(!state.sealed_v1, "legacy state starts unmarked");

    let mut cache = HashMap::new();
    state
        .save_to_with_sealer(&path, &mut cache, |plain| {
            Ok(format!("dpapi1:sealed({plain})"))
        })
        .expect("save");
    let saved = fs::read_to_string(&path).expect("saved text");
    assert!(saved.contains("sealed_v1 = true"), "{saved}");
    assert!(saved.contains("dpapi1:sealed("), "{saved}");
    assert!(!state.sealed_v1, "save stamps only the stored clone");

    let loaded =
        PersistedState::load_from_with_unsealer(&path, |blob| Ok(Some(blob.to_string()))).0;
    assert!(loaded.sealed_v1, "marker must round-trip");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn load_unseals_identical_referrer_blobs_once() {
    let dir = std::env::temp_dir().join(format!("leanget_dpapi_dedup_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let base = state_with_referrer(&dir, Some("dpapi1:same-blob"));
    let mut state = base.clone();
    let mut row2 = state.items[0].clone();
    row2.id = DownloadId(2);
    row2.filename = "file2.zip".to_string();
    row2.target_path = dir.join("file2.zip");
    row2.part_path = dir.join("file2.zip.leanget.part");
    row2.meta_path = dir.join("file2.zip.leanget.meta");
    let mut row3 = row2.clone();
    row3.id = DownloadId(3);
    row3.filename = "file3.zip".to_string();
    row3.target_path = dir.join("file3.zip");
    row3.part_path = dir.join("file3.zip.leanget.part");
    row3.meta_path = dir.join("file3.zip.leanget.meta");
    row2.referrer = Some("dpapi1:same-blob".to_string());
    row3.referrer = Some("dpapi1:other-blob".to_string());
    state.items.push(row2);
    state.items.push(row3);
    fs::write(&path, toml::to_string_pretty(&state).expect("serialize")).expect("write");

    let calls = std::cell::Cell::new(0usize);
    let loaded = PersistedState::load_from_with_unsealer(&path, |blob| {
        calls.set(calls.get() + 1);
        Ok(Some(format!("plain:{blob}")))
    })
    .0;
    assert_eq!(calls.get(), 2, "one unseal per distinct sealed blob");
    assert_eq!(loaded.items.len(), 3);
    assert!(loaded.items.iter().all(|item| {
        item.referrer
            .as_deref()
            .is_some_and(|r| r.starts_with("plain:"))
    }));
    assert_eq!(
        loaded.items[0].referrer.as_deref(),
        Some("plain:dpapi1:same-blob")
    );
    assert_eq!(
        loaded.items[1].referrer.as_deref(),
        Some("plain:dpapi1:same-blob")
    );
    assert_eq!(
        loaded.items[2].referrer.as_deref(),
        Some("plain:dpapi1:other-blob")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn load_returns_seal_seed_for_sealed_referrers_only() {
    // LG-R15-003b: the load unseal cache inverts into a plaintext -> blob seal seed
    // for genuinely sealed (`dpapi1:`) referrers only. A legacy plaintext referrer
    // must never be seeded (its "blob" is itself; the seal cache would persist it
    // verbatim instead of sealing it on the next save).
    let dir = std::env::temp_dir().join(format!("leanget_seal_seed_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let mut state = state_with_referrer(&dir, Some("dpapi1:same-blob"));
    let mut row2 = state.items[0].clone();
    row2.id = DownloadId(2);
    row2.filename = "file2.zip".to_string();
    row2.target_path = dir.join("file2.zip");
    row2.part_path = dir.join("file2.zip.leanget.part");
    row2.meta_path = dir.join("file2.zip.leanget.meta");
    row2.referrer = Some("dpapi1:same-blob".to_string());
    let mut row3 = row2.clone();
    row3.id = DownloadId(3);
    row3.filename = "file3.zip".to_string();
    row3.target_path = dir.join("file3.zip");
    row3.part_path = dir.join("file3.zip.leanget.part");
    row3.meta_path = dir.join("file3.zip.leanget.meta");
    row3.referrer = Some("https://example.com/page?token=LEGACY".to_string());
    state.items.push(row2);
    state.items.push(row3);
    fs::write(&path, toml::to_string_pretty(&state).expect("serialize")).expect("write");

    let (_loaded, _notice, seed) = PersistedState::load_from_with_unsealer(&path, |blob| {
        if let Some(rest) = blob.strip_prefix("dpapi1:") {
            Ok(Some(format!("plain:dpapi1:{rest}")))
        } else {
            Ok(Some(blob.to_string()))
        }
    });
    assert_eq!(
        seed,
        HashMap::from([(
            "plain:dpapi1:same-blob".to_string(),
            "dpapi1:same-blob".to_string()
        )]),
        "only the sealed blob seeds the persister (once, despite two rows); plaintext never seeds"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn seal_cache_reuses_ciphertext_and_refreshes_changed_referrers() {
    let dir = std::env::temp_dir().join(format!("leanget_seal_cache_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    let path = dir.join("state.toml");
    let base = state_with_referrer(&dir, Some("https://example.com/page?token=A"));
    let mut row2 = base.items[0].clone();
    row2.id = DownloadId(2);
    row2.filename = "file2.zip".to_string();
    row2.target_path = dir.join("file2.zip");
    row2.part_path = dir.join("file2.zip.leanget.part");
    row2.meta_path = dir.join("file2.zip.leanget.meta");
    row2.referrer = Some("https://example.com/page?token=B".to_string());
    let state = PersistedState {
        items: vec![base.items[0].clone(), row2],
        stats: PersistedStats::default(),
        ..Default::default()
    };

    let calls = std::cell::Cell::new(0usize);
    let mut cache = HashMap::new();
    let seal = |plain: &str| -> Result<String, String> {
        calls.set(calls.get() + 1);
        Ok(format!("dpapi1:sealed({plain})"))
    };
    state
        .save_to_with_sealer(&path, &mut cache, seal)
        .expect("save 1");
    // Row URLs are sealed through the same cache (CHANGELOG Unreleased):
    // two distinct referrers plus the one URL both rows share.
    assert_eq!(
        calls.get(),
        3,
        "first save seals each distinct referrer and the shared row URL once"
    );
    assert_eq!(cache.len(), 3);
    let first = fs::read_to_string(&path).expect("read 1");

    state
        .save_to_with_sealer(&path, &mut cache, seal)
        .expect("save 2");
    assert_eq!(calls.get(), 3, "second save reuses cached ciphertexts");
    assert_eq!(fs::read_to_string(&path).expect("read 2"), first);

    // A changed referrer is sealed once; entries for removed referrers are pruned.
    let mut changed = state.clone();
    changed.items[0].referrer = Some("https://example.com/page?token=C".to_string());
    changed.items[1].referrer = None;
    changed
        .save_to_with_sealer(&path, &mut cache, seal)
        .expect("save 3");
    assert_eq!(calls.get(), 4, "only the newly added referrer is sealed");
    // The live entries are the new referrer and the (unchanged) row URL;
    // both removed referrers are pruned.
    assert_eq!(cache.len(), 2);
    assert!(cache.contains_key("https://example.com/file.zip"));
    assert!(cache.contains_key("https://example.com/page?token=C"));
    let saved = fs::read_to_string(&path).expect("read 3");
    assert!(saved.contains("dpapi1:sealed(https://example.com/page?token=C)"));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn corrupt_sealed_referrer_loads_as_none_without_losing_the_row() {
    let dir = std::env::temp_dir().join(format!("leanget_dpapi_corrupt_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let corrupt = toml::to_string_pretty(&state_with_referrer(
        &dir,
        Some("dpapi1:!!!not-valid-base64!!!"),
    ))
    .expect("serialize corrupt");
    fs::write(&path, corrupt).expect("write corrupt");

    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.items[0].referrer, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn row_url_is_sealed_and_roundtrips_unchanged() {
    // Supersedes the LG-SEC-01b plaintext pin (RUNBOOK section 69.0b):
    // row URLs are now DPAPI-sealed at rest like referrers (CHANGELOG
    // Unreleased, `sealed_url_v1` marker). Even a URL without a token is
    // sealed: a legacy plaintext state loads, re-saves sealed (never the
    // plaintext URL), and loads again with the identical URL.
    let dir = std::env::temp_dir().join(format!("leanget_row_url_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");
    let path = dir.join("state.toml");
    let legacy =
        toml::to_string_pretty(&state_with_referrer(&dir, None)).expect("serialize legacy");
    fs::write(&path, legacy).expect("write legacy");

    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items[0].url, "https://example.com/file.zip");

    loaded.save_to(&path).expect("save state");
    let saved = fs::read_to_string(&path).expect("saved text");
    assert!(
        !saved.contains("https://example.com/file.zip"),
        "row URL must not stay plaintext: {saved}"
    );
    assert!(saved.contains("dpapi1:"), "row URL must be sealed: {saved}");

    let reloaded = PersistedState::load_from(&path);
    assert_eq!(reloaded.items[0].url, "https://example.com/file.zip");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn window_style_fields_round_trip_and_default_when_missing() {
    let dir = fresh_dir("cfg_window_style_rt");
    let path = dir.join("config.toml");
    let cfg = Config {
        download_dir: dir.clone(),
        theme: ThemeMode::Dark,
        main_backdrop: MiniBackdrop::Mica,
        use_windows_accent: true,
        density: Density::Compact,
        ..Config::default()
    };
    cfg.save_to(&path).expect("save config");
    let text = fs::read_to_string(&path).expect("read config");
    assert!(text.contains("theme = \"dark\""), "{text}");
    assert!(text.contains("density = \"compact\""), "{text}");
    let loaded = Config::load_from(&path);
    assert_eq!(loaded.theme, ThemeMode::Dark);
    assert_eq!(loaded.main_backdrop, MiniBackdrop::Mica);
    assert!(loaded.use_windows_accent);
    assert_eq!(loaded.density, Density::Compact);

    // Configs written before these fields existed load with the defaults.
    fs::write(&path, "theme = \"oled_dark\"\n").expect("write legacy config");
    let legacy = Config::load_from(&path);
    assert_eq!(legacy.theme, ThemeMode::OledDark);
    assert_eq!(legacy.main_backdrop, MiniBackdrop::Mica);
    assert!(!legacy.use_windows_accent);
    assert_eq!(legacy.density, Density::Comfortable);
}

#[test]
fn appearance_and_focus_fields_round_trip() {
    let dir = fresh_dir("cfg_appearance_rt");
    let path = dir.join("config.toml");

    let cfg = Config {
        download_dir: dir.clone(),
        accent: AccentColor::Violet,
        contrast: ContrastMode::Strong,
        show_segment_progress: false,
        pre_focus_limit_bps: Some(1_500_000),
        focus_active: Some(true),
        ..Config::default()
    };
    cfg.save_to(&path).expect("save config");

    let text = fs::read_to_string(&path).expect("read config");
    assert!(
        text.contains("focus_active = true"),
        "explicit focus flag persisted: {text}"
    );
    assert!(
        text.contains("accent = \"violet\""),
        "snake_case accent: {text}"
    );
    assert!(
        text.contains("contrast = \"strong\""),
        "snake_case contrast: {text}"
    );

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.accent, AccentColor::Violet);
    assert_eq!(loaded.contrast, ContrastMode::Strong);
    assert!(!loaded.show_segment_progress);
    assert_eq!(loaded.pre_focus_limit_bps, Some(1_500_000));
    assert_eq!(loaded.focus_active, Some(true));

    // An explicit Some(false) round-trips too (manual 2 MB/s state after Focus was left).
    let off_cfg = Config {
        download_dir: dir.clone(),
        global_speed_limit_bps: 2 * 1024 * 1024,
        focus_active: Some(false),
        ..Config::default()
    };
    off_cfg.save_to(&path).expect("save config");
    assert_eq!(Config::load_from(&path).focus_active, Some(false));

    let none_cfg = Config {
        download_dir: dir.clone(),
        ..Config::default()
    };
    none_cfg.save_to(&path).expect("save config");
    assert_eq!(Config::load_from(&path).pre_focus_limit_bps, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn old_config_without_new_fields_loads_defaults() {
    let dir = fresh_dir("cfg_old_toml");
    let path = dir.join("config.toml");
    fs::write(
        &path,
        "global_speed_limit_bps = 2000000\ntheme = \"light\"\nsegments_per_download = 5\n",
    )
    .expect("write old config");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.global_speed_limit_bps, 2_000_000);
    assert_eq!(loaded.theme, ThemeMode::Light);
    // Legacy configs predate close_behavior and always minimized to the tray;
    // a missing field must keep that, not the fresh-config Quit default.
    assert_eq!(loaded.close_behavior, CloseBehavior::MinimizeToTray);
    assert_eq!(loaded.accent, AccentColor::Sky);
    assert_eq!(loaded.contrast, ContrastMode::Default);
    assert!(loaded.show_segment_progress);
    assert_eq!(loaded.pre_focus_limit_bps, None);
    assert!(loaded.write_zone_identifier);
    assert_eq!(loaded.mini_backdrop, MiniBackdrop::Mica);
    assert_eq!(count_backups(&dir, "config.toml.corrupt"), 0);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_focus_config_without_flag_derives_focus_on() {
    use crate::ui::effective_focus_active;

    let dir = fresh_dir("cfg_legacy_focus");
    let path = dir.join("config.toml");
    // Shape a genuine pre-flag Focus session persisted: toggle-enter stored the old limit.
    fs::write(
        &path,
        "global_speed_limit_bps = 2097152\npre_focus_limit_bps = 5242880\n",
    )
    .expect("write legacy focus config");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.focus_active, None, "legacy file predates the flag");
    assert!(
        effective_focus_active(&loaded),
        "2 MiB limit with a usable stored pre-Focus limit derives Focus on"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_manual_two_mb_config_without_flag_derives_focus_off() {
    use crate::ui::effective_focus_active;

    let dir = fresh_dir("cfg_legacy_manual2mb");
    let path = dir.join("config.toml");
    // Ambiguous legacy case: a hand-picked 2 MB/s preset persisted exactly this shape (the
    // manual path never stored a pre-Focus limit), indistinguishable from a Focus session
    // whose stored value was lost. Migration derives OFF here (see `effective_focus_active`):
    // toggling Focus then enters Focus instead of silently dropping the picked limit to
    // unlimited, and no stale pre-Focus limit is restored across restarts.
    fs::write(&path, "global_speed_limit_bps = 2097152\n").expect("write legacy manual config");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.global_speed_limit_bps, 2_097_152);
    assert_eq!(loaded.focus_active, None);
    assert_eq!(loaded.pre_focus_limit_bps, None);
    assert!(
        !effective_focus_active(&loaded),
        "manual 2 MiB/s is not Focus mode"
    );

    // An explicit flag beats even a stale stored pre-Focus limit left in the file.
    fs::write(
        &path,
        "global_speed_limit_bps = 2097152\npre_focus_limit_bps = 5242880\nfocus_active = false\n",
    )
    .expect("write explicit-off config");
    let loaded = Config::load_from(&path);
    assert_eq!(loaded.focus_active, Some(false));
    assert!(
        !effective_focus_active(&loaded),
        "explicit Some(false) wins over the stale stored limit"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn factory_defaults_match_the_intended_first_run_setup() {
    let d = Config::default();
    assert_eq!(d.global_speed_limit_bps, 0, "unlimited speed by default");
    assert_eq!(d.theme, ThemeMode::Dark, "Graphite is the first-run look");
    assert_eq!(d.accent, AccentColor::Sky);
    assert_eq!(d.contrast, ContrastMode::Default);
    assert!(!d.use_windows_accent);
    assert_eq!(
        d.focus_active, None,
        "legacy Focus derivation until first toggle"
    );
    assert_eq!(
        d.max_connection_secs, None,
        "per-connection slow-drip budget disabled by default"
    );
    assert_eq!(d.main_backdrop, MiniBackdrop::Mica);
    assert_eq!(d.density, Density::Comfortable);
    assert_eq!(d.mini_backdrop, MiniBackdrop::Mica);
    assert!(d.mini_auto_collapse);
    assert_eq!(
        d.close_behavior,
        CloseBehavior::Quit,
        "first close quits; tray residency is opt-in via Settings"
    );
    assert!(!d.start_with_windows);
    assert!(!d.start_minimized_to_tray);
    assert_eq!(d.custom_accent_hex, None);
    assert_eq!(d.custom_bg_hex, None);
}

#[test]
fn portable_mode_prefers_exe_data_directory() {
    let exe_dir = fresh_dir("cfg_portable");
    let appdata = exe_dir.join("appdata");
    fs::create_dir_all(&appdata).expect("mkdir");

    let standard = resolve_app_data_dir(Some(&exe_dir), Some(appdata.as_os_str()), None);
    assert_eq!(standard, appdata.join("LeanGet"));

    fs::write(exe_dir.join("portable.flag"), b"").expect("flag");
    let portable = resolve_app_data_dir(Some(&exe_dir), Some(appdata.as_os_str()), None);
    assert_eq!(portable, exe_dir.join("data"));

    let _ = fs::remove_dir_all(&exe_dir);
}

#[test]
fn schedule_and_site_rules_normalize_and_match_hours() {
    let overnight = ScheduleConfig {
        enabled: true,
        start_hour: 23,
        end_hour: 7,
        queue_only_in_window: true,
    };
    assert!(overnight.is_active_at_hour(23));
    assert!(overnight.is_active_at_hour(3));
    assert!(!overnight.is_active_at_hour(7));
    assert!(!overnight.is_active_at_hour(15));

    let daytime = ScheduleConfig {
        enabled: true,
        start_hour: 9,
        end_hour: 17,
        queue_only_in_window: true,
    };
    assert!(daytime.is_active_at_hour(9));
    assert!(daytime.is_active_at_hour(16));
    assert!(!daytime.is_active_at_hour(17));
    assert!(!daytime.is_active_at_hour(2));

    let mut cfg = Config {
        site_rules: vec![
            SiteRule {
                domain: "  www.GitHub.COM ".into(),
                subfolder: Some(" Dev ".into()),
                max_connections: Some(12),
                show_mini: true,
            },
            SiteRule {
                domain: "github.com".into(),
                subfolder: Some("Dup".into()),
                max_connections: Some(2),
                show_mini: false,
            },
            SiteRule {
                domain: "   ".into(),
                subfolder: None,
                max_connections: None,
                show_mini: false,
            },
        ],
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.site_rules.len(), 1);
    assert_eq!(cfg.site_rules[0].domain, "github.com");
    assert_eq!(cfg.site_rules[0].subfolder.as_deref(), Some("Dev"));
    assert_eq!(cfg.site_rules[0].max_connections, Some(8));
}

#[test]
fn site_rule_domains_reject_scheme_port_path_and_empty_labels() {
    assert_eq!(
        normalize_site_domain("  www.Example.COM.  ").as_deref(),
        Ok("example.com")
    );
    assert_eq!(
        normalize_site_domain("  WWW.Example.COM.  ").as_deref(),
        Ok("example.com")
    );
    assert_eq!(
        normalize_site_domain("WWW.Sub.EXAMPLE.COM").as_deref(),
        Ok("sub.example.com")
    );
    for raw in [
        "https://example.com",
        "example.com:8080",
        "example.com/path",
        ".example.com",
        "example..com",
        "example com",
        "localhost",
        "   ",
    ] {
        assert!(
            normalize_site_domain(raw).is_err(),
            "{raw} must be rejected"
        );
    }
}

#[test]
fn schedule_hours_reject_out_of_range_instead_of_wrapping() {
    let mut sched = ScheduleConfig {
        enabled: true,
        start_hour: 9,
        end_hour: 17,
        queue_only_in_window: true,
    };
    // 25 must be rejected (not wrapped to 1), and the window left unchanged.
    assert!(sched.try_set_hours(25, 7).is_err());
    assert_eq!((sched.start_hour, sched.end_hour), (9, 17));
    assert!(sched.try_set_hours(9, 24).is_err());
    assert_eq!((sched.start_hour, sched.end_hour), (9, 17));
    assert!(sched.try_set_hours(23, 7).is_ok());
    assert_eq!((sched.start_hour, sched.end_hour), (23, 7));

    // Load path: normalize() must not wrap either; an out-of-range persisted
    // hour resets the pair to the default window (0..7), never 25 % 24 == 1.
    let mut persisted = ScheduleConfig {
        enabled: true,
        start_hour: 25,
        end_hour: 7,
        queue_only_in_window: true,
    };
    persisted.normalize();
    assert_eq!(
        (persisted.start_hour, persisted.end_hour),
        (0, 7),
        "out-of-range hours reset to the default window instead of wrapping"
    );
}

#[test]
fn schedule_equal_hours_are_never_active_when_enabled() {
    // UI copy: queued downloads "only start between these hours" — the window
    // [h, h) is empty, so equal hours mean never (not always).
    let equal = ScheduleConfig {
        enabled: true,
        start_hour: 5,
        end_hour: 5,
        queue_only_in_window: true,
    };
    for hour in [0u8, 4, 5, 6, 23] {
        assert!(
            !equal.is_active_at_hour(hour),
            "hour {hour} in empty window"
        );
    }
    // A disabled schedule bypasses the window entirely.
    let disabled = ScheduleConfig {
        enabled: false,
        ..equal
    };
    assert!(disabled.is_active_at_hour(5));
}

#[test]
fn site_rule_unicode_domain_normalizes_to_punycode_host() {
    // `Url::host_str()` returns the xn-- form for Unicode hosts; the stored
    // rule must use that same form or it can never match a real URL.
    let normalized = normalize_site_domain("www.München.DE").expect("unicode domain");
    assert_eq!(normalized, "xn--mnchen-3ya.de");
    let url_host = Url::parse("https://münchen.de/file.bin")
        .expect("url")
        .host_str()
        .expect("host")
        .to_string();
    assert_eq!(normalized, url_host);
}

#[test]
fn normalize_drops_invalid_and_duplicate_site_rules() {
    // Dropped-rule diagnostic path: `normalize` notes each drop via
    // `diag::note` (code inspection: the invalid/duplicate branches in
    // `Config::normalize`); there is no log-capture seam for `note()`, so
    // this pins the observable normalized output the notes describe.
    let mut cfg = Config {
        site_rules: vec![
            SiteRule {
                domain: "example.com".into(),
                subfolder: None,
                max_connections: None,
                show_mini: false,
            },
            SiteRule {
                domain: "not a domain".into(),
                subfolder: None,
                max_connections: None,
                show_mini: false,
            },
            SiteRule {
                domain: "WWW.EXAMPLE.COM".into(),
                subfolder: None,
                max_connections: None,
                show_mini: false,
            },
            SiteRule {
                domain: "münchen.de".into(),
                subfolder: None,
                max_connections: None,
                show_mini: false,
            },
        ],
        ..Config::default()
    };
    cfg.normalize();
    let domains: Vec<&str> = cfg.site_rules.iter().map(|r| r.domain.as_str()).collect();
    assert_eq!(domains, ["example.com", "xn--mnchen-3ya.de"]);
}

// LG-R16-009: the 256-rule cap truncates the input before normalization.
// Legitimate configs (valid, distinct) keep the first 256 rules exactly as
// the former post-loop cap did; entries past the cap are never normalized.
#[test]
fn site_rule_cap_truncates_input_before_normalization() {
    let rule = |domain: String| SiteRule {
        domain,
        subfolder: None,
        max_connections: None,
        show_mini: false,
    };
    let mut cfg = Config {
        site_rules: (0..300)
            .map(|i| rule(format!("host{i}.example.com")))
            .collect(),
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.site_rules.len(), MAX_SITE_RULES);
    assert_eq!(cfg.site_rules[0].domain, "host0.example.com");
    assert_eq!(
        cfg.site_rules[MAX_SITE_RULES - 1].domain,
        "host255.example.com"
    );

    // An invalid rule inside the capped window consumes its slot: the valid
    // rule past the cap is dropped unnormalized, not promoted into the gap.
    let mut rules = vec![rule("not a domain".into())];
    rules.extend((0..=255).map(|i| rule(format!("host{i}.example.com"))));
    let mut cfg = Config {
        site_rules: rules,
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.site_rules.len(), MAX_SITE_RULES - 1);
    assert_eq!(cfg.site_rules[0].domain, "host0.example.com");
    assert_eq!(
        cfg.site_rules[MAX_SITE_RULES - 2].domain,
        "host254.example.com"
    );
}

#[test]
fn normalize_tamper_fixture_clamps_fields_and_bounds_speed_limit() {
    // LG-R18-006/007: a hand-edited config with every clamped/dropped field
    // out of range. `diag::note` has no capture seam (it appends to the log
    // file), so — following the R13 dropped-rule pattern — this asserts the
    // normalized outputs; the one-note-per-changed-field trail is verified
    // by code inspection of `Config::normalize`.
    let rule = |domain: &str, max_connections: u8| SiteRule {
        domain: domain.to_string(),
        subfolder: None,
        max_connections: Some(max_connections),
        show_mini: false,
    };
    let mut cfg = Config {
        global_speed_limit_bps: 1,
        max_concurrent_downloads: 99,
        segments_per_download: 0,
        mini_opacity_pct: 200,
        main_window_size: Some(MainWindowSize {
            width: 10,
            height: 9_999,
        }),
        custom_accent_hex: Some("not-a-colour".to_string()),
        custom_bg_hex: Some("#12".to_string()),
        site_rules: vec![rule("example.com", 0), rule("second.example.com", 99)],
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.max_concurrent_downloads, 6);
    assert_eq!(cfg.segments_per_download, 1);
    assert_eq!(cfg.mini_opacity_pct, 100);
    assert_eq!(cfg.global_speed_limit_bps, MIN_GLOBAL_SPEED_LIMIT_BPS);
    assert_eq!(
        cfg.main_window_size,
        Some(MainWindowSize {
            width: MainWindowSize::MIN_WIDTH,
            height: MainWindowSize::MAX_HEIGHT,
        })
    );
    assert_eq!(cfg.custom_accent_hex, None);
    assert_eq!(cfg.custom_bg_hex, None);
    assert_eq!(cfg.site_rules.len(), 2);
    assert_eq!(cfg.site_rules[0].max_connections, Some(1));
    assert_eq!(cfg.site_rules[1].max_connections, Some(8));

    // Low-side bounds clamp the other way; a valid hex is only reformatted.
    let mut cfg = Config {
        max_concurrent_downloads: 0,
        segments_per_download: 99,
        mini_opacity_pct: 10,
        custom_accent_hex: Some("aabbcc".to_string()),
        main_window_size: Some(MainWindowSize {
            width: 99_999,
            height: 1,
        }),
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.max_concurrent_downloads, 1);
    assert_eq!(cfg.segments_per_download, 8);
    assert_eq!(cfg.mini_opacity_pct, 35);
    assert_eq!(cfg.custom_accent_hex.as_deref(), Some("#AABBCC"));
    assert_eq!(
        cfg.main_window_size,
        Some(MainWindowSize {
            width: MainWindowSize::MAX_WIDTH,
            height: MainWindowSize::MIN_HEIGHT,
        })
    );

    // LG-R18-007 speed bound: 0 (unlimited) and in-range values pass
    // through; below the floor rises, above the cap (1_000_000 MB/s in
    // bps, mirroring the UI) caps.
    for (input, expected) in [
        (0, 0),
        (1, MIN_GLOBAL_SPEED_LIMIT_BPS),
        (MIN_GLOBAL_SPEED_LIMIT_BPS - 1, MIN_GLOBAL_SPEED_LIMIT_BPS),
        (MIN_GLOBAL_SPEED_LIMIT_BPS, MIN_GLOBAL_SPEED_LIMIT_BPS),
        (5_000_000, 5_000_000),
        (MAX_GLOBAL_SPEED_LIMIT_BPS, MAX_GLOBAL_SPEED_LIMIT_BPS),
        (MAX_GLOBAL_SPEED_LIMIT_BPS + 1, MAX_GLOBAL_SPEED_LIMIT_BPS),
        (u64::MAX, MAX_GLOBAL_SPEED_LIMIT_BPS),
    ] {
        let mut cfg = Config {
            global_speed_limit_bps: input,
            ..Config::default()
        };
        cfg.normalize();
        assert_eq!(cfg.global_speed_limit_bps, expected, "input {input}");
    }
}

#[test]
fn proxy_url_is_normalized_on_load_and_invalid_values_are_kept() {
    assert_eq!(
        normalize_proxy_url(" 127.0.0.1:8080 ").expect("normalizable"),
        Some("http://127.0.0.1:8080/".to_string())
    );
    assert_eq!(
        normalize_proxy_url("https://proxy.example:443").expect("scheme kept"),
        // The parser drops the default HTTPS port; the canonical form is stored.
        Some("https://proxy.example/".to_string())
    );
    // LG-029: the parser strips tab/CR/LF, so the stored value must be the
    // parsed form, never the raw candidate carrying control characters.
    assert_eq!(
        normalize_proxy_url("http://127.0.0.1:8080\r\n").expect("crlf stripped by parser"),
        Some("http://127.0.0.1:8080/".to_string())
    );
    assert_eq!(
        normalize_proxy_url("http://127.0.0.1:8080").expect("plain"),
        Some("http://127.0.0.1:8080/".to_string())
    );
    assert_eq!(normalize_proxy_url("   ").expect("empty"), None);
    assert!(normalize_proxy_url("http://").is_err());
    assert!(normalize_proxy_url(":::").is_err());
    // The reqwest build has no `socks` feature, so a SOCKS URL must be rejected instead of
    // being accepted and then failing on every transfer.
    assert!(normalize_proxy_url("socks5://127.0.0.1:1080").is_err());
    assert!(normalize_proxy_url("socks5h://proxy.example:1080").is_err());

    let mut cfg = Config {
        proxy_url: Some(" 127.0.0.1:8080 ".to_string()),
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.proxy_url.as_deref(), Some("http://127.0.0.1:8080/"));

    // An invalid value is preserved verbatim so it stays visible and keeps blocking downloads.
    let mut cfg = Config {
        proxy_url: Some("http://".to_string()),
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.proxy_url.as_deref(), Some("http://"));
}

#[test]
fn proxy_credentials_are_sealed_at_rest_and_restored_on_load() {
    let dir = std::env::temp_dir().join(format!("leanget-proxy-seal-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("config.toml");

    let cfg = Config {
        proxy_url: Some("http://user:SECRET@127.0.0.1:8080".to_string()),
        ..Config::default()
    };
    cfg.save_to(&path).expect("save config");
    let stored = fs::read_to_string(&path).expect("stored config");
    assert!(stored.contains("dpapi1:"), "{stored}");
    assert!(
        !stored.contains("SECRET"),
        "proxy password must not be stored in plaintext"
    );
    assert_eq!(
        Config::load_from(&path).proxy_url.as_deref(),
        Some("http://user:SECRET@127.0.0.1:8080/")
    );

    // A proxy without userinfo stays plaintext, so portable config copies keep working.
    let plain = Config {
        proxy_url: Some("http://127.0.0.1:8080".to_string()),
        ..Config::default()
    };
    plain.save_to(&path).expect("save plain config");
    let stored_plain = fs::read_to_string(&path).expect("stored plain config");
    assert!(!stored_plain.contains("dpapi1:"), "{stored_plain}");
    assert!(
        stored_plain.contains("sealed_v1 = true"),
        "save stamps the LG-R17-004 marker even without a credentialed proxy: {stored_plain}"
    );
    assert_eq!(
        Config::load_from(&path).proxy_url.as_deref(),
        Some("http://127.0.0.1:8080/")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn proxy_unseal_sentinel_and_sealed_blob_survive_unrelated_save() {
    // LG-R17-001: a proxy sealed for another user/machine must not vanish
    // (sentinel + blob) on the next unrelated save, which previously
    // persisted `proxy_url = None` with no flag — the following start then
    // silently connected directly, bypassing the intended proxy.
    let dir = std::env::temp_dir().join(format!(
        "leanget-proxy-unseal-sentinel-{}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("config.toml");

    // Corrupt/other-user sealed blob: invalid base64 after `dpapi1:` fails
    // unseal on every platform (same fixture style as the dpapi tests).
    let blob = "dpapi1:!!!not-valid-base64!!!";
    fs::write(&path, format!("proxy_url = \"{blob}\"\n")).expect("write fixture");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.proxy_url, None, "unsealed-proxy value is dropped");
    assert!(loaded.proxy_unseal_failed, "sentinel set at load");
    assert_eq!(
        loaded.proxy_sealed_blob_backup.as_deref(),
        Some(blob),
        "sealed blob kept for verbatim write-back"
    );

    // An unrelated change saved through the normal path must preserve both.
    let mut mutated = loaded;
    mutated.max_concurrent_downloads = 5;
    mutated.save_to(&path).expect("save config");

    let stored = fs::read_to_string(&path).expect("stored config");
    assert!(
        stored.contains(blob),
        "blob written back verbatim: {stored}"
    );
    assert!(
        stored.contains("proxy_unseal_failed = true"),
        "sentinel persisted: {stored}"
    );
    assert!(!stored.contains("proxy_sealed_blob_backup"), "{stored}");

    let reloaded = Config::load_from(&path);
    assert_eq!(reloaded.max_concurrent_downloads, 5);
    assert_eq!(reloaded.proxy_url, None);
    assert!(
        reloaded.proxy_unseal_failed,
        "sentinel survives save+reload"
    );
    assert_eq!(reloaded.proxy_sealed_blob_backup.as_deref(), Some(blob));

    // Sentinel-only fallback: with no backup left (blob lost before this
    // change), the persisted flag alone still blocks direct connections.
    let sentinel_only = Config {
        proxy_unseal_failed: true,
        ..Config::default()
    };
    sentinel_only
        .save_to(&path)
        .expect("save sentinel-only config");
    let stored = fs::read_to_string(&path).expect("stored config");
    assert!(stored.contains("proxy_unseal_failed = true"), "{stored}");
    let reloaded = Config::load_from(&path);
    assert!(reloaded.proxy_unseal_failed);
    assert_eq!(reloaded.proxy_url, None);
    assert_eq!(reloaded.proxy_sealed_blob_backup, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn post_marker_plaintext_credentialed_proxy_is_blocked() {
    // LG-R17-004: marker set + plaintext credentialed proxy (hand-downgraded
    // config) must hit the existing unseal-failure path: dropped + sentinel.
    let dir = fresh_dir("r17_marker_proxy_block");
    let path = dir.join("config.toml");
    let cfg = Config {
        sealed_v1: true,
        proxy_url: Some("http://user:SECRET@127.0.0.1:8080".to_string()),
        ..Config::default()
    };
    // Serialize directly, bypassing save_to's sealing (the downgrade shape).
    fs::write(&path, toml::to_string_pretty(&cfg).expect("serialize")).expect("write");

    let loaded = Config::load_from(&path);
    assert_eq!(loaded.proxy_url, None, "downgraded plaintext proxy dropped");
    assert!(
        loaded.proxy_unseal_failed,
        "sentinel set (serde-skip, this base)"
    );
    assert!(loaded.sealed_v1);

    // A proxy without userinfo carries no credentials: post-marker plaintext
    // stays acceptable by design (LG-009).
    let plain = Config {
        sealed_v1: true,
        proxy_url: Some("http://127.0.0.1:8080".to_string()),
        ..Config::default()
    };
    fs::write(&path, toml::to_string_pretty(&plain).expect("serialize")).expect("write");
    let loaded = Config::load_from(&path);
    assert_eq!(loaded.proxy_url.as_deref(), Some("http://127.0.0.1:8080/"));
    assert!(!loaded.proxy_unseal_failed);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn proxy_unseal_sentinel_clears_only_on_explicit_reconfigure() {
    // LG-R17-001: the Settings apply/clear path (settings_view.rs) sets the
    // new proxy and clears sentinel + backup together; that persisted
    // state must reload unblocked. Config-level mirror of that closure.
    let dir =
        std::env::temp_dir().join(format!("leanget-proxy-unseal-clear-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("config.toml");

    fs::write(&path, "proxy_url = \"dpapi1:!!!not-valid-base64!!!\"\n").expect("write fixture");
    let mut cfg = Config::load_from(&path);
    assert!(cfg.proxy_unseal_failed);

    // Explicit apply of a new proxy (what apply_proxy_input does on success).
    cfg.proxy_url = Some("http://127.0.0.1:8080".to_string());
    cfg.proxy_unseal_failed = false;
    cfg.proxy_sealed_blob_backup = None;
    cfg.save_to(&path).expect("save config");

    let stored = fs::read_to_string(&path).expect("stored config");
    assert!(!stored.contains("dpapi1:"), "stale blob gone: {stored}");
    assert!(stored.contains("proxy_unseal_failed = false"), "{stored}");
    let reloaded = Config::load_from(&path);
    assert!(!reloaded.proxy_unseal_failed);
    assert_eq!(reloaded.proxy_sealed_blob_backup, None);
    assert_eq!(
        reloaded.proxy_url.as_deref(),
        Some("http://127.0.0.1:8080/")
    );

    // Explicit clear (empty input in Settings) likewise stays cleared.
    let mut reloaded = reloaded;
    reloaded.proxy_url = None;
    reloaded.proxy_unseal_failed = false;
    reloaded.proxy_sealed_blob_backup = None;
    reloaded.save_to(&path).expect("save cleared config");
    let reloaded = Config::load_from(&path);
    assert!(!reloaded.proxy_unseal_failed);
    assert_eq!(reloaded.proxy_url, None);

    // Old files predating the persisted sentinel default to `false`.
    fs::write(&path, "theme = \"dark\"\n").expect("write legacy fixture");
    let legacy = Config::load_from(&path);
    assert!(!legacy.proxy_unseal_failed, "missing key defaults to false");
    assert_eq!(legacy.proxy_sealed_blob_backup, None);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn legacy_plaintext_credentialed_proxy_loads_and_next_save_seals_with_marker() {
    // LG-R17-004 migration (real DPAPI, like the LG-009 proxy test):
    // pre-marker plaintext credentialed proxy is accepted, next save seals
    // it and stamps the marker.
    let dir = fresh_dir("r17_marker_proxy_legacy");
    let path = dir.join("config.toml");
    let cfg = Config {
        proxy_url: Some("http://user:SECRET@127.0.0.1:8080".to_string()),
        ..Config::default()
    };
    fs::write(&path, toml::to_string_pretty(&cfg).expect("serialize")).expect("write");

    let loaded = Config::load_from(&path);
    assert!(!loaded.sealed_v1, "legacy file has no marker");
    assert!(!loaded.proxy_unseal_failed);
    assert_eq!(
        loaded.proxy_url.as_deref(),
        Some("http://user:SECRET@127.0.0.1:8080/")
    );

    loaded.save_to(&path).expect("save migrated");
    let stored = fs::read_to_string(&path).expect("stored config");
    assert!(stored.contains("dpapi1:"), "{stored}");
    assert!(stored.contains("sealed_v1 = true"), "{stored}");
    assert!(!stored.contains("SECRET"), "{stored}");

    let reloaded = Config::load_from(&path);
    assert!(reloaded.sealed_v1);
    assert_eq!(
        reloaded.proxy_url.as_deref(),
        Some("http://user:SECRET@127.0.0.1:8080/")
    );

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn fresh_install_save_stamps_sealed_v1_marker() {
    // LG-R17-004: a first save (no credentialed fields present) stamps the
    // marker and loads back clean — fresh installs are unaffected besides
    // the flag itself.
    let dir = fresh_dir("r17_marker_fresh");
    let cfg_path = dir.join("config.toml");
    Config::default().save_to(&cfg_path).expect("save config");
    let stored = fs::read_to_string(&cfg_path).expect("stored config");
    assert!(stored.contains("sealed_v1 = true"), "{stored}");
    let loaded_cfg = Config::load_from(&cfg_path);
    assert!(loaded_cfg.sealed_v1);
    assert_eq!(loaded_cfg.proxy_url, None);
    assert!(!loaded_cfg.proxy_unseal_failed);

    let state_path = dir.join("state.toml");
    PersistedState::default()
        .save_to(&state_path)
        .expect("save state");
    let stored = fs::read_to_string(&state_path).expect("stored state");
    assert!(stored.contains("sealed_v1 = true"), "{stored}");
    let loaded_state = PersistedState::load_from(&state_path);
    assert!(loaded_state.sealed_v1);
    assert!(loaded_state.items.is_empty());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn peek_extension_id_reads_only_that_field_and_never_writes() {
    let dir = std::env::temp_dir().join(format!("leanget-peek-{}", std::process::id()));
    fs::create_dir_all(&dir).expect("temp dir");
    let path = dir.join("config.toml");

    assert_eq!(peek_extension_id(&path), None, "missing file");

    fs::write(
        &path,
        "theme = \"dark\"\nextension_id = \" abcdefghijklmnopabcdefghijklmnop \"\n",
    )
    .expect("write");
    assert_eq!(
        peek_extension_id(&path).as_deref(),
        Some("abcdefghijklmnopabcdefghijklmnop")
    );

    fs::write(&path, "this is [not toml").expect("write corrupt");
    assert_eq!(peek_extension_id(&path), None);
    assert!(path.exists(), "a corrupt config must not be moved away");
    assert!(!dir.join("config.toml.corrupt").exists());

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn state_item_cap_truncation_keeps_newest_rows_and_caps_pending_entries() {
    let row = |id: u64| DownloadItem {
        id: DownloadId(id),
        url: format!("https://example.com/file-{id}.zip"),
        filename: format!("file-{id}.zip"),
        target_path: PathBuf::from(format!("C:/Downloads/file-{id}.zip")),
        part_path: PathBuf::from("stored.part"),
        meta_path: PathBuf::from("stored.meta"),
        status: DownloadStatus::Paused,
        total_bytes: None,
        downloaded_bytes: 0,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges: false,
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
    };
    let mut state = PersistedState {
        items: (1..=4).map(row).collect(),
        post_processing: (1..=4)
            .map(|id| PendingPostProcessing {
                id: DownloadId(id),
                resumes: 0,
                target_path: PathBuf::from(format!("C:/Downloads/file-{id}.zip")),
            })
            .collect(),
        ..Default::default()
    };
    let dropped = apply_state_item_cap(&mut state, 2);
    assert_eq!(dropped, 2);
    assert_eq!(
        state.items.iter().map(|i| i.id.0).collect::<Vec<_>>(),
        vec![1, 2],
        "rows are newest-first, so the oldest tail is dropped"
    );
    assert_eq!(state.post_processing.len(), 2);
    assert_eq!(state.post_processing[0].id, DownloadId(1));
}

fn ef_temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "leanget_ef_{tag}_{}_{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    ));
    fs::create_dir_all(&dir).expect("temp dir");
    dir
}

#[test]
fn unknown_config_fields_and_version_survive_a_round_trip() {
    let dir = ef_temp_dir("unknown");
    let path = dir.join("config.toml");
    fs::write(
        &path,
        "config_version = 99\ntheme = \"dark\"\nfuture_option = \"keep-me\"\n[future_table]\nnested = 7\n",
    )
    .expect("write");
    let cfg = Config::load_from(&path);
    assert_eq!(cfg.config_version, 99);
    cfg.save_to(&path).expect("save");
    let raw = fs::read_to_string(&path).expect("read back");
    assert!(raw.contains("future_option"), "unknown key dropped: {raw}");
    assert!(raw.contains("keep-me"));
    assert!(raw.contains("future_table"), "unknown table dropped: {raw}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn one_broken_field_salvages_the_rest_of_the_config() {
    let dir = ef_temp_dir("salvage");
    let path = dir.join("config.toml");
    fs::write(
        &path,
        "theme = \"dark\"\nmax_concurrent_downloads = \"not-a-number\"\nglobal_speed_limit_bps = 123456\n",
    )
    .expect("write");
    let (cfg, notice) = Config::load_from_with_notice(&path);
    assert_eq!(cfg.global_speed_limit_bps, 123456, "good field salvaged");
    assert!(notice.is_some(), "original preserved as .corrupt");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn load_blocked_config_refuses_to_overwrite_the_unread_original() {
    let dir = ef_temp_dir("blocked");
    let path = dir.join("config.toml");
    fs::write(&path, "theme = \"dark\"\n").expect("write");
    let cfg = Config {
        load_blocked: true,
        ..Config::default()
    };
    assert!(cfg.save_to(&path).is_err());
    assert_eq!(
        fs::read_to_string(&path).expect("kept"),
        "theme = \"dark\"\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[test]
fn symlinked_config_is_refused_and_blocks_saves() {
    let dir = ef_temp_dir("symlink_cfg");
    let real = dir.join("real.toml");
    fs::write(&real, "theme = \"dark\"\n").expect("write real");
    let link = dir.join("config.toml");
    std::os::unix::fs::symlink(&real, &link).expect("link");
    let cfg = Config::load_from(&link);
    assert!(cfg.load_blocked, "symlink load must block saves");
    assert!(cfg.save_to(&link).is_err());
    assert_eq!(
        fs::read_to_string(&real).expect("kept"),
        "theme = \"dark\"\n"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn normalize_rejects_invalid_extension_id_and_traversal_download_dir() {
    let mut cfg = Config {
        extension_id: "../../evil".to_string(),
        download_dir: PathBuf::from(r"C:\Downloads\..\Windows"),
        ..Config::default()
    };
    cfg.normalize();
    assert!(crate::io::native_host_reg::validate_extension_id(
        &cfg.extension_id
    ));
    assert!(
        !cfg.download_dir
            .components()
            .any(|c| matches!(c, Component::ParentDir))
    );
}

#[test]
fn pending_corrupt_notices_dedup_and_cap() {
    let mut cfg = Config::default();
    for i in 0..100 {
        cfg.queue_corrupt_notice("config", Path::new(&format!("/tmp/b{i}.corrupt")));
        cfg.queue_corrupt_notice("config", Path::new(&format!("/tmp/b{i}.corrupt")));
    }
    assert_eq!(
        cfg.pending_corrupt_notices.len(),
        MAX_PENDING_CORRUPT_NOTICES
    );
}

#[test]
fn implausible_state_row_is_degraded_on_load() {
    let dir = ef_temp_dir("row_degrade");
    let path = dir.join("state.toml");
    let mut item = DownloadItem {
        id: DownloadId(1),
        url: "file:///etc/passwd".into(),
        filename: "x.bin".into(),
        target_path: dir.join("x.bin"),
        part_path: dir.join("x.bin.leanget.part"),
        meta_path: dir.join("x.bin.leanget.meta"),
        status: DownloadStatus::Paused,
        total_bytes: Some(10),
        downloaded_bytes: 999,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges: false,
        etag: Some("bad\r\nheader".into()),
        last_modified: None,
        referrer: None,
        user_agent: None,
        cookies: None,
        had_cookies: false,
        url_auth_header: None,
        had_url_auth: false,
        post_phase: None,
        post_started_unix: None,
        created_at_unix: u64::MAX,
        segment_progress: vec![f32::NAN, 2.5],
        expected_sha256: Some("not-hex".into()),
        sha256_verified: Some(true),
        sha256_error: None,
        extract_error: None,
        post_extract_done: false,
        extracted_dir: None,
        extracted_dir_identity: None,
        recycle_pending: false,
        recycle_error: None,
    };
    item.status = DownloadStatus::Paused;
    let state = PersistedState {
        items: vec![item],
        ..Default::default()
    };
    state.save_to(&path).expect("save");
    let loaded = PersistedState::load_from(&path);
    let row = &loaded.items[0];
    assert!(matches!(row.status, DownloadStatus::Failed { .. }));
    assert_eq!(row.downloaded_bytes, 10);
    assert_eq!(row.etag, None);
    assert_eq!(row.expected_sha256, None);
    assert!(row.segment_progress.iter().all(|p| (0.0..=1.0).contains(p)));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn peek_extension_id_validates_format() {
    let dir = ef_temp_dir("peek");
    let path = dir.join("config.toml");
    fs::write(&path, "extension_id = \"not-a-valid-id\"\n").expect("write");
    assert_eq!(peek_extension_id(&path), None);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn relative_env_profile_is_ignored_and_switch_warns() {
    let resolved = resolve_app_data_dir(
        None,
        Some(std::ffi::OsStr::new("relative\\appdata")),
        Some(std::ffi::OsStr::new("")),
    );
    assert_eq!(resolved, PathBuf::from(".leanget"));
    let dir = ef_temp_dir("profile_switch");
    let exe = dir.join("exe");
    let roaming = dir.join("roaming");
    fs::create_dir_all(exe.join("data")).expect("exe data");
    fs::create_dir_all(roaming.join("LeanGet")).expect("roaming");
    fs::write(roaming.join("LeanGet").join("config.toml"), "").expect("cfg");
    let warning = profile_switch_warning(Some(&exe), Some(roaming.as_os_str()), &exe.join("data"));
    assert!(warning.is_some(), "existing other profile must warn");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn oversized_encoded_config_is_not_written() {
    let dir = ef_temp_dir("save_guard");
    let path = dir.join("config.toml");
    let mut cfg = Config::default();
    cfg.extra.insert(
        "blob".to_string(),
        toml::Value::String("x".repeat(MAX_CONFIG_BYTES + 1)),
    );
    assert!(cfg.save_to(&path).is_err());
    assert!(!path.exists(), "unloadable file must not be written");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn thousand_row_state_round_trip() {
    let dir = ef_temp_dir("thousand");
    let path = dir.join("state.toml");
    let items = (0..1000)
        .map(|i| DownloadItem {
            id: DownloadId(i + 1),
            url: format!("https://example.com/file{i}.bin"),
            filename: format!("file{i}.bin"),
            target_path: dir.join(format!("file{i}.bin")),
            part_path: dir.join(format!("file{i}.bin.leanget.part")),
            meta_path: dir.join(format!("file{i}.bin.leanget.meta")),
            status: DownloadStatus::Paused,
            total_bytes: Some(100),
            downloaded_bytes: 50,
            speed_bps: 0,
            eta_secs: None,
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
        })
        .collect();
    let state = PersistedState {
        items,
        ..Default::default()
    };
    state.save_to(&path).expect("save 1000");
    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.items.len(), 1000);
    assert_eq!(loaded.items[999].filename, "file999.bin");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn config_toml_mutations_never_panic_and_salvage_keeps_valid_fields() {
    // Parser-fuzz invariant (deterministic corpus): arbitrary mutations of
    // a valid config either parse, salvage, or default — never panic, and
    // a salvaged value always normalizes to a saveable config.
    let base = "theme = \"dark\"\nmax_concurrent_downloads = 3\nglobal_speed_limit_bps = 9999\n";
    let mut seed = 0x1234_5678u32;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        seed
    };
    for _ in 0..200 {
        let mut mutated = base.as_bytes().to_vec();
        for _ in 0..(next() % 8 + 1) {
            let pos = (next() as usize) % mutated.len();
            mutated[pos] = (next() % 128) as u8;
        }
        let Ok(text) = String::from_utf8(mutated) else {
            continue;
        };
        if let Some((mut cfg, _)) = salvage_toml::<Config>(&text) {
            cfg.normalize();
            assert!(toml::to_string_pretty(&cfg).is_ok());
        }
    }
}

#[test]
fn max_connection_secs_defaults_and_deserializes_legacy_configs() {
    assert_eq!(Config::default().max_connection_secs, None);

    let dir = fresh_dir("cfg_max_conn_legacy");
    let path = dir.join("config.toml");
    fs::write(&path, "max_concurrent_downloads = 2\n").expect("write legacy config");
    let loaded = Config::load_from(&path);
    assert_eq!(loaded.max_connection_secs, None);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn max_connection_secs_normalizes_zero_and_clamps_bounds() {
    let mut cfg = Config {
        max_connection_secs: Some(0),
        ..Config::default()
    };
    cfg.normalize();
    assert_eq!(cfg.max_connection_secs, None, "Some(0) disables the cap");

    cfg.max_connection_secs = Some(15);
    cfg.normalize();
    assert_eq!(cfg.max_connection_secs, Some(MIN_MAX_CONNECTION_SECS));

    cfg.max_connection_secs = Some(200_000);
    cfg.normalize();
    assert_eq!(cfg.max_connection_secs, Some(MAX_MAX_CONNECTION_SECS));

    cfg.max_connection_secs = Some(300);
    cfg.normalize();
    assert_eq!(cfg.max_connection_secs, Some(300));
}

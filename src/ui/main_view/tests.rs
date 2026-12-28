use super::*;
use crate::core::model::PostPhase;
use crate::core::remote_zip::RemoteZipEntry;
use crate::ui::{format_bytes, format_eta, parse_internet_shortcut, parse_internet_shortcut_text};
use reqwest::header::HeaderMap;
use std::fs;

const HASH_A: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
const HASH_B: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn map_item(id: u64, status: DownloadStatus, filename: &str) -> Arc<DownloadItem> {
    Arc::new(DownloadItem {
        id: DownloadId(id),
        url: "https://example.com/x".to_string(),
        filename: filename.to_string(),
        target_path: PathBuf::from("x"),
        part_path: PathBuf::from("x.part"),
        meta_path: PathBuf::from("x.meta"),
        status,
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
    })
}

fn map_items() -> VecDeque<Arc<DownloadItem>> {
    VecDeque::from([
        map_item(1, DownloadStatus::Paused, "a.mkv"),
        map_item(2, DownloadStatus::Downloading, "b.zip"),
        map_item(3, DownloadStatus::Completed, "c.mkv"),
    ])
}

#[test]
fn row_index_map_identity_fast_path_needs_no_vec() {
    let items = map_items();
    let map = RowIndexMap::build(&items, StatusFilter::All, "");
    assert_eq!(map, RowIndexMap::Identity(3));
    assert_eq!(map.len(), 3);
    assert!(!map.is_empty());
    assert_eq!(map.get(0), Some(0));
    assert_eq!(map.get(2), Some(2));
    assert_eq!(map.get(3), None, "past-the-end positions stay unmapped");
}

#[test]
fn row_index_map_filtered_path_keeps_the_old_predicate() {
    let items = map_items();
    assert_eq!(
        RowIndexMap::build(&items, StatusFilter::Completed, ""),
        RowIndexMap::Filtered(Arc::from([2]))
    );
    assert_eq!(
        RowIndexMap::build(&items, StatusFilter::All, "mkv"),
        RowIndexMap::Filtered(Arc::from([0, 2]))
    );
    assert_eq!(
        RowIndexMap::build(&items, StatusFilter::All, "MkV"),
        RowIndexMap::Filtered(Arc::from([0, 2])),
        "the search query is borrowed raw, not pre-lowercased"
    );
    assert_eq!(
        RowIndexMap::build(&items, StatusFilter::Active, ""),
        RowIndexMap::Filtered(Arc::from([1]))
    );
    let none = RowIndexMap::build(&items, StatusFilter::Active, "mkv");
    assert_eq!(none, RowIndexMap::Filtered(Arc::from([])));
    assert!(none.is_empty());
    assert_eq!(none.get(0), None);
    let filtered = RowIndexMap::build(&items, StatusFilter::All, "mkv");
    assert_eq!(filtered.get(1), Some(2));
    assert_eq!(filtered.get(2), None);
    assert_eq!(
        RowIndexMap::build(&VecDeque::new(), StatusFilter::All, ""),
        RowIndexMap::Identity(0)
    );
}

/// Manual timing harness for the `Filtered(Arc<[usize]>)` cache-hit clone (LG-R19-102):
/// 5k filtered indices cloned 1000x should be refcount bumps, not 5M copied `usize`s.
/// Ignored by default; run with `-- --ignored --nocapture`.
#[test]
#[ignore = "timing harness"]
fn row_index_map_clone_timing_5k() {
    let map = RowIndexMap::Filtered(Arc::from((0..5_000).collect::<Vec<_>>()));
    let start = std::time::Instant::now();
    let mut cloned_len = 0usize;
    for _ in 0..1_000 {
        let cloned = std::hint::black_box(map.clone());
        cloned_len = cloned.len();
    }
    println!(
        "1000 clones of a 5000-entry Filtered map: {:?}",
        start.elapsed()
    );
    assert_eq!(cloned_len, 5_000);
    assert_eq!(map.get(4_999), Some(4_999));
}

#[test]
fn row_index_cache_hit_requires_query_filter_and_content_revision() {
    let key: RowIndexCacheKey = ("mkv".to_string(), StatusFilter::Completed, 7);
    assert!(row_index_cache_hit(&key, "mkv", StatusFilter::Completed, 7));
    assert!(
        !row_index_cache_hit(&key, "zip", StatusFilter::Completed, 7),
        "a query change must miss"
    );
    assert!(
        !row_index_cache_hit(&key, "mkv", StatusFilter::All, 7),
        "a filter change must miss"
    );
    assert!(
        !row_index_cache_hit(&key, "mkv", StatusFilter::Completed, 8),
        "a content_revision bump (status/filename/membership change) must miss"
    );
}

#[test]
fn filter_hit_count_and_no_match_texts_are_honest_about_filenames() {
    assert_eq!(filter_hit_count_text(2, 3), "2 of 3");
    assert_eq!(filter_hit_count_text(0, 3), "0 of 3");
    assert_eq!(filter_hit_count_text(3, 3), "3 of 3");
    assert_eq!(
        no_match_message("mkv", 0),
        "No filenames match \"mkv\". The filter checks filenames only."
    );
}

#[test]
fn no_match_message_counts_filenames_hidden_by_status_filter() {
    let items = map_items();
    // Active filter + "mkv": a.mkv (Paused) and c.mkv (Completed) match the filename
    // but are hidden by the status filter; b.zip is active but does not match.
    assert_eq!(
        filename_matches_hidden_by_status_filter(&items, StatusFilter::Active, "mkv"),
        2
    );
    assert_eq!(
        no_match_message("mkv", 2),
        "No filenames match \"mkv\" in the current filter — 2 filename matches hidden by the status filter."
    );
    // Singular grammar for a single hidden match (Completed filter hides Paused a.mkv).
    assert_eq!(
        filename_matches_hidden_by_status_filter(&items, StatusFilter::Completed, "mkv"),
        1
    );
    assert_eq!(
        no_match_message("mkv", 1),
        "No filenames match \"mkv\" in the current filter — 1 filename match hidden by the status filter."
    );
    // All filter hides nothing; a query no filename matches hides nothing; an empty
    // query never counts as hidden matches for the no-match message.
    assert_eq!(
        filename_matches_hidden_by_status_filter(&items, StatusFilter::All, "mkv"),
        0
    );
    assert_eq!(
        filename_matches_hidden_by_status_filter(&items, StatusFilter::Active, "nope"),
        0
    );
    assert_eq!(
        filename_matches_hidden_by_status_filter(&items, StatusFilter::Active, ""),
        0
    );
    assert_eq!(
        no_match_message("nope", 0),
        "No filenames match \"nope\". The filter checks filenames only."
    );
}

#[test]
fn visible_index_of_id_maps_through_filter_and_identity() {
    let items = map_items();
    let filtered = RowIndexMap::build(&items, StatusFilter::All, "mkv");
    assert_eq!(
        visible_index_of_id(&filtered, &items, DownloadId(1)),
        Some(0)
    );
    assert_eq!(
        visible_index_of_id(&filtered, &items, DownloadId(3)),
        Some(1)
    );
    // b.zip is filtered out by the filename query.
    assert_eq!(visible_index_of_id(&filtered, &items, DownloadId(2)), None);
    let identity = RowIndexMap::build(&items, StatusFilter::All, "");
    assert_eq!(
        visible_index_of_id(&identity, &items, DownloadId(2)),
        Some(1)
    );
    assert_eq!(visible_index_of_id(&identity, &items, DownloadId(99)), None);
}

#[test]
fn query_became_nonempty_only_fires_on_the_transition_with_a_match() {
    assert!(query_became_nonempty(false, true, 1));
    assert!(!query_became_nonempty(true, true, 1), "later keystrokes");
    assert!(!query_became_nonempty(false, false, 1), "still empty");
    assert!(!query_became_nonempty(false, true, 0), "no match to reveal");
    assert!(!query_became_nonempty(true, false, 1), "clearing the query");
}

#[test]
fn row_control_keys_recover_only_row_download_ids() {
    assert_eq!(row_control_id("open-42"), Some(DownloadId(42)));
    assert_eq!(row_control_id("del-9001"), Some(DownloadId(9001)));
    assert_eq!(row_control_id("add-url-btn"), None);
    assert_eq!(row_control_id("flt-All"), None);
    assert_eq!(row_control_id("zip-close"), None);
    assert_eq!(row_control_id("url-not-a-number"), None);
}

#[test]
fn row_id_cache_builds_exact_ids_and_keeps_handles_lazy() {
    let cache = RowIdCache::new(DownloadId(42), "movie.mkv");
    assert_eq!(cache.row_id.as_str(), "row-42");
    assert_eq!(cache.row_filename_id.as_str(), "row-filename-42");
    assert_eq!(cache.row_status_id.as_str(), "row-status-42");
    assert_eq!(cache.open_id.as_str(), "open-42");
    assert_eq!(cache.sha_id.as_str(), "sha-42");
    assert_eq!(cache.copy_id.as_str(), "cpy-42");
    assert_eq!(cache.reveal_id.as_str(), "rev-42");
    assert_eq!(cache.next_id.as_str(), "next-42");
    assert_eq!(cache.now_id.as_str(), "now-42");
    assert_eq!(cache.reauth_id.as_str(), "reauth-42");
    assert_eq!(cache.url_id.as_str(), "url-42");
    assert_eq!(cache.toggle_id.as_str(), "tog-42");
    assert_eq!(cache.delete_id.as_str(), "del-42");
    assert_eq!(cache.filename.as_str(), "movie.mkv");
    // Handles are created lazily by the render path, never in the cache constructor.
    assert!(cache.open_handle.is_none());
    assert!(cache.sha_handle.is_none());
    assert!(cache.copy_handle.is_none());
    assert!(cache.reveal_handle.is_none());
    assert!(cache.next_handle.is_none());
    assert!(cache.now_handle.is_none());
    assert!(cache.reauth_handle.is_none());
    assert!(cache.url_handle.is_none());
    assert!(cache.toggle_handle.is_none());
    assert!(cache.delete_handle.is_none());
    for control in [
        &cache.open_id,
        &cache.sha_id,
        &cache.copy_id,
        &cache.reveal_id,
        &cache.next_id,
        &cache.now_id,
        &cache.reauth_id,
        &cache.url_id,
        &cache.toggle_id,
        &cache.delete_id,
    ] {
        assert_eq!(row_control_id(control.as_str()), Some(DownloadId(42)));
    }
}

fn controls_for(status: DownloadStatus) -> RowControls {
    row_controls(&status, false, false)
}

#[test]
fn row_controls_match_each_status_and_never_lookup_hidden_handles() {
    // Completed rows expose file actions; the copy button additionally needs a computed hash.
    let completed = controls_for(DownloadStatus::Completed);
    assert_eq!(
        completed,
        RowControls {
            open: true,
            sha: true,
            reveal: true,
            toggle: false,
            delete: true,
            ..RowControls::default()
        }
    );
    let completed_hash = row_controls(&DownloadStatus::Completed, false, true);
    assert!(completed_hash.copy);
    assert!(!completed.copy);

    // Finalizing: only the toggle shows, explicitly cancelling the remaining
    // post-processing steps (LG-001/LG-005); delete/open stay hidden until it ends.
    let finalizing = controls_for(DownloadStatus::Finalizing);
    assert!(finalizing.toggle, "cancel post-processing must be offered");
    assert!(!finalizing.delete && !finalizing.open && !finalizing.sha);

    // Queued rows offer next/start-now but no URL edit while waiting.
    let queued = controls_for(DownloadStatus::Queued);
    assert!(queued.next && queued.start_now && queued.toggle && queued.delete);
    assert!(!queued.open && !queued.update_url && !queued.reauth);

    // A plain running download can only be paused or removed.
    let downloading = controls_for(DownloadStatus::Downloading);
    assert!(downloading.toggle && downloading.delete);
    assert!(!downloading.open && !downloading.update_url && !downloading.next);
    assert!(!downloading.reauth);

    // An auth failure offers Re-auth and Update URL (it is not running).
    let auth_failure = controls_for(DownloadStatus::Failed {
        error: "HTTP 403 Forbidden".to_string(),
    });
    assert!(auth_failure.reauth && auth_failure.update_url && auth_failure.toggle);
    assert!(!auth_failure.open && !auth_failure.next);

    // A stale-cookie failure only offers Re-auth when the row actually carried cookies.
    let stale = DownloadStatus::Failed {
        error: "HTTP 404 Not Found".to_string(),
    };
    assert!(!row_controls(&stale, false, false).reauth);
    assert!(row_controls(&stale, true, false).reauth);
}

#[test]
fn static_filter_and_speed_pill_ids_are_unique() {
    let mut ids: Vec<&str> = FILTER_CHIP_IDS.to_vec();
    ids.extend(SPEED_PILLS.iter().map(|(id, _, _)| *id));
    let mut unique = ids.clone();
    unique.sort_unstable();
    unique.dedup();
    assert_eq!(unique.len(), ids.len(), "duplicate static control ID");

    let mut speeds: Vec<u64> = SPEED_PILLS.iter().map(|(_, _, bps)| *bps).collect();
    speeds.sort_unstable();
    speeds.dedup();
    assert_eq!(speeds.len(), SPEED_PILLS.len(), "duplicate speed value");
}

#[test]
fn toggle_action_pauses_queued_rows_and_resumes_without_start_now() {
    assert_eq!(toggle_action(true, false), ToggleAction::Pause);
    assert_eq!(toggle_action(false, true), ToggleAction::Pause);
    assert_eq!(toggle_action(false, false), ToggleAction::Resume);
}

#[test]
fn reauth_is_not_offered_for_rate_limits_or_server_errors() {
    assert!(!offers_reauth("HTTP 429 Too Many Requests", true));
    assert!(!offers_reauth("HTTP 503 Service Unavailable", true));
    assert!(!offers_reauth("request header timeout after 30s", true));
    assert!(!offers_reauth("HTTP 429 Too Many Requests", false));
    assert!(!offers_reauth("http 503 service unavailable", true));
}

#[test]
fn reauth_is_offered_for_auth_failures_and_cookie_rows() {
    assert!(offers_reauth("HTTP 403 Forbidden", false));
    assert!(offers_reauth("HTTP 401 Unauthorized", true));
    assert!(offers_reauth("HTTP 410 Gone", false));
    assert!(offers_reauth("server returned a web page", false));
    assert!(offers_reauth("HTTP 404 Not Found", true));
    assert!(!offers_reauth("HTTP 404 Not Found", false));
    assert!(offers_reauth(
        "HTTP 407 Proxy Authentication Required",
        false
    ));
    assert!(offers_reauth("Access Denied", false));
    assert!(offers_reauth("Proxy Authentication Required", false));
}

#[test]
fn reauth_checks_mixed_case_errors_without_lowercasing() {
    assert!(!offers_reauth("HTTP 503 Service Unavailable", true));
    assert!(!offers_reauth("Too Many Requests", true));
    assert!(!offers_reauth("Request TIMED OUT", true));
    assert!(offers_reauth("COOKIE expired", false));
    assert!(offers_reauth("HTTP 403", true));
    assert!(offers_reauth("Web Page returned", false));
}

#[test]
fn row_status_cache_finalizing_without_start_ignores_clock_ticks() {
    let mut finalizing = status_item(DownloadStatus::Finalizing);
    finalizing.post_phase = Some(PostPhase::Hashing);
    // Without `post_started_unix` the label is constant, so clock ticks keep the cache valid.
    let key = RowStatusCache::capture(&finalizing, 0, false, 0, 100);
    assert!(
        key.matches(&finalizing, 0, false, 0, 200),
        "no post start: clock tick must not invalidate finalizing text"
    );
    finalizing.post_started_unix = Some(95);
    let started_key = RowStatusCache::capture(&finalizing, 0, false, 0, 100);
    assert!(started_key.matches(&finalizing, 0, false, 0, 100));
    assert!(
        !started_key.matches(&finalizing, 0, false, 0, 101),
        "with post start: elapsed tick invalidates finalizing text"
    );
}

fn status_item(status: DownloadStatus) -> DownloadItem {
    (*map_item(1, status, "a.bin")).clone()
}

#[test]
fn row_status_text_matches_previous_formatting_for_every_status() {
    let queued = status_item(DownloadStatus::Queued);
    assert_eq!(row_status_text(&queued, 0, false, 0, 100), "Queued");
    assert_eq!(
        row_status_text(&queued, 0, true, 9, 100),
        "Scheduled · starts 09:00"
    );

    let probing = status_item(DownloadStatus::Probing);
    assert_eq!(row_status_text(&probing, 0, false, 0, 100), "Connecting…");

    let mut downloading = status_item(DownloadStatus::Downloading);
    downloading.total_bytes = Some(1_048_576);
    downloading.downloaded_bytes = 524_288;
    downloading.eta_secs = Some(65);
    assert_eq!(
        row_status_text(&downloading, 1_048_576, false, 0, 100),
        format!(
            "{} · {} of {} · ETA {}",
            format_speed(1_048_576),
            format_bytes(524_288),
            format_bytes(1_048_576),
            format_eta(Some(65))
        )
    );
    downloading.total_bytes = None;
    downloading.eta_secs = None;
    assert_eq!(
        row_status_text(&downloading, 0, false, 0, 100),
        format!(
            "{} · {} of ? · ETA {}",
            format_speed(0),
            format_bytes(524_288),
            format_eta(None)
        )
    );

    let mut paused = status_item(DownloadStatus::Paused);
    paused.total_bytes = Some(2048);
    paused.downloaded_bytes = 1024;
    assert_eq!(
        row_status_text(&paused, 0, false, 0, 100),
        format!("Paused · {} of {}", format_bytes(1024), format_bytes(2048))
    );
    paused.total_bytes = None;
    assert_eq!(
        row_status_text(&paused, 0, false, 0, 100),
        format!("Paused · {} of ?", format_bytes(1024))
    );

    let mut finalizing = status_item(DownloadStatus::Finalizing);
    assert_eq!(
        row_status_text(&finalizing, 0, false, 0, 100),
        "Finalizing…"
    );
    finalizing.post_phase = Some(PostPhase::Hashing);
    finalizing.post_started_unix = Some(97);
    assert_eq!(
        row_status_text(&finalizing, 0, false, 0, 100),
        "Hashing… · 3s"
    );
    finalizing.post_phase = Some(PostPhase::Extracting);
    assert_eq!(row_status_text(&finalizing, 0, false, 0, 90), "Extracting…");

    let mut completed = status_item(DownloadStatus::Completed);
    completed.downloaded_bytes = 1024;
    completed.total_bytes = Some(2048);
    assert_eq!(
        row_status_text(&completed, 0, false, 0, 100),
        format!("Completed · {}", format_bytes(2048))
    );
    completed.extract_error = Some("skipped a.txt".to_string());
    assert_eq!(
        row_status_text(&completed, 0, false, 0, 100),
        format!(
            "Completed · {} · Extract: skipped a.txt",
            format_bytes(2048)
        )
    );
    completed.total_bytes = None;
    assert_eq!(
        row_status_text(&completed, 0, false, 0, 100),
        format!(
            "Completed · {} · Extract: skipped a.txt",
            format_bytes(1024)
        )
    );

    let failed = status_item(DownloadStatus::Failed {
        error: "HTTP 403 Forbidden".to_string(),
    });
    assert_eq!(
        row_status_text(&failed, 0, false, 0, 100),
        "Failed · HTTP 403 Forbidden"
    );
}

#[test]
fn row_status_cache_reuses_unchanged_inputs_and_updates_on_change() {
    let mut item = status_item(DownloadStatus::Downloading);
    item.total_bytes = Some(1_048_576);
    item.downloaded_bytes = 1024;
    item.eta_secs = Some(30);
    let key = RowStatusCache::capture(&item, 2048, true, 7, 100);
    assert!(key.matches(&item, 2048, true, 7, 100));
    assert!(!key.matches(&item, 4096, true, 7, 100), "speed change");
    // Downloading text ignores schedule flags and the render clock; changing only those
    // inputs must NOT invalidate the cached string.
    assert!(
        key.matches(&item, 2048, false, 7, 100),
        "unrelated schedule flag must not invalidate downloading text"
    );
    assert!(
        key.matches(&item, 2048, true, 8, 101),
        "unrelated start hour/clock must not invalidate downloading text"
    );
    item.downloaded_bytes = 2048;
    assert!(!key.matches(&item, 2048, true, 7, 100), "downloaded change");
    item.downloaded_bytes = 1024;
    item.total_bytes = Some(2048);
    assert!(!key.matches(&item, 2048, true, 7, 100), "total change");
    item.total_bytes = Some(1_048_576);
    item.eta_secs = Some(60);
    assert!(!key.matches(&item, 2048, true, 7, 100), "eta change");

    let failed = status_item(DownloadStatus::Failed {
        error: "HTTP 403".to_string(),
    });
    let failed_key = RowStatusCache::capture(&failed, 0, false, 0, 100);
    assert!(failed_key.matches(&failed, 0, false, 0, 100));
    assert!(!failed_key.matches(
        &status_item(DownloadStatus::Failed {
            error: "HTTP 401".to_string()
        }),
        0,
        false,
        0,
        100
    ));

    let mut completed = status_item(DownloadStatus::Completed);
    let completed_key = RowStatusCache::capture(&completed, 0, false, 0, 100);
    assert!(completed_key.matches(&completed, 0, false, 0, 100));
    completed.extract_error = Some("partial".to_string());
    assert!(
        !completed_key.matches(&completed, 0, false, 0, 100),
        "extract error change"
    );

    let mut finalizing = status_item(DownloadStatus::Finalizing);
    finalizing.post_phase = Some(PostPhase::Hashing);
    finalizing.post_started_unix = Some(95);
    let fin_key = RowStatusCache::capture(&finalizing, 0, false, 0, 100);
    assert!(fin_key.matches(&finalizing, 0, false, 0, 100));
    assert!(
        !fin_key.matches(&finalizing, 0, false, 0, 101),
        "elapsed second change"
    );
    finalizing.post_started_unix = None;
    assert!(
        !fin_key.matches(&finalizing, 0, false, 0, 100),
        "post start change"
    );
    finalizing.post_phase = None;
    assert!(
        !fin_key.matches(&finalizing, 0, false, 0, 100),
        "phase change"
    );

    let queued = status_item(DownloadStatus::Queued);
    let queued_key = RowStatusCache::capture(&queued, 0, false, 12, 100);
    assert!(queued_key.matches(&queued, 0, false, 12, 100));
    assert!(
        !queued_key.matches(&queued, 0, true, 12, 100),
        "schedule wait change"
    );
    assert!(
        !queued_key.matches(&queued, 0, false, 13, 100),
        "start hour change"
    );
}

#[test]
fn row_status_cache_keys_bytes_at_display_tier() {
    // 1024 and 1025 both render "1 KB": the Downloading/Paused byte keys must
    // hit across that tick and miss across the "2 KB" boundary (1536 rounds up).
    let mut item = status_item(DownloadStatus::Downloading);
    item.downloaded_bytes = 1024;
    item.total_bytes = Some(2048);
    let key = RowStatusCache::capture(&item, 0, false, 0, 100);
    item.downloaded_bytes = 1025;
    assert!(key.matches(&item, 0, false, 0, 100), "same displayed KB");
    item.downloaded_bytes = 1536;
    assert!(!key.matches(&item, 0, false, 0, 100), "crosses to 2 KB");
    item.downloaded_bytes = 1024;
    item.total_bytes = Some(2049);
    assert!(
        key.matches(&item, 0, false, 0, 100),
        "total same displayed KB"
    );
    item.total_bytes = Some(2560);
    assert!(
        !key.matches(&item, 0, false, 0, 100),
        "total crosses to 3 KB"
    );

    let mut paused = status_item(DownloadStatus::Paused);
    paused.downloaded_bytes = 1024;
    paused.total_bytes = Some(2048);
    let paused_key = RowStatusCache::capture(&paused, 0, false, 0, 100);
    paused.downloaded_bytes = 1025;
    assert!(
        paused_key.matches(&paused, 0, false, 0, 100),
        "paused same KB"
    );
    paused.downloaded_bytes = 1023;
    assert!(
        !paused_key.matches(&paused, 0, false, 0, 100),
        "paused drops to bytes tier"
    );
}

fn zip_entry(name: &str, method: u16, flags: u16, is_dir: bool) -> RemoteZipEntry {
    RemoteZipEntry {
        name: name.to_string(),
        compressed_size: 10,
        uncompressed_size: 10,
        is_dir,
        is_symlink: false,
        is_non_file: false,
        method,
        local_header_offset: 0,
        flags,
        crc32: 0,
    }
}

#[test]
fn zip_preview_urls_are_detected_case_insensitively() {
    assert!(looks_like_zip_url("https://example.com/a.ZIP"));
    assert!(looks_like_zip_url("https://example.com/a.zip?token=1#frag"));
    assert!(!looks_like_zip_url("https://example.com/a.zipped"));
    assert!(!looks_like_zip_url("https://example.com/a.tar.gz"));
}

// LG-R21-001: the open-time snapshot is the full composed root
// (download_dir/stem[/subfolder]); mutating the "live" config values after
// open cannot move it (extraction uses the snapshot verbatim), and the same
// snapshot carries the trusted download dir it was composed under. The
// cache-reuse path stamps the same fields in `open_zip_preview`.
#[test]
fn zip_dest_root_snapshot_is_immune_to_later_config_changes() {
    let ruled = MainView::remote_zip_dest_root_for(
        std::path::Path::new("/dl-a"),
        "pack.zip",
        Some(std::path::Path::new("sub")),
    );
    assert_eq!(ruled, PathBuf::from("/dl-a").join("pack").join("sub"));
    let unruled =
        MainView::remote_zip_dest_root_for(std::path::Path::new("/dl-a"), "pack.zip", None);
    assert_eq!(unruled, PathBuf::from("/dl-a").join("pack"));

    // Simulate open -> config change -> extract: the preview's stamped
    // snapshot (set from the open-time composition above) must not move.
    let mut live_download_dir = PathBuf::from("/dl-a");
    let mut controller = ZipPreviewController::new();
    let (_, _) = controller.open("url".into(), "pack.zip".into(), HeaderMap::new());
    let state = controller.current_mut().expect("preview");
    state.dest_root = ruled.clone();
    state.download_dir = live_download_dir.clone();
    live_download_dir = PathBuf::from("/dl-b");
    assert_eq!(state.dest_root, ruled);
    assert_eq!(state.download_dir, PathBuf::from("/dl-a"));
    // A fresh composition from the mutated live values differs — extraction
    // must NOT recompute it (that is the LG-R21-001 bug this guards).
    let live_subfolder = Some(PathBuf::from("other"));
    let recomputed = MainView::remote_zip_dest_root_for(
        &live_download_dir,
        "pack.zip",
        live_subfolder.as_deref(),
    );
    assert_ne!(recomputed, state.dest_root);
}

#[test]
fn zip_selection_skips_directories_and_unsupported_entries() {
    let mut controller = ZipPreviewController::new();
    let (_, _) = controller.open("url".into(), "a.zip".into(), HeaderMap::new());
    let state = controller.current_mut().expect("preview");
    state.set_entries(
        vec![
            zip_entry("docs/", 0, 0, true),
            zip_entry("a.txt", 0, 0, false),
            zip_entry("a.txt.deflate", 8, 0, false),
            zip_entry("encrypted.bin", 8, 1, false),
            zip_entry("legacy.lzma", 14, 0, false),
        ],
        0,
    );
    state.select_all();

    let picked = state.selected_entries();
    assert_eq!(picked.len(), 2);
    assert_eq!(picked[0].0.name, "a.txt");
    assert_eq!(picked[1].0.name, "a.txt.deflate");
}

#[test]
fn hash_state_is_computed_without_expected_digest() {
    assert_eq!(
        decide_hash_state(Some(HASH_A), None),
        HashVerifyState::Computed(SharedString::new_static(HASH_A))
    );
}

#[test]
fn hash_state_compares_against_expected_digest() {
    assert_eq!(
        decide_hash_state(Some(HASH_A), Some(HASH_A)),
        HashVerifyState::Verified
    );
    assert_eq!(
        decide_hash_state(Some(HASH_A), Some(&HASH_A.to_ascii_uppercase())),
        HashVerifyState::Verified
    );
    assert_eq!(
        decide_hash_state(Some(HASH_A), Some(HASH_B)),
        HashVerifyState::Mismatch
    );
    assert_eq!(
        decide_hash_state(None, Some(HASH_A)),
        HashVerifyState::Error
    );
    assert_eq!(decide_hash_state(None, None), HashVerifyState::Error);
}

/// Regression for the false Mismatch/Verified loop: after verifying file A without an expected
/// digest, the clipboard still holds whatever the user copied (never A's digest), so verifying
/// file B must not compare B against A.
#[test]
fn verifying_two_files_without_clipboard_hash_never_cross_compares() {
    let clipboard: Option<&str> = Some("https://example.com/file.zip");
    let expected = usable_clipboard_hash(clipboard, None);
    assert_eq!(expected, None);
    assert_eq!(
        decide_hash_state(Some(HASH_A), expected.as_deref()),
        HashVerifyState::Computed(SharedString::new_static(HASH_A))
    );
    assert_eq!(
        decide_hash_state(Some(HASH_B), expected.as_deref()),
        HashVerifyState::Computed(SharedString::new_static(HASH_B))
    );
}

#[test]
fn clipboard_hash_from_user_is_used_but_our_own_copy_is_ignored() {
    let text = format!("sha256: {}", HASH_A.to_ascii_uppercase());
    // A digest copied from a download page is the expected value (lower-cased by the extractor).
    assert_eq!(
        usable_clipboard_hash(Some(&text), None),
        Some(HASH_A.to_string())
    );
    assert_eq!(
        usable_clipboard_hash(Some(&text), Some(HASH_B)),
        Some(HASH_A.to_string())
    );
    // The digest we put there via "Copy hash" must not be taken as the next file's expectation.
    assert_eq!(usable_clipboard_hash(Some(HASH_A), Some(HASH_A)), None);
    assert_eq!(usable_clipboard_hash(None, None), None);
    assert_eq!(usable_clipboard_hash(Some("no hash here"), None), None);
}

#[test]
fn a_clipboard_hash_is_bound_to_a_single_url_only() {
    // AIO P3-7: a multi-URL paste has no unambiguous file for the digest.
    assert_eq!(
        expected_hash_for_urls(1, Some(HASH_A), None),
        Some(HASH_A.to_string())
    );
    assert_eq!(expected_hash_for_urls(2, Some(HASH_A), None), None);
    assert_eq!(expected_hash_for_urls(0, Some(HASH_A), None), None);
    assert_eq!(expected_hash_for_urls(1, None, None), None);
}

#[test]
fn the_clipboard_chip_matches_rows_on_the_canonical_url() {
    let known = [
        "https://example.com/file.zip",
        "https://example.com:443/other.zip#old",
    ];
    assert!(clipboard_url_is_listed(
        "https://EXAMPLE.com:443/file.zip#new",
        known.iter().copied()
    ));
    assert!(clipboard_url_is_listed(
        "https://example.com/other.zip",
        known.iter().copied()
    ));
    assert!(!clipboard_url_is_listed(
        "https://example.com/third.zip",
        known.iter().copied()
    ));
    assert!(!clipboard_url_is_listed("not a url", known.iter().copied()));
}

#[test]
fn speed_limit_input_is_validated_and_floored() {
    assert_eq!(parse_speed_limit_mb("0"), Ok(0));
    assert_eq!(parse_speed_limit_mb(" 2 "), Ok(2 * 1024 * 1024));
    assert_eq!(parse_speed_limit_mb("1,5"), Ok(1_572_864));
    assert_eq!(parse_speed_limit_mb("0.5"), Ok(524_288));
    // Tiny positive values would stall downloads: raised to the floor.
    assert_eq!(parse_speed_limit_mb("0.00001"), Ok(MIN_CUSTOM_LIMIT_BPS));
    for bad in ["", "abc", "-1", "-0.5", "NaN", "inf", "1e400", "2000000"] {
        assert!(
            parse_speed_limit_mb(bad).is_err(),
            "{bad:?} must be rejected"
        );
    }
}

#[test]
fn recent_set_is_bounded_and_deduplicated() {
    let mut set = RecentSet::new(3);
    for v in ["a", "b", "a", "c", "d"] {
        set.insert(v.to_string());
    }
    // "a" was inserted first and evicted when "d" arrived; the duplicate "a" did not refresh it.
    assert!(!set.contains("a"));
    assert!(set.contains("b") && set.contains("c") && set.contains("d"));
    assert_eq!(set.order.len(), 3);
}

#[test]
fn delete_requires_armed_confirmation() {
    // First click only arms; nothing is removed yet.
    assert_eq!(
        delete_click_action(false, false, None),
        DeleteClick::Arm { delete_disk: false }
    );
    assert_eq!(
        delete_click_action(true, false, None),
        DeleteClick::Arm { delete_disk: false }
    );
    // Shift on a completed row arms disk deletion.
    assert_eq!(
        delete_click_action(true, true, None),
        DeleteClick::Arm { delete_disk: true }
    );
    // Shift on a running/queued row never touches the disk.
    assert_eq!(
        delete_click_action(false, true, None),
        DeleteClick::Arm { delete_disk: false }
    );
    // Second click removes with the armed intent.
    assert_eq!(
        delete_click_action(true, false, Some(true)),
        DeleteClick::Remove { delete_disk: true }
    );
    assert_eq!(
        delete_click_action(false, true, Some(false)),
        DeleteClick::Remove { delete_disk: false }
    );
}

#[test]
fn snapshot_notify_gating_skips_unchanged_and_inactive_frames() {
    let prev = EngineSnapshot::default();
    // Unchanged + inactive: skip. Unchanged + active + no speed change: skip.
    assert!(!main_snapshot_should_notify(
        &prev,
        &prev.clone(),
        false,
        false,
        false
    ));
    assert!(!main_snapshot_should_notify(
        &prev,
        &prev.clone(),
        false,
        false,
        true
    ));
    // Any visible delta or speed change repaints while active.
    assert!(main_snapshot_should_notify(
        &prev,
        &prev.clone(),
        true,
        false,
        true
    ));
    let mut progressed = prev.clone();
    progressed.aggregate_progress = Some(0.5);
    assert!(main_snapshot_should_notify(
        &prev,
        &progressed,
        false,
        false,
        true
    ));
    assert!(!main_snapshot_should_notify(
        &prev,
        &progressed,
        false,
        false,
        false
    ));
    // Structural changes repaint even while inactive.
    assert!(main_snapshot_should_notify(
        &prev,
        &prev.clone(),
        false,
        true,
        false
    ));
}

#[test]
fn settings_notify_throttles_to_one_hz_only_while_settings_open() {
    let t0 = Instant::now();
    // Settings closed: always allowed, even with a very recent last notify.
    assert!(settings_notify_allowed(false, Some(t0), t0));
    assert!(settings_notify_allowed(
        false,
        Some(t0),
        t0 + Duration::from_millis(1)
    ));
    assert!(settings_notify_allowed(false, None, t0));
    // Settings open, no previous notify: allowed.
    assert!(settings_notify_allowed(true, None, t0));
    // Settings open, last notify < 1 s ago: throttled.
    assert!(!settings_notify_allowed(
        true,
        Some(t0),
        t0 + Duration::from_millis(999)
    ));
    // Settings open, last notify >= 1 s ago: allowed again.
    assert!(settings_notify_allowed(
        true,
        Some(t0),
        t0 + Duration::from_secs(1)
    ));
    assert!(settings_notify_allowed(
        true,
        Some(t0),
        t0 + Duration::from_secs(5)
    ));
}

#[test]
fn clear_completed_requires_armed_confirmation() {
    // First click only arms; the second click clears.
    assert_eq!(clear_click_action(false), ClearClick::Arm);
    assert_eq!(clear_click_action(true), ClearClick::Clear);
}

#[test]
fn add_each_reports_only_failed_urls() {
    let urls = vec![
        "http://a/".to_string(),
        "http://bad/".to_string(),
        "http://c/".to_string(),
    ];
    let mut seen = Vec::new();
    let failed = add_each(urls, |u| {
        seen.push(u.to_string());
        if u.contains("bad") {
            Err("boom".to_string())
        } else {
            Ok(())
        }
    });
    assert_eq!(seen.len(), 3, "a failure must not stop later URLs");
    assert_eq!(
        failed,
        vec![("http://bad/".to_string(), "boom".to_string())]
    );
    assert!(add_each(vec!["http://a/".to_string()], |_| Ok(())).is_empty());
}

#[test]
fn shortcut_text_yields_only_http_urls() {
    assert_eq!(
        parse_internet_shortcut_text("[InternetShortcut]\r\nURL=https://example.com/a.zip\r\n"),
        Some("https://example.com/a.zip".to_string())
    );
    assert_eq!(
        parse_internet_shortcut_text("\u{feff}URL= http://example.com/x \n"),
        Some("http://example.com/x".to_string())
    );
    assert_eq!(
        parse_internet_shortcut_text("URL=file:///c:/secret\nURL=ftp://h/x"),
        None
    );
    assert_eq!(parse_internet_shortcut_text("[InternetShortcut]"), None);
}

#[test]
fn shortcut_file_read_is_size_capped() {
    let dir = std::env::temp_dir().join(format!("leanget_url_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let small = dir.join("small.url");
    fs::write(
        &small,
        "[InternetShortcut]\nURL=https://example.com/f.iso\n",
    )
    .expect("write");
    assert_eq!(
        parse_internet_shortcut(&small),
        Some("https://example.com/f.iso".to_string())
    );

    // URL line only after the cap: must not be read (file would otherwise be slurped whole).
    let big = dir.join("big.url");
    let mut body = "#".repeat(65 * 1024 + 16);
    body.push_str("\nURL=https://example.com/late.iso\n");
    fs::write(&big, body).expect("write");
    assert_eq!(parse_internet_shortcut(&big), None);

    // Missing file is a clean None, not a panic.
    assert_eq!(parse_internet_shortcut(&dir.join("missing.url")), None);
}

// LG-019: trap wrap bounds mirror the rendered context-menu item order
// (completed vs. finalizing vs. active; ZIP only matters while finalizing).
#[test]
fn context_menu_trap_bounds_match_rendered_item_order() {
    assert_eq!(
        context_menu_trap_bounds(true, false, false),
        ("ctx-open", "ctx-remove")
    );
    assert_eq!(
        context_menu_trap_bounds(false, true, false),
        ("ctx-cancel-post", "ctx-copy-url")
    );
    assert_eq!(
        context_menu_trap_bounds(false, true, true),
        ("ctx-cancel-post", "ctx-inspect-zip")
    );
    assert_eq!(
        context_menu_trap_bounds(false, false, false),
        ("ctx-toggle", "ctx-remove")
    );
    assert_eq!(
        context_menu_trap_bounds(false, false, true),
        ("ctx-toggle", "ctx-remove")
    );
}

// Regression: GPUI 0.2.2's `on_click` natively fires `ClickEvent::Keyboard`
// on `KeyUpEvent("enter" | "space")` when focused. A duplicate `on_key_down`
// handler in `context_menu_item` caused `ctx-inspect-zip` to open the ZIP
// picker on `KeyDown` and move focus to `zip-close-btn`, where the matching
// `KeyUp` 3 ms later immediately clicked Close (and could double-fire
// `ctx-remove`).
#[test]
fn context_menu_item_uses_on_click_without_duplicate_key_down() {
    let src = include_str!("widgets.rs");
    let start = src
        .find("pub(super) fn context_menu_item(")
        .expect("context_menu_item function must exist");
    let end = src[start..]
        .find("pub(super) fn status_button(")
        .expect("status_button boundary must exist");
    let body = &src[start..start + end];
    assert!(
        body.contains(".on_click("),
        "context_menu_item must handle activation via GPUI's native on_click"
    );
    assert!(
        !body.contains(".on_key_down("),
        "context_menu_item must not duplicate activation on KeyDown (leaks KeyUp across focus changes)"
    );
    assert!(
        !body.contains("is_activation_key("),
        "context_menu_item must rely on GPUI's KeyUp Enter/Space click dispatch"
    );
}

// Regression: every focusable control in LeanGet uses GPUI 0.2.2's native
// `on_click` (which already dispatches `ClickEvent::Keyboard` on `KeyUp` for
// unmodified Enter/Space). Duplicate `on_key_down(is_activation_key)` handlers
// caused toggles to flip ON->OFF, steppers to jump by 2, and two-step delete
// buttons to arm on KeyDown and confirm on KeyUp.
#[test]
fn ui_helpers_and_views_do_not_duplicate_keydown_activation() {
    let widgets = include_str!("widgets.rs");
    let fb_start = widgets
        .find("pub(super) fn focus_button(")
        .expect("focus_button function must exist");
    let fb_body = &widgets[fb_start..];
    assert!(
        !fb_body.contains(".on_key_down("),
        "focus_button must not add a duplicate KeyDown activation handler"
    );

    let settings = include_str!("../settings_view.rs");
    let fc_start = settings
        .find("fn focusable_chip(")
        .expect("focusable_chip function must exist");
    let fc_end = settings[fc_start..]
        .find("fn stepper_row(")
        .expect("stepper_row boundary must exist");
    let fc_body = &settings[fc_start..fc_start + fc_end];
    assert!(
        fc_body.contains(".on_click("),
        "focusable_chip must handle activation via GPUI's native on_click"
    );
    assert!(
        !fc_body.contains(".on_key_down("),
        "focusable_chip must not duplicate activation on KeyDown"
    );

    let ui_sources = [
        ("src/ui/mod.rs", include_str!("../mod.rs")),
        ("src/ui/main_view.rs", include_str!("../main_view.rs")),
        ("src/ui/main_view/overlays.rs", include_str!("overlays.rs")),
        ("src/ui/main_view/row.rs", include_str!("row.rs")),
        ("src/ui/main_view/widgets.rs", widgets),
        ("src/ui/settings_view.rs", settings),
        ("src/ui/mini_view.rs", include_str!("../mini_view.rs")),
    ];
    for (path, src) in ui_sources {
        assert!(
            !src.contains("is_activation_key"),
            "{path} must not define or call is_activation_key (use GPUI's native on_click)"
        );
    }
}

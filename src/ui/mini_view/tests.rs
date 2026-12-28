use super::*;
use crate::ui::{format_bytes, format_eta, format_speed};

fn item(status: DownloadStatus) -> DownloadItem {
    DownloadItem {
        id: crate::core::model::DownloadId(1),
        url: "https://example.com/a.bin".to_string(),
        filename: "a.bin".to_string(),
        target_path: std::path::PathBuf::from("C:/dl/a.bin"),
        part_path: std::path::PathBuf::from("C:/dl/a.bin.leanget.part"),
        meta_path: std::path::PathBuf::from("C:/dl/a.bin.leanget.meta"),
        status,
        total_bytes: Some(1024),
        downloaded_bytes: 0,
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

fn snapshot(items: Vec<DownloadItem>) -> EngineSnapshot {
    let active_items: Vec<&DownloadItem> = items.iter().filter(|i| i.status.is_active()).collect();
    let active_count = active_items.len();
    let active_speeds: Vec<(crate::core::model::DownloadId, u64)> =
        active_items.iter().map(|i| (i.id, i.speed_bps)).collect();
    let active_eta_max = active_items.iter().filter_map(|i| i.eta_secs).max();
    let all_paused = !items.is_empty()
        && items
            .iter()
            .filter(|i| i.status != DownloadStatus::Completed)
            .all(|i| matches!(i.status, DownloadStatus::Paused));
    EngineSnapshot {
        active_count,
        active_speeds,
        active_eta_max,
        all_paused,
        items: Arc::new(
            items
                .into_iter()
                .map(Arc::new)
                .collect::<std::collections::VecDeque<_>>(),
        ),
        ..EngineSnapshot::default()
    }
}

#[test]
fn desired_rect_for_clamp_keeps_pill_origin_and_size_on_dpi_change() {
    let current_pill = PhysicalRect {
        left: 2050,
        top: 900,
        right: 2302,
        bottom: 951,
    };
    let saved_bar = MiniWindowPos {
        x: 120,
        y: 80,
        width: Some(420),
        height: Some(200),
    };
    let rect = desired_rect_for_clamp(current_pill, Some(saved_bar), false, true, 1.0, 16, 10);
    assert_eq!(rect.left, 2050);
    assert_eq!(rect.top, 900);
    assert_eq!(rect.width(), MINI_PILL_WIDTH_PX.round() as i32 + 16);
    assert_eq!(rect.height(), MINI_PILL_HEIGHT_PX.round() as i32 + 10);
}

#[test]
fn desired_rect_for_clamp_restores_origin_only_on_initial_open() {
    let current = PhysicalRect {
        left: 1920,
        top: 100,
        right: 2370,
        bottom: 232,
    };
    let saved_bar = MiniWindowPos {
        x: 120,
        y: 80,
        width: Some(400),
        height: Some(120),
    };
    let restored = desired_rect_for_clamp(current, Some(saved_bar), true, false, 1.25, 16, 10);
    assert_eq!(restored.left, 120);
    assert_eq!(restored.top, 80);
    assert_eq!(restored.width(), 516);
    assert_eq!(restored.height(), 160);

    let moved_dpi = desired_rect_for_clamp(current, Some(saved_bar), false, false, 1.0, 14, 8);
    assert_eq!(moved_dpi.left, 1920);
    assert_eq!(moved_dpi.top, 100);
    assert_eq!(moved_dpi.width(), 414);
    assert_eq!(moved_dpi.height(), 128);
}

#[test]
fn dragged_rect_keeps_the_grab_offset_and_window_size() {
    let current = PhysicalRect {
        left: 200,
        top: 150,
        right: 675,
        bottom: 550,
    };
    let rect = dragged_rect(
        PhysicalPoint { x: 500, y: 400 },
        PhysicalPoint { x: 200, y: 150 },
        PhysicalPoint { x: 800, y: 500 },
        current,
    );
    assert_eq!(rect.left, 500);
    assert_eq!(rect.top, 250);
    assert_eq!(rect.width(), current.width());
    assert_eq!(rect.height(), current.height());
}

#[test]
fn expansion_rect_adds_the_dwm_border_inset() {
    let pill = PhysicalRect {
        left: 1692,
        top: 977,
        right: 1920,
        bottom: 1030,
    };
    // 300x76 logical at 125% is 375x95 content; the pill's 228x53 rect has an 18x10 inset,
    // so the expanded window rect must be 375+18 by 95+10, not just the content size.
    let rect = expansion_rect(pill, 300.0, 76.0, 1.25, 18, 10);
    assert_eq!(rect.left, 1692);
    assert_eq!(rect.top, 977);
    assert_eq!(rect.width(), 375 + 18);
    assert_eq!(rect.height(), 95 + 10);
}

#[test]
fn mini_row_cache_builds_exact_ids_and_refreshes_changed_text() {
    let mut downloading = item(DownloadStatus::Downloading);
    downloading.total_bytes = Some(1024);
    downloading.downloaded_bytes = 0;
    downloading.eta_secs = None;
    let mut cache = MiniRowCache::new(&downloading, 0);
    assert_eq!(cache.filename_id.as_str(), "mini-filename-1");
    assert_eq!(cache.status_id.as_str(), "mini-status-1");
    assert_eq!(cache.filename.as_str(), "a.bin");
    assert_eq!(cache.percent_text.as_str(), "0%");
    assert_eq!(
        cache.status_text.as_str(),
        format!(
            "{} · {} / {} · ETA {}",
            format_speed(0),
            format_bytes(0),
            format_bytes(1024),
            format_eta(None)
        )
    );

    // Changed download values refresh the status and percent text.
    downloading.downloaded_bytes = 512;
    downloading.eta_secs = Some(65);
    let before_status = cache.status_text.clone();
    cache.update(&downloading, 1_048_576);
    assert_eq!(cache.percent_text.as_str(), "50%");
    assert_eq!(
        cache.status_text.as_str(),
        format!(
            "{} · {} / {} · ETA {}",
            format_speed(1_048_576),
            format_bytes(512),
            format_bytes(1024),
            format_eta(Some(65))
        )
    );
    assert_ne!(cache.status_text.as_str(), before_status.as_str());

    // Changing only the filename refreshes the filename and leaves the cached status as-is.
    let status_before_rename = cache.status_text.clone();
    downloading.filename = "renamed.bin".to_string();
    cache.update(&downloading, 1_048_576);
    assert_eq!(cache.filename.as_str(), "renamed.bin");
    assert_eq!(cache.status_text.as_str(), status_before_rename.as_str());

    // Changing speed or ETA alone still refreshes the downloading status text.
    let status_before_speed = cache.status_text.clone();
    cache.update(&downloading, 2 * 1_048_576);
    assert_ne!(cache.status_text.as_str(), status_before_speed.as_str());
    let status_before_eta = cache.status_text.clone();
    downloading.eta_secs = Some(90);
    cache.update(&downloading, 2 * 1_048_576);
    assert_ne!(cache.status_text.as_str(), status_before_eta.as_str());
    assert!(cache.status_text.as_str().ends_with(&format_eta(Some(90))));

    // Representative statuses match MainView strings.
    let paused = {
        let mut i = item(DownloadStatus::Paused);
        i.total_bytes = None;
        i.downloaded_bytes = 2048;
        i
    };
    let cached = MiniRowCache::new(&paused, 0);
    assert_eq!(cached.status_text.as_str(), "Paused · 2 KB");
    assert_eq!(cached.percent_text.as_str(), "0%");

    let queued = MiniRowCache::new(&item(DownloadStatus::Queued), 0);
    assert_eq!(queued.status_text.as_str(), "Queued");
    let probing = MiniRowCache::new(&item(DownloadStatus::Probing), 0);
    assert_eq!(probing.status_text.as_str(), "Connecting…");
    let finalizing = MiniRowCache::new(&item(DownloadStatus::Finalizing), 0);
    assert_eq!(finalizing.status_text.as_str(), "Finalizing…");
    let completed = MiniRowCache::new(&item(DownloadStatus::Completed), 0);
    assert_eq!(completed.status_text.as_str(), "Completed · 0 B / 1 KB");
    let failed = MiniRowCache::new(
        &item(DownloadStatus::Failed {
            error: "boom".to_string(),
        }),
        0,
    );
    assert_eq!(failed.status_text.as_str(), "Failed · boom");
}

#[test]
fn mini_row_cache_percent_key_uses_displayed_precision() {
    let mut downloading = item(DownloadStatus::Downloading);
    downloading.total_bytes = Some(10_000);
    downloading.downloaded_bytes = 100;
    let mut cache = MiniRowCache::new(&downloading, 0);
    assert_eq!(cache.percent_text.as_str(), "1%");
    assert_eq!(cache.percent_key, Some(1));

    // 1.1% still displays as "1%": the key must not change at sub-display precision.
    downloading.downloaded_bytes = 110;
    cache.update(&downloading, 0);
    assert_eq!(cache.percent_key, Some(1));
    assert_eq!(cache.percent_text.as_str(), "1%");

    downloading.downloaded_bytes = 200;
    cache.update(&downloading, 0);
    assert_eq!(cache.percent_key, Some(2));
    assert_eq!(cache.percent_text.as_str(), "2%");
}

#[test]
fn mini_row_status_key_keys_bytes_at_display_tier() {
    // Mirror of the main-row rule: 1024/1025 both display "1 KB".
    let mut downloading = item(DownloadStatus::Downloading);
    downloading.downloaded_bytes = 1024;
    downloading.total_bytes = Some(2048);
    let key = MiniRowStatusKey::capture(&downloading, 0, 100);
    downloading.downloaded_bytes = 1025;
    assert!(key.matches_item(&downloading, 0, 100), "same displayed KB");
    downloading.downloaded_bytes = 1536;
    assert!(!key.matches_item(&downloading, 0, 100), "crosses to 2 KB");

    let mut paused = item(DownloadStatus::Paused);
    paused.downloaded_bytes = 1024;
    paused.total_bytes = Some(2048);
    let paused_key = MiniRowStatusKey::capture(&paused, 0, 100);
    paused.total_bytes = Some(2049);
    assert!(
        paused_key.matches_item(&paused, 0, 100),
        "total same displayed KB"
    );
    paused.total_bytes = Some(2560);
    assert!(
        !paused_key.matches_item(&paused, 0, 100),
        "total crosses to 3 KB"
    );
}

#[test]
fn mini_row_cache_refreshes_finalizing_and_completed_extract_error() {
    let mut fin = item(DownloadStatus::Finalizing);
    fin.post_phase = Some(PostPhase::Hashing);
    fin.post_started_unix = Some(100);
    let mut cache = MiniRowCache::new(&fin, 0);
    cache.update_at(&fin, 0, 100);
    assert_eq!(cache.status_text.as_str(), "Hashing…");

    // Elapsed second ticks forward even when downloaded/total bytes stay unchanged.
    cache.update_at(&fin, 0, 105);
    assert_eq!(cache.status_text.as_str(), "Hashing… · 5s");

    // Switching post-processing phase refreshes the label immediately.
    fin.post_phase = Some(PostPhase::Extracting);
    fin.post_started_unix = Some(105);
    cache.update_at(&fin, 0, 105);
    assert_eq!(cache.status_text.as_str(), "Extracting…");
    cache.update_at(&fin, 0, 108);
    assert_eq!(cache.status_text.as_str(), "Extracting… · 3s");

    // Completed extract_error arriving or changing invalidates the cached status string.
    let mut done = item(DownloadStatus::Completed);
    let mut done_cache = MiniRowCache::new(&done, 0);
    assert_eq!(done_cache.status_text.as_str(), "Completed · 0 B / 1 KB");
    done.extract_error = Some("corrupt zip".to_string());
    done_cache.update_at(&done, 0, 200);
    assert_eq!(
        done_cache.status_text.as_str(),
        "Completed · 0 B / 1 KB · Extract: corrupt zip"
    );
    done.extract_error = Some("disk full".to_string());
    done_cache.update_at(&done, 0, 201);
    assert_eq!(
        done_cache.status_text.as_str(),
        "Completed · 0 B / 1 KB · Extract: disk full"
    );
    done.extract_error = None;
    done_cache.update_at(&done, 0, 202);
    assert_eq!(done_cache.status_text.as_str(), "Completed · 0 B / 1 KB");
}

#[test]
fn mini_visible_changed_detects_active_eta_and_progress_changes() {
    let mut first = item(DownloadStatus::Downloading);
    first.eta_secs = Some(30);
    let snap_30 = snapshot(vec![first.clone()]);
    let mut second = first.clone();
    second.eta_secs = Some(90);
    let snap_90 = snapshot(vec![second]);
    assert!(mini_visible_changed(&snap_30, &snap_90));
    assert!(!mini_visible_changed(&snap_30, &snap_30));

    // A progress change below 1 px of the 300 px bar does not notify.
    let mut a = snapshot(vec![first.clone()]);
    a.aggregate_progress = Some(0.500);
    let mut b = snapshot(vec![first.clone()]);
    b.aggregate_progress = Some(0.5001);
    assert!(!mini_visible_changed(&a, &b));
    b.aggregate_progress = Some(0.51);
    assert!(mini_visible_changed(&a, &b));

    // A single active row keeps rename detection through the filename check.
    let mut renamed = first.clone();
    renamed.filename = "renamed.bin".to_string();
    let snap_renamed = snapshot(vec![renamed]);
    assert!(mini_visible_changed(&snap_30, &snap_renamed));
}

#[test]
fn compact_subtitle_reports_paused_count_instead_of_ready() {
    let paused = snapshot(vec![
        item(DownloadStatus::Paused),
        item(DownloadStatus::Paused),
    ]);
    assert_eq!(compact_subtitle(&paused, 0), "2 paused");
}

#[test]
fn compact_subtitle_shows_speed_and_eta_for_active_downloads() {
    let active = snapshot(vec![item(DownloadStatus::Downloading)]);
    assert_eq!(
        compact_subtitle(&active, 1_048_576),
        format!("{} · ETA {}", format_speed(1_048_576), format_eta(None))
    );
}

#[test]
fn compact_subtitle_prefers_finalizing_over_idle() {
    let finalizing = snapshot(vec![item(DownloadStatus::Finalizing)]);
    assert_eq!(compact_subtitle(&finalizing, 0), "Finalizing…");
}

#[test]
fn adjusted_opacity_clamps_and_disables_at_full() {
    assert_eq!(adjusted_opacity(98, 5), (100, false));
    assert_eq!(adjusted_opacity(100, -5), (95, true));
    assert_eq!(adjusted_opacity(36, -5), (35, true));
    assert_eq!(adjusted_opacity(50, 0), (50, true));
}

#[test]
fn compact_subtitle_keeps_failed_and_queued_visible() {
    let failed = || {
        item(DownloadStatus::Failed {
            error: "boom".to_string(),
        })
    };
    // Idle with failures/queue is not "Ready".
    let idle = snapshot(vec![failed(), item(DownloadStatus::Queued)]);
    assert_eq!(compact_subtitle(&idle, 0), "1 queued · 1 failed");
    // Active downloads do not hide them either.
    let active = snapshot(vec![
        item(DownloadStatus::Downloading),
        failed(),
        failed(),
        item(DownloadStatus::Queued),
    ]);
    assert_eq!(
        compact_subtitle(&active, 1_048_576),
        format!(
            "{} · ETA {} · 1 queued · 2 failed",
            format_speed(1_048_576),
            format_eta(None)
        )
    );
    // A second failure changes the visible text (notify gate).
    let mut one = snapshot(vec![failed()]);
    one.has_error = true;
    let mut two = snapshot(vec![failed(), failed()]);
    two.has_error = true;
    assert!(mini_visible_changed(&one, &two));
}

#[test]
fn compact_subtitle_is_ready_when_nothing_is_queued() {
    assert_eq!(compact_subtitle(&EngineSnapshot::default(), 0), "Ready");
}

#[test]
fn compute_resized_dimensions_respects_active_edges_and_bounds() {
    assert_eq!(
        compute_resized_dimensions(
            300.0,
            64.0,
            140.4,
            95.6,
            ResizeEdges {
                right: true,
                bottom: false,
            },
        ),
        (440.0, 64.0)
    );
    assert_eq!(
        compute_resized_dimensions(
            300.0,
            64.0,
            140.4,
            95.6,
            ResizeEdges {
                right: false,
                bottom: true,
            },
        ),
        (300.0, 160.0)
    );
    assert_eq!(
        compute_resized_dimensions(
            300.0,
            64.0,
            900.0,
            900.0,
            ResizeEdges {
                right: true,
                bottom: true,
            },
        ),
        (MINI_MAX_WIDTH, MINI_MAX_HEIGHT)
    );
    assert_eq!(
        compute_resized_dimensions(
            300.0,
            64.0,
            -500.0,
            -200.0,
            ResizeEdges {
                right: true,
                bottom: true,
            },
        ),
        (MINI_MIN_WIDTH, MINI_MIN_HEIGHT)
    );
}

#[test]
fn keyboard_resize_delta_maps_arrows_and_shift_fine_step() {
    // LG-R18-009: Left/Right = width, Up/Down = height; plain = 8 px, Shift = 1 px.
    assert_eq!(keyboard_resize_delta("left", false), Some((-8.0, 0.0)));
    assert_eq!(keyboard_resize_delta("right", false), Some((8.0, 0.0)));
    assert_eq!(keyboard_resize_delta("up", false), Some((0.0, -8.0)));
    assert_eq!(keyboard_resize_delta("down", false), Some((0.0, 8.0)));
    assert_eq!(keyboard_resize_delta("right", true), Some((1.0, 0.0)));
    assert_eq!(keyboard_resize_delta("down", true), Some((0.0, 1.0)));
    assert_eq!(keyboard_resize_delta("enter", false), None);
    assert_eq!(keyboard_resize_delta("escape", false), None);
}

#[test]
fn keyboard_resized_dimensions_reuses_mouse_clamps() {
    // One coarse step each way, clamped by the same bounds as compute_resized_dimensions.
    assert_eq!(
        keyboard_resized_dimensions(300.0, 200.0, "right", false),
        Some((308.0, 200.0))
    );
    assert_eq!(
        keyboard_resized_dimensions(300.0, 200.0, "down", true),
        Some((300.0, 201.0))
    );
    assert_eq!(
        keyboard_resized_dimensions(MINI_MAX_WIDTH, 200.0, "right", false),
        Some((MINI_MAX_WIDTH, 200.0))
    );
    assert_eq!(
        keyboard_resized_dimensions(300.0, MINI_MIN_HEIGHT, "up", false),
        Some((300.0, MINI_MIN_HEIGHT))
    );
    assert_eq!(keyboard_resized_dimensions(300.0, 200.0, "x", false), None);
}

#[test]
fn mini_detail_scroll_target_index_moves_row_or_page() {
    // LG-R18-010: top=2, bottom=5 -> page span is 4 rows.
    assert_eq!(mini_detail_scroll_target_index("up", 2, 5), Some(1));
    assert_eq!(mini_detail_scroll_target_index("up", 0, 5), Some(0));
    assert_eq!(mini_detail_scroll_target_index("down", 2, 5), Some(6));
    assert_eq!(mini_detail_scroll_target_index("pageup", 2, 5), Some(0));
    assert_eq!(mini_detail_scroll_target_index("pageup", 10, 13), Some(6));
    assert_eq!(mini_detail_scroll_target_index("pagedown", 2, 5), Some(9));
    assert_eq!(mini_detail_scroll_target_index("enter", 2, 5), None);
    assert_eq!(mini_detail_scroll_target_index("escape", 2, 5), None);
}

#[test]
fn mini_detail_scroll_applies_only_for_list_focus_in_detail_mode() {
    // LG-R18-010 guard: visible detail list + root/list focus only; a focused button
    // (opacity arrows) or a non-detail bar must never scroll the list.
    assert!(mini_detail_scroll_applies("down", true, true));
    assert!(mini_detail_scroll_applies("pageup", true, true));
    assert!(!mini_detail_scroll_applies("down", true, false));
    assert!(!mini_detail_scroll_applies("down", false, true));
    assert!(!mini_detail_scroll_applies("enter", true, true));
}

#[test]
fn collapsed_pill_takes_focus_even_when_a_bar_handle_is_still_marked_focused() {
    // LG-006 live walk: after auto-collapse the bar root keeps its FocusHandle even
    // though the bar is no longer rendered, so the pill must claim focus itself.
    assert_eq!(focus_target_for_mode(true, false, true), Some("mini-pill"));
    assert_eq!(focus_target_for_mode(true, false, false), Some("mini-pill"));
    assert_eq!(focus_target_for_mode(true, true, false), None);
}

#[test]
fn mini_overflow_footer_text_only_when_rows_are_hidden() {
    assert_eq!(mini_overflow_footer_text(0), None);
    assert_eq!(
        mini_overflow_footer_text(3).as_deref(),
        Some("+3 more — open the full view")
    );
}

#[test]
fn expanded_bar_reseeds_root_when_only_the_pill_is_focused() {
    assert_eq!(focus_target_for_mode(false, true, false), Some("mini-root"));
    assert_eq!(
        focus_target_for_mode(false, false, false),
        Some("mini-root")
    );
    assert_eq!(focus_target_for_mode(false, false, true), None);
    assert_eq!(focus_target_for_mode(false, true, true), Some("mini-root"));
}

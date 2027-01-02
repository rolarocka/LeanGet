use super::queue::{
    BatchIntake, matching_site_rule, segment_cap_after_probe, site_rule_subfolder_path,
};
use super::snapshot::{ETA_SPEED_TAU_SECS, ema_step, eta_countdown_step, stable_eta_secs};
use super::*;
use crate::core::filename::{meta_path_for, part_path_for};
use crate::core::model::{AddDownloadRequest, AddOutcome};
use crate::core::part_file::{load_part_meta, save_part_meta};
use crate::core::test_support::*;
use std::fs;
use std::path::Path;
use std::sync::atomic::AtomicUsize;

fn regression_row(dir: &Path, id: u64, status: DownloadStatus) -> DownloadItem {
    DownloadItem {
        id: DownloadId(id),
        url: "https://example.com/file.zip".into(),
        filename: "file.zip".into(),
        target_path: dir.join("file.zip"),
        part_path: dir.join("file.zip.leanget.part"),
        meta_path: dir.join("file.zip.leanget.meta"),
        status,
        total_bytes: Some(4),
        downloaded_bytes: 4,
        speed_bps: 0,
        eta_secs: None,
        supports_ranges: true,
        etag: Some("\"v1\"".into()),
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
    }
}

#[tokio::test]
async fn invalid_cookies_fail_intake_loudly() {
    let dir = fresh_dir("bad_cookies");
    let engine = engine_for(&dir, |_| {});
    let result = engine.add_download(AddDownloadRequest {
        url: "https://example.com/file.zip".into(),
        cookies: Some("session=abc\r\nInjected: yes".into()),
        ..Default::default()
    });
    assert!(
        matches!(result, Err(EngineError::InvalidCookies)),
        "invalid cookies must not be silently dropped: {result:?}"
    );
    assert!(engine.snapshot().items.is_empty());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn cancel_remove_finalizing_deletes_extracted_dir_and_row_during_shutdown() {
    let dir = fresh_dir("cancel_finalizing");
    let engine = engine_for(&dir, |_| {});
    let extracted = dir.join("file");
    fs::create_dir_all(&extracted).expect("extracted dir");
    fs::write(extracted.join("inside.txt"), b"data").expect("extracted file");
    fs::write(dir.join("file.zip"), b"data").expect("target");
    let mut row = regression_row(&dir, 7, DownloadStatus::Finalizing);
    row.extracted_dir_identity =
        crate::io::atomic_fs::path_identity_no_reparse(&extracted).map(|(a, b, c)| [a, b, c]);
    row.extracted_dir = Some(extracted.clone());
    {
        let mut guard = engine.state.lock().expect("state");
        Arc::make_mut(&mut guard.items).push_back(Arc::new(row));
    }
    engine.shutting_down.store(true, Ordering::SeqCst);
    engine.cancel_remove(DownloadId(7), true);
    assert!(
        engine.snapshot().items.is_empty(),
        "cancel_remove always removes the row, even during shutdown"
    );
    for _ in 0..50 {
        if !extracted.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!extracted.exists(), "extract rests must be cleaned up");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn duplicate_completed_requires_size_proof() {
    let dir = fresh_dir("dup_proof");
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 0);
    // A same-name file of the wrong size is not proof of completion.
    fs::write(dir.join("file.zip"), b"no").expect("foreign file");
    {
        let mut guard = engine.state.lock().expect("state");
        Arc::make_mut(&mut guard.items).push_back(Arc::new(regression_row(
            &dir,
            3,
            DownloadStatus::Completed,
        )));
    }
    assert!(
        engine
            .find_existing_completed("https://example.com/file.zip")
            .is_none(),
        "wrong-size file must not count as already-completed"
    );
    fs::write(dir.join("file.zip"), b"data").expect("correct-size file");
    assert!(
        engine
            .find_existing_completed("https://example.com/file.zip")
            .is_some(),
        "size-proven file counts as already-completed"
    );
    let _ = fs::remove_dir_all(&dir);
}

/// Measurement harness (AR-038, LG-005; R17/Item 137): times one 20 Hz tick
/// (`sample_active_progress` with active rows + `publish_snapshot`) while
/// a published snapshot is retained. Rows are `Arc`-shared, so the tick
/// copies only the deque spine plus the few active rows. The 10_000-row
/// variant additionally prints a spine-clone line: a fresh snapshot `Arc`
/// is held alive across every sample, so `Arc::make_mut` on the deque spine
/// must clone the 10k pointer spine on every tick.
/// Run with: cargo test --release --lib measure_publish_snapshot_cost -- --ignored --nocapture
#[tokio::test]
#[ignore = "measurement harness; run with --ignored --nocapture"]
async fn measure_publish_snapshot_cost() {
    let dir = fresh_dir("tick_measure");
    for count in [100usize, 1_000, 5_000, 10_000] {
        let items: Vec<DownloadItem> = (0..count)
            .map(|i| DownloadItem {
                id: DownloadId(i as u64 + 1),
                url: format!("https://example.com/files/item-{i}.bin?token=abc123"),
                filename: format!("item-{i}.bin"),
                target_path: dir.join(format!("item-{i}.bin")),
                part_path: dir.join(format!("item-{i}.bin.leanget.part")),
                meta_path: dir.join(format!("item-{i}.bin.leanget.meta")),
                status: DownloadStatus::Paused,
                total_bytes: Some(1_000_000),
                downloaded_bytes: i as u64 * 10,
                speed_bps: 0,
                eta_secs: None,
                supports_ranges: true,
                etag: Some(format!("\"etag-{i}\"")),
                last_modified: None,
                referrer: Some("https://example.com/page".into()),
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
        let persisted = PersistedState {
            items,
            ..Default::default()
        };
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            persisted,
            dir.join("state.toml"),
        )
        .expect("engine");
        engine.publish_snapshot();
        // A held subscriber snapshot keeps the rows' Arc refcount >= 2,
        // like the real UI/tray subscribers on the 20 Hz tick.
        let _held_snapshot = engine.snapshot();
        let live_handles: Vec<Arc<AtomicU64>> = {
            // Two active downloading rows: the sample path must touch
            // only these rows in full, never the paused history.
            let mut guard = engine.state.lock().expect("state lock");
            let mut handles = Vec::new();
            for id in 1..=2.min(count) {
                let mut ctrl = test_control();
                let live = Arc::new(AtomicU64::new(4_096));
                ctrl.live_bytes = Arc::clone(&live);
                ctrl.last_sample_bytes = 0;
                ctrl.last_sample_at = std::time::Instant::now() - Duration::from_secs(1);
                guard.active.insert(DownloadId(id as u64), ctrl);
                handles.push(live);
            }
            handles
        };
        let start = std::time::Instant::now();
        for _ in 0..200 {
            for live in &live_handles {
                live.fetch_add(4_096, Ordering::Relaxed);
            }
            engine.sample_active_progress();
            engine.publish_snapshot();
        }
        let elapsed = start.elapsed();
        eprintln!(
            "tick(sample+publish) rows={count} avg={:?} per tick (200 ticks in {:?})",
            elapsed / 200,
            elapsed
        );
        if count == 10_000 {
            // Spine-clone case: hold a fresh snapshot Arc alive across each
            // sample (publish beforehand re-shares the current spine), so
            // `Arc::make_mut` in the sampler cannot avoid cloning the deque
            // spine on any tick. Same 200-tick loop, printed separately.
            let start = std::time::Instant::now();
            for _ in 0..200 {
                for live in &live_handles {
                    live.fetch_add(4_096, Ordering::Relaxed);
                }
                engine.publish_snapshot();
                let _held_snapshot = engine.snapshot();
                engine.sample_active_progress();
                engine.publish_snapshot();
            }
            let elapsed = start.elapsed();
            eprintln!(
                "tick(sample+publish, held snapshot per tick/spine-clone) rows={count} avg={:?} per tick (200 ticks in {:?})",
                elapsed / 200,
                elapsed
            );
        }
    }
    let _ = fs::remove_dir_all(&dir);
}

/// Measurement harness (R17, Item 137): times loading a synthetic
/// 10_000-row state file via
/// `PersistedState::load_from_with_notice_and_seal_seed` and engine
/// construction from the loaded rows; prints load ms and rows/sec for both.
///
/// Fixture limitation (honest gap): the primary timed variant writes the
/// TOML directly (`toml::to_string_pretty`, bypassing save-time sealing,
/// like the legacy-plaintext tests in `config/tests.rs`), so its distinct
/// referrers are plaintext and load takes the no-RPC passthrough in
/// `unseal_from_storage`. It therefore measures TOML parse + sanitize +
/// dedup (and the seal-seed build), NOT per-blob DPAPI unseal RPCs.
/// Forging pre-sealed `dpapi1:` blobs without DPAPI is infeasible
/// off-Windows, so a sealed variant is only timed when the roundtrip
/// through `save_to` on this machine actually wrote `dpapi1:` blobs
/// (verified in the file contents); otherwise that line prints a skip
/// note instead of a number. On the PC gate the sealed variant is
/// expected to appear (10_000 distinct seals/unseals dominate it).
///
/// R21 additions: a 0-row baseline line (empty state load + engine
/// construction; subtracting its construct time from the 10_000-row
/// construct line isolates per-row work from the fixed reqwest client
/// build in `DownloadEngine::new`), and a realistic-URL variant where
/// every row carries userinfo, a mixed-case host, explicit `:443` and a
/// fragment — all rows miss the `sanitize_stored_url` fast path
/// (`is_already_canonical_stored_url`), so its construct line prices the
/// full `Url::parse` fallback per row against the primary variant's
/// fast-path construct line. URL sanitizing runs in engine construction,
/// not in `PersistedState` load, so compare construct lines, not load
/// lines, for this delta.
/// Run with: cargo test --release --lib measure_state_load_cost -- --ignored --nocapture
#[tokio::test]
#[ignore = "measurement harness; run with --ignored --nocapture"]
async fn measure_state_load_cost() {
    let dir = fresh_dir("state_load_measure");
    // 0-row baseline: empty load + construction (fixed reqwest client
    // build + overhead, no per-row work).
    let empty_path = dir.join("state-empty.toml");
    PersistedState::default()
        .save_to(&empty_path)
        .expect("write empty state");
    let start = std::time::Instant::now();
    let (loaded_empty, _notice, _seed) =
        PersistedState::load_from_with_notice_and_seal_seed(&empty_path);
    let baseline_load = start.elapsed();
    assert!(loaded_empty.items.is_empty(), "baseline must load 0 rows");
    let start = std::time::Instant::now();
    let baseline_engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        loaded_empty,
        dir.join("state.toml"),
    )
    .expect("baseline engine");
    let baseline_construct = start.elapsed();
    eprintln!(
        "state-load[0-row baseline] rows=0 load={baseline_load:?} construct={baseline_construct:?} \
         (subtract construct from the 10k construct lines to isolate per-row work from the reqwest client build)"
    );
    drop(baseline_engine);
    let count = 10_000usize;
    let items: Vec<DownloadItem> = (0..count)
        .map(|i| {
            let mut row = capped_row(&dir, i as u64 + 1, DownloadStatus::Paused);
            row.referrer = Some(format!("https://example.com/page-{i}?token=tok{i}"));
            row
        })
        .collect();
    let state = PersistedState {
        items,
        ..Default::default()
    };
    // Primary variant: plaintext referrers written directly (see the
    // doc comment for what this does and does not measure).
    let plain_path = dir.join("state-plain.toml");
    fs::write(
        &plain_path,
        toml::to_string_pretty(&state).expect("serialize plaintext state"),
    )
    .expect("write plaintext state");
    let start = std::time::Instant::now();
    let (loaded, _notice, seal_seed) =
        PersistedState::load_from_with_notice_and_seal_seed(&plain_path);
    let load_elapsed = start.elapsed();
    assert_eq!(loaded.items.len(), count, "all synthetic rows must load");
    eprintln!(
        "state-load(plaintext referrers, no DPAPI RPC) rows={count} load={:?} rows/sec={:.0} seal_seed_entries={}",
        load_elapsed,
        count as f64 / load_elapsed.as_secs_f64(),
        seal_seed.len()
    );
    // Sealed variant, only when this machine really sealed (DPAPI/PC):
    // a `save_to` whose sealing failed drops the referrers silently, so
    // the file contents — not the Ok — decide whether timing is honest.
    let sealed_path = dir.join("state-sealed.toml");
    let mut engine_state = None;
    match state.save_to(&sealed_path) {
        Ok(()) => {
            let sealed_on_disk = fs::read_to_string(&sealed_path)
                .map(|text| text.contains("dpapi1:"))
                .unwrap_or(false);
            if sealed_on_disk {
                let start = std::time::Instant::now();
                let (loaded_sealed, _notice, seal_seed) =
                    PersistedState::load_from_with_notice_and_seal_seed(&sealed_path);
                let load_elapsed = start.elapsed();
                assert_eq!(loaded_sealed.items.len(), count);
                eprintln!(
                    "state-load(sealed distinct referrers, DPAPI unseal per blob) rows={count} load={:?} rows/sec={:.0} seal_seed_entries={}",
                    load_elapsed,
                    count as f64 / load_elapsed.as_secs_f64(),
                    seal_seed.len()
                );
                engine_state = Some(loaded_sealed);
            } else {
                eprintln!(
                    "state-load(sealed variant) SKIPPED: save_to produced no dpapi1: blobs on this machine (no DPAPI?); only the plaintext numbers above are valid"
                );
            }
        }
        Err(err) => {
            eprintln!("state-load(sealed variant) SKIPPED: save_to failed: {err}");
        }
    }
    let start = std::time::Instant::now();
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        engine_state.unwrap_or(loaded),
        dir.join("state.toml"),
    )
    .expect("engine");
    let construct_elapsed = start.elapsed();
    eprintln!(
        "state-load engine-construction rows={count} construct={:?} rows/sec={:.0}",
        construct_elapsed,
        count as f64 / construct_elapsed.as_secs_f64()
    );
    drop(engine);
    // Realistic-URL variant (R21): every row misses the sanitize fast
    // path (userinfo + mixed-case host + explicit :443 + fragment), so
    // construction pays full Url::parse per row; compare its construct
    // line with the canonical-URL primary variant's above.
    let realistic_items: Vec<DownloadItem> = (0..count)
        .map(|i| {
            let mut row = capped_row(&dir, i as u64 + 1, DownloadStatus::Paused);
            row.url = format!(
                "https://user:pass@EXAMPLE.com:443/files/real-{i}.bin?token=tok{i}#frag{i}"
            );
            row
        })
        .collect();
    let realistic_path = dir.join("state-realistic-urls.toml");
    fs::write(
        &realistic_path,
        toml::to_string_pretty(&PersistedState {
            items: realistic_items,
            ..Default::default()
        })
        .expect("serialize realistic state"),
    )
    .expect("write realistic state");
    let start = std::time::Instant::now();
    let (loaded_realistic, _notice, _seed) =
        PersistedState::load_from_with_notice_and_seal_seed(&realistic_path);
    let realistic_load = start.elapsed();
    assert_eq!(loaded_realistic.items.len(), count);
    let start = std::time::Instant::now();
    let realistic_engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        loaded_realistic,
        dir.join("state.toml"),
    )
    .expect("realistic engine");
    let realistic_construct = start.elapsed();
    assert!(
        realistic_engine
            .snapshot()
            .items
            .iter()
            .all(|item| !item.url.contains('@')
                && !item.url.contains('#')
                && !item.url.contains(":443")),
        "construction must sanitize every realistic URL"
    );
    eprintln!(
        "state-load(realistic URLs, sanitize fast-path miss {count}/{count}) rows={count} load={realistic_load:?} construct={realistic_construct:?} rows/sec(construct)={:.0}",
        count as f64 / realistic_construct.as_secs_f64()
    );
    drop(realistic_engine);
    let _ = fs::remove_dir_all(&dir);
}

/// Measurement harness (R17, Item 137): times
/// `add_downloads_batch_detailed` for 200 distinct URLs against a
/// 10_000-row queue; prints total time, per-add average, and the
/// created/error split so the PC reader can see which path dominated.
///
/// Variant A (as briefed): 9_900 `Completed` + 100 `Paused` at the default
/// 10_000-row intake cap — every add prunes the oldest `Completed` row to
/// make room, so the timing includes at-cap prune/evict work.
/// Variant B: 10_000 `Paused` with the test-only `item_cap` raised (the
/// `intake_cap_*` tests set it the same way), so neither pruning nor a
/// `QueueFull` refusal occurs — pure intake-into-history cost. (At the
/// default cap an all-`Paused` 10k queue would refuse every add, timing
/// only the refusal path, so it is not measured as-is).
/// Variant C (LG-R20-001): empty queue, download dir prefilled with 1000
/// files (the 200 batch names collide, 800 filler), batch 200 — exercises
/// the >= 32 disk snapshot (one `read_dir` per directory, then hash
/// lookups) that replaced per-candidate `exists()` probes.
///
/// Variant D (R21, Item 137): the same 200 adds as single
/// `add_download` calls (no batch map / reserved-name set), pricing the
/// per-add path the batch path avoids. Each sub-variant prints total +
/// per-add average + created/errors split:
/// D1 — empty queue, local temp dir (`test_config` download_dir).
/// D3 — 10_000-row queue (10_000 `Paused` via `capped_row`, `item_cap`
/// raised to 20_000 exactly like variant B, so neither prune-to-cap nor
/// `QueueFull` refusal is timed).
/// D2 SKIP in this harness: a test cannot create/provision an SMB share
/// as `download_dir`, so no D2 line is printed. Manual PC protocol: in a
/// throwaway checkout (never committed), point the download dir at an
/// SMB share (e.g. `\\localhost\<share>` on the PC gate), rerun D1's
/// loop as D2, record total/200, then discard the edit.
/// Gate (from the R21 hunt): only slice follow-up work if D2-D1 > ~10
/// ms/add or D3 > ~5 ms/add; below both, single-add intake is not the
/// bottleneck. Order note: D runs before C's 1000-file prefill so D1's
/// temp dir stays empty.
/// Run with: cargo test --release --lib measure_batch_intake_cost -- --ignored --nocapture
#[tokio::test]
#[ignore = "measurement harness; run with --ignored --nocapture"]
async fn measure_batch_intake_cost() {
    let dir = fresh_dir("batch_intake_measure");
    for (variant, (label, completed, paused, raise_cap)) in [
        (
            "A 9900 Completed + 100 Paused @ default cap (prunes oldest Completed per add)",
            9_900usize,
            100usize,
            false,
        ),
        (
            "B 10000 Paused, item_cap raised (no prune/refusal)",
            0usize,
            10_000usize,
            true,
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let preloaded = completed + paused;
        let mut items = Vec::with_capacity(preloaded);
        for i in 0..completed {
            items.push(capped_row(&dir, i as u64 + 1, DownloadStatus::Completed));
        }
        for i in 0..paused {
            items.push(capped_row(
                &dir,
                (completed + i) as u64 + 1,
                DownloadStatus::Paused,
            ));
        }
        let persisted = PersistedState {
            items,
            ..Default::default()
        };
        let engine = DownloadEngine::new(
            tokio::runtime::Handle::current(),
            &test_config(&dir),
            persisted,
            dir.join("state.toml"),
        )
        .expect("engine");
        if raise_cap {
            engine.state.lock().expect("state lock").item_cap = 20_000;
        }
        let requests: Vec<AddDownloadRequest> = (0..200)
            .map(|i| AddDownloadRequest {
                url: format!("http://127.0.0.1:1/intake-v{variant}-{i}.bin"),
                filename: Some(format!("intake-v{variant}-{i}.bin")),
                ..Default::default()
            })
            .collect();
        let start = std::time::Instant::now();
        let results = engine.add_downloads_batch_detailed(requests);
        let elapsed = start.elapsed();
        let created = results
            .iter()
            .filter(|(_, result)| matches!(result, Ok(AddOutcome::Created(_))))
            .count();
        let errors = results.iter().filter(|(_, result)| result.is_err()).count();
        eprintln!(
            "batch-intake[{label}] preloaded={preloaded} urls=200 total={:?} per-add avg={:?} created={created} errors={errors} snapshot_rows={}",
            elapsed,
            elapsed / 200,
            engine.snapshot().items.len()
        );
    }
    // Variant D (R21): single adds x200 via add_download (not batch).
    // Runs before Variant C's 1000-file prefill below so D1's temp dir
    // stays empty. D2 (SMB share) is SKIP here — see the doc comment for
    // the manual PC protocol and the D2-D1 / D3 gate thresholds.
    let run_single_adds = |engine: &Arc<DownloadEngine>, tag: &str| {
        let start = std::time::Instant::now();
        let mut created = 0usize;
        let mut errors = 0usize;
        for i in 0..200 {
            match engine.add_download(AddDownloadRequest {
                url: format!("http://127.0.0.1:1/single-{tag}-{i}.bin"),
                filename: Some(format!("single-{tag}-{i}.bin")),
                ..Default::default()
            }) {
                Ok(_) => created += 1,
                Err(_) => errors += 1,
            }
        }
        (start.elapsed(), created, errors)
    };
    // D1: empty queue, local temp dir.
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let (elapsed, created, errors) = run_single_adds(&engine, "d1");
    eprintln!(
        "batch-intake[D1 single adds, empty queue/local temp dir] preloaded=0 urls=200 total={elapsed:?} per-add avg={:?} created={created} errors={errors} snapshot_rows={}",
        elapsed / 200,
        engine.snapshot().items.len()
    );
    drop(engine);
    // D3: 10_000-row queue, item_cap raised like variant B (no prune/refusal).
    let items: Vec<DownloadItem> = (0..10_000)
        .map(|i| capped_row(&dir, i as u64 + 1, DownloadStatus::Paused))
        .collect();
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState {
            items,
            ..Default::default()
        },
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.state.lock().expect("state lock").item_cap = 20_000;
    let (elapsed, created, errors) = run_single_adds(&engine, "d3");
    eprintln!(
        "batch-intake[D3 single adds, 10000 Paused queue item_cap raised] preloaded=10000 urls=200 total={elapsed:?} per-add avg={:?} created={created} errors={errors} snapshot_rows={}",
        elapsed / 200,
        engine.snapshot().items.len()
    );
    drop(engine);
    // Variant C (LG-R20-001): 1000 prefilled files, batch 200 colliding names.
    for i in 0..1000 {
        let name = if i < 200 {
            format!("intake-c-{i}.bin")
        } else {
            format!("prefill-{i}.bin")
        };
        fs::write(dir.join(name), b"x").expect("prefill");
    }
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let requests: Vec<AddDownloadRequest> = (0..200)
        .map(|i| AddDownloadRequest {
            url: format!("http://127.0.0.1:1/intake-c-{i}.bin"),
            filename: Some(format!("intake-c-{i}.bin")),
            ..Default::default()
        })
        .collect();
    let start = std::time::Instant::now();
    let results = engine.add_downloads_batch_detailed(requests);
    let elapsed = start.elapsed();
    let created = results
        .iter()
        .filter(|(_, r)| matches!(r, Ok(AddOutcome::Created(_))))
        .count();
    let errors = results.iter().filter(|(_, r)| r.is_err()).count();
    eprintln!(
        "batch-intake[C 1000 prefilled files, batch 200 colliding] total={elapsed:?} per-add avg={:?} created={created} errors={errors} snapshot_rows={}",
        elapsed / 200,
        engine.snapshot().items.len()
    );
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn add_during_power_action_is_refused_without_a_row() {
    // AR-049: while a power action is firing (countdown claimed), a new
    // download is refused outright - no row, no started work. Once the
    // countdown clears, the same add goes through.
    let dir = fresh_dir("power_add_gate");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.power_firing.store(true, Ordering::SeqCst);
    let err = engine
        .add_download(AddDownloadRequest {
            url: "http://127.0.0.1:1/a.bin".to_string(),
            ..Default::default()
        })
        .expect_err("add must be refused while power fires");
    assert!(matches!(err, EngineError::PowerActionFiring), "{err:?}");
    assert!(engine.snapshot().items.is_empty(), "no row may be created");
    engine.power_firing.store(false, Ordering::SeqCst);
    let id = engine
        .add_download(AddDownloadRequest {
            url: "http://127.0.0.1:1/a.bin".to_string(),
            ..Default::default()
        })
        .expect("add after countdown cleared");
    assert!(engine.snapshot().items.iter().any(|i| i.id == id));
    let _ = fs::remove_dir_all(&dir);
}
#[tokio::test]
async fn invalid_expected_sha256_is_rejected_without_a_row() {
    // A supplied hash with no 64-hex token must not be silently dropped:
    // the add fails and no row is created, instead of downloading without
    // the requested verification. A valid token (any case, embedded in
    // text) is still accepted and stored normalized to lowercase.
    let dir = fresh_dir("invalid_expected_sha");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    for invalid in ["not-a-hash", "abcd", "", &"g".repeat(64)] {
        let err = engine
            .add_download(AddDownloadRequest {
                url: "http://127.0.0.1:1/a.bin".to_string(),
                expected_sha256: Some(invalid.to_string()),
                ..Default::default()
            })
            .expect_err("invalid expected hash must be refused");
        assert!(
            matches!(err, EngineError::InvalidExpectedSha256),
            "{invalid:?}: {err:?}"
        );
    }
    assert!(
        engine.snapshot().items.is_empty(),
        "no row may be created for a refused hash"
    );

    let id = engine
        .add_download(AddDownloadRequest {
            url: "http://127.0.0.1:1/a.bin".to_string(),
            expected_sha256: Some(format!("SHA-256: {}", "AB".repeat(32))),
            ..Default::default()
        })
        .expect("valid expected hash must be accepted");
    let snapshot = engine.snapshot();
    let row = snapshot
        .items
        .iter()
        .find(|item| item.id == id)
        .expect("created row");
    assert_eq!(row.expected_sha256, Some("ab".repeat(32)));
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invalid_proxy_keeps_the_app_reachable_but_blocks_downloads() {
    let dir = fresh_dir("proxy_invalid");
    let mut cfg = test_config(&dir);
    cfg.proxy_url = Some("http://".to_string());

    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("an invalid proxy must not exit before the UI starts");
    assert!(engine.proxy_config_error().is_some());

    let err = engine
        .add_download(AddDownloadRequest {
            url: "https://example.com/a.bin".to_string(),
            ..Default::default()
        })
        .expect_err("downloads must stay blocked while the proxy is invalid");
    assert!(matches!(err, EngineError::ProxyInvalid(_)), "{err:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn remote_zip_errors_are_redacted_before_they_reach_the_ui() {
    let dir = fresh_dir("remote_zip_redact");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let (_tx, cancel) = tokio::sync::watch::channel(());
    let err = engine
        .inspect_remote_zip(
            "http://user:pw@127.0.0.1:1/a.zip?token=SECRET",
            &HeaderMap::new(),
            &cancel,
        )
        .await
        .expect_err("no server listens on port 1");
    assert!(!err.contains("SECRET"), "{err}");
    assert!(!err.contains("user:pw"), "{err}");
    assert!(!err.contains("pw@"), "{err}");
    // The signed query value is masked, not embedded: proves redaction ran on the
    // reqwest error text (the client itself would print the raw URL).
    assert!(err.contains("token=***"), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn a_second_extract_is_refused_while_a_zip_job_is_in_flight() {
    // LG-R20-004: with the in-flight counter preset, extraction is refused
    // (Busy) instead of running concurrently into the same destination.
    let dir = fresh_dir("remote_zip_busy_gate");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.zip_jobs_in_flight.store(1, Ordering::SeqCst);
    let (_tx, cancel) = tokio::sync::watch::channel(());
    let err = engine
        .extract_remote_zip_entries(
            "http://127.0.0.1:1/a.zip",
            &HeaderMap::new(),
            &cancel,
            &[],
            None,
            None,
            dir.join("out"),
            dir.clone(),
        )
        .await
        .expect_err("in-flight ZIP job must refuse a second extraction");
    assert!(matches!(err, ZipExtractError::Busy), "{err:?}");
    let notice = err.main_notice(1).expect("busy message is user-visible");
    assert!(notice.contains("already running"), "{notice}");
    // The refusal must not touch the counter owned by the running job.
    assert_eq!(engine.zip_jobs_in_flight.load(Ordering::SeqCst), 1);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn scheme_less_proxy_is_normalized_before_the_client_is_built() {
    let dir = fresh_dir("proxy_scheme_less");
    let mut cfg = test_config(&dir);
    cfg.proxy_url = Some(" 127.0.0.1:8080 ".to_string());
    cfg.normalize();
    // LG-029: normalize_proxy_url stores the URL parser's canonical form
    // (trailing slash), not the raw candidate.
    assert_eq!(cfg.proxy_url.as_deref(), Some("http://127.0.0.1:8080/"));

    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("a normalizable proxy must not block startup");
    assert!(engine.proxy_config_error().is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn socks_proxy_is_rejected_instead_of_failing_every_transfer() {
    // reqwest is built without the `socks` feature: accepting a SOCKS URL here would build a
    // client that cannot connect at all, so it must be reported as a configuration error.
    let dir = fresh_dir("proxy_socks");
    let mut cfg = test_config(&dir);
    cfg.proxy_url = Some("socks5://127.0.0.1:1080".to_string());

    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("an unsupported proxy scheme must not exit before the UI starts");
    assert!(
        engine
            .proxy_config_error()
            .is_some_and(|message| message.contains("socks5")),
        "{:?}",
        engine.proxy_config_error()
    );

    assert!(
        engine
            .set_proxy(Some("socks5h://proxy.example:1080"))
            .is_err(),
        "set_proxy must refuse an unsupported scheme"
    );
    assert!(engine.proxy_config_error().is_some());

    // A later valid HTTP proxy clears the block.
    engine
        .set_proxy(Some("http://127.0.0.1:8080"))
        .expect("http proxy");
    assert!(engine.proxy_config_error().is_none());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn fixing_the_proxy_starts_the_parked_queue_immediately() {
    let dir = fresh_dir("proxy_unpark");
    let body = payload(2048);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), ""))];
        }
        vec![
            Step::Write(head_ok(body.len(), "")),
            // Keep the transfer active long enough to pause it mid-body.
            Step::Sleep(Duration::from_millis(400)),
            Step::Write(body.clone()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
    let mut rx = engine.subscribe();

    let id = add_url(&engine, &url);
    wait_within(&mut rx, id, |s| s.is_active(), 5)
        .await
        .expect("download active");
    engine.pause(id);
    wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
        .await
        .expect("download paused");

    // While the proxy is invalid, a resume requeues the row but must not start it.
    engine
        .set_proxy(Some("http://"))
        .expect_err("an invalid proxy must be rejected");
    engine.resume(id);
    let paused_task_done = engine.snapshot();
    assert!(matches!(
        paused_task_done
            .items
            .iter()
            .find(|i| i.id == id)
            .expect("item")
            .status,
        DownloadStatus::Queued
    ));
    assert_eq!(
        paused_task_done.active_count, 0,
        "nothing may start while the proxy is invalid"
    );

    // Correcting the proxy must start the parked row immediately, not after the 30 s tick.
    engine.set_proxy(None).expect("clear proxy");
    let done = wait_within(&mut rx, id, is_final, 5)
        .await
        .expect("parked download must start as soon as the proxy is fixed");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn remote_zip_headers_carry_same_origin_browser_context() {
    let dir = fresh_dir("rz_headers");
    let engine = engine_for(&dir, |_| {});
    engine
        .add_download(AddDownloadRequest {
            url: "https://example.com/a.zip".to_string(),
            referrer: Some("https://example.com/page?token=1".to_string()),
            user_agent: Some("LeanGet-Test/1".to_string()),
            cookies: Some("sid=1".to_string()),
            ..Default::default()
        })
        .expect("add");
    let item = engine.snapshot().items[0].clone();

    let headers = remote_zip_headers(&item, &item.url);
    assert_eq!(
        headers
            .get(reqwest::header::COOKIE)
            .and_then(|v| v.to_str().ok()),
        Some("sid=1")
    );
    assert_eq!(
        headers
            .get(reqwest::header::REFERER)
            .and_then(|v| v.to_str().ok()),
        Some("https://example.com/page?token=1")
    );
    assert_eq!(
        headers
            .get(reqwest::header::USER_AGENT)
            .and_then(|v| v.to_str().ok()),
        Some("LeanGet-Test/1")
    );

    let cross_origin = remote_zip_headers(&item, "https://cdn.example.net/a.zip");
    assert!(cross_origin.get(reqwest::header::COOKIE).is_none());
    assert_eq!(
        cross_origin
            .get(reqwest::header::REFERER)
            .and_then(|v| v.to_str().ok()),
        Some("https://example.com")
    );
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn invalid_header_values_are_dropped_at_ingestion() {
    let dir = fresh_dir("bad_headers");
    let engine = engine_for(&dir, |_| {});
    // Invalid referrer/user-agent values are dropped at ingestion. Cookies
    // are the documented exception: they must fail intake loudly
    // (`EngineError::InvalidCookies`, pinned by
    // `invalid_cookies_fail_intake_loudly`) instead of silently downloading
    // unauthenticated, so they are not part of the drop case here.
    let id = engine
        .add_download(AddDownloadRequest {
            url: "https://example.com/a.zip".to_string(),
            referrer: Some("https://example.com/p\r\nInjected: yes".to_string()),
            user_agent: Some("Bad\r\nInjected: yes".to_string()),
            ..Default::default()
        })
        .expect("add must not fail or panic on invalid header values");
    let item = engine
        .snapshot()
        .items
        .iter()
        .find(|item| item.id == id)
        .expect("item")
        .clone();
    assert!(item.user_agent.is_none(), "{:?}", item.user_agent);
    assert!(item.cookies.is_none());
    assert!(item.referrer.is_none(), "{:?}", item.referrer);

    let valid_id = engine
        .add_download(AddDownloadRequest {
            url: "https://example.com/b.zip".to_string(),
            user_agent: Some("LeanGet-Test/1".to_string()),
            cookies: Some("sid=1".to_string()),
            ..Default::default()
        })
        .expect("valid add");
    let valid = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == valid_id)
        .expect("valid item")
        .clone();
    assert_eq!(valid.user_agent.as_deref(), Some("LeanGet-Test/1"));
    assert_eq!(valid.cookies.as_deref(), Some("sid=1"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn eta_average_ignores_short_throughput_bursts() {
    // Steady 1 MB/s for a while, then one very bursty 50 ms sample at 10 MB/s.
    let mut avg = 0.0;
    for _ in 0..200 {
        avg = ema_step(avg, 1_000_000.0, 0.1, ETA_SPEED_TAU_SECS);
    }
    let before = avg;
    avg = ema_step(avg, 10_000_000.0, 0.05, ETA_SPEED_TAU_SECS);
    assert!(
        (avg - before) / before < 0.07,
        "burst moved the average too much: {avg}"
    );
}

#[test]
fn eta_average_is_independent_of_sampling_interval() {
    let (mut fine, mut coarse) = (1_000_000.0, 1_000_000.0);
    for _ in 0..100 {
        fine = ema_step(fine, 2_000_000.0, 0.1, ETA_SPEED_TAU_SECS);
    }
    for _ in 0..10 {
        coarse = ema_step(coarse, 2_000_000.0, 1.0, ETA_SPEED_TAU_SECS);
    }
    assert!((fine - coarse).abs() / fine < 1e-6);
}

#[test]
fn eta_average_seeds_from_first_sample_and_converges() {
    assert_eq!(ema_step(0.0, 500.0, 0.1, ETA_SPEED_TAU_SECS), 500.0);
    let mut avg = 100.0;
    for _ in 0..600 {
        avg = ema_step(avg, 1000.0, 0.1, ETA_SPEED_TAU_SECS);
    }
    assert!((avg - 1000.0).abs() < 1.0);
}

fn test_control() -> ActiveControl {
    ActiveControl {
        cancel_tx: watch::channel(StopReason::Running).0,
        live_bytes: Arc::new(AtomicU64::new(0)),
        last_sample_bytes: 0,
        last_sample_at: Instant::now(),
        smoothed_speed: 0.0,
        eta_speed: 0.0,
        eta_warm_secs: 0.0,
        eta_shown: None,
        eta_shown_at: None,
        resume_after_stop: false,
        delete_target_on_remove: false,
        segment_counters: Arc::new(Mutex::new(Vec::new())),
    }
}

#[test]
fn eta_counts_down_steadily_and_ignores_estimate_noise() {
    // 600 s remain and the true value falls 1 s per second, but every estimate is off by
    // +-250 s (alternating), as raw throughput noise would make it.
    let mut shown = eta_countdown_step(None, Some(600.0), 0.0);
    assert_eq!(shown, Some(600.0));
    let mut max_step_back = 0.0_f64;
    for tick in 0..60 {
        let truth = 600.0 - f64::from(tick + 1);
        let noisy = if tick % 2 == 0 {
            truth - 250.0
        } else {
            truth + 250.0
        };
        let next = eta_countdown_step(shown, Some(noisy), 1.0);
        let (prev, now) = (shown.unwrap_or(0.0), next.unwrap_or(0.0));
        // Counting down is 1 s per second; noise may add or remove only a few seconds.
        max_step_back = max_step_back.max((now - prev).abs());
        shown = next;
    }
    // Raw estimates swing by 500 s per second; the shown value may move only a few seconds.
    assert!(
        max_step_back < 30.0,
        "ETA jumped by {max_step_back} s in one second"
    );
    // After a minute the display must still sit near the real remaining time (540 s).
    let end = shown.unwrap_or(0.0);
    assert!((end - 540.0).abs() < 30.0, "ETA drifted to {end}");
}

#[test]
fn eta_converges_to_a_sustained_new_estimate() {
    let mut shown = Some(600.0);
    for _ in 0..180 {
        shown = eta_countdown_step(shown, Some(200.0), 1.0);
    }
    // True remaining time fell to 200 s, so the estimate stays at 200; shown must follow.
    assert!(shown.unwrap_or(f64::MAX) < 205.0);
}

#[test]
fn eta_keeps_counting_down_without_an_estimate_and_never_goes_negative() {
    let shown = eta_countdown_step(Some(10.0), None, 4.0);
    assert_eq!(shown, Some(6.0));
    assert_eq!(eta_countdown_step(Some(2.0), None, 5.0), Some(0.0));
}

#[test]
fn eta_is_hidden_during_warmup_then_seeded_and_zero_when_complete() {
    let now = Instant::now();
    let mut ctrl = test_control();
    ctrl.eta_warm_secs = 1.0;
    assert_eq!(stable_eta_secs(&mut ctrl, 1000, 100, 100, now), None);

    ctrl.eta_warm_secs = 3.5;
    assert_eq!(stable_eta_secs(&mut ctrl, 1000, 100, 100, now), Some(9));
    // No speed known yet: nothing to show on a fresh control, and completion still yields 0.
    let mut fresh = test_control();
    fresh.eta_warm_secs = 5.0;
    assert_eq!(stable_eta_secs(&mut fresh, 1000, 100, 0, now), None);
    assert_eq!(stable_eta_secs(&mut fresh, 1000, 1000, 0, now), Some(0));
    // Remaining bytes never display as 0s: a sub-second estimate ceils to 1.
    let mut almost = test_control();
    almost.eta_warm_secs = 5.0;
    assert_eq!(stable_eta_secs(&mut almost, 1000, 999, 100, now), Some(1));
}
use crate::config::*;
use crate::core::hash::compute_sha256_hex;
use crate::core::model::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[tokio::test]
async fn start_now_bypasses_max_concurrent_limit() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_startnow_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let payload = vec![0x5Au8; 64 * 1024];
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(payload)),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(60),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;

    let mut cfg = test_config(&dir);
    cfg.max_concurrent_downloads = 1;
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");
    let mut rx = engine.subscribe();

    let id1 = engine
        .add_download(AddDownloadRequest {
            url: url.clone(),
            filename: Some("first.bin".to_string()),
            ..Default::default()
        })
        .expect("add 1");
    let id2 = engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("second.bin".to_string()),
            // Deliberate same-URL fixture (LG-R13-005): the second row must exist queued.
            force_duplicate: true,
            ..Default::default()
        })
        .expect("add 2");

    let _ = wait_for_status(&mut rx, id1, |s| {
        matches!(s, DownloadStatus::Probing | DownloadStatus::Downloading)
    })
    .await;
    let snap_before = engine.snapshot();
    let item2_before = snap_before
        .items
        .iter()
        .find(|i| i.id == id2)
        .expect("item 2");
    assert!(matches!(item2_before.status, DownloadStatus::Queued));
    assert_eq!(snap_before.active_count, 1);

    engine.start_now(id2);

    let _ = wait_for_status(&mut rx, id2, |s| {
        matches!(
            s,
            DownloadStatus::Probing
                | DownloadStatus::Downloading
                | DownloadStatus::Finalizing
                | DownloadStatus::Completed
        )
    })
    .await;
    let snap_after = engine.snapshot();
    assert!(
        snap_after.active_count >= 2
            || matches!(
                snap_after
                    .items
                    .iter()
                    .find(|i| i.id == id2)
                    .expect("item 2")
                    .status,
                DownloadStatus::Downloading
                    | DownloadStatus::Finalizing
                    | DownloadStatus::Completed
            )
    );

    engine.cancel_remove(id1, false);
    engine.cancel_remove(id2, false);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// While the resume metadata is rewritten for a new URL, nothing may start the row: the task
// would read the old metadata and discard the partial data.
#[tokio::test]
async fn a_row_being_relinked_cannot_be_started_or_relinked_again() {
    let dir = fresh_dir("relink_guard");
    let engine = engine_for(&dir, |_| {});
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    engine.pause(id);
    wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
        .await
        .expect("paused");
    engine.state.lock().expect("state").relinking.insert(id);

    engine.resume(id);
    engine.start_now(id);
    assert!(engine.download_next(id));
    assert!(engine.state.lock().expect("state").active.is_empty());
    assert!(engine.update_url(id, url.clone()).is_err());

    engine.state.lock().expect("state").relinking.clear();
    engine.pause(id);
    engine.update_url(id, url).expect("relink");
    let state = engine.state.lock().expect("state");
    assert!(state.relinking.is_empty());
    assert!(
        state.active.contains_key(&id),
        "a relinked row starts again"
    );
    drop(state);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// If the `.meta` rewrite fails, the row must fall back to the old URL and stay paused:
// queueing it with a new URL would make the next start delete the valid partial data.
#[tokio::test]
async fn a_failed_relink_meta_write_restores_the_previous_url() {
    let dir = fresh_dir("relink_meta_fail");
    let engine = engine_for(&dir, |_| {});
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    engine.pause(id);
    wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
        .await
        .expect("paused");

    let (old_url, meta_path) = {
        let guard = engine.state.lock().expect("state");
        let item = guard.items.iter().find(|item| item.id == id).expect("item");
        (item.url.clone(), item.meta_path.clone())
    };
    let meta = PartMeta {
        url: old_url.clone(),
        etag: None,
        last_modified: None,
        total_bytes: Some(1024),
        supports_ranges: true,
        segments: Vec::new(),
        integrity: None,
    };
    assert!(save_part_meta(&meta_path, &meta), "seed resume metadata");

    // LG-R16-P2-1: the failed relink performs two URL-changing writes under
    // the state lock (initial rewrite + rollback) and each must bump
    // `ids_revision`, the batch-map staleness watermark.
    let revision_before = engine.state.lock().expect("state").ids_revision;
    engine.fail_meta_save.store(true, Ordering::SeqCst);
    let err = engine.update_url(id, "https://example.com/new.bin".to_string());
    assert!(matches!(err, Err(EngineError::Io(_))), "{err:?}");

    let guard = engine.state.lock().expect("state");
    let item = guard.items.iter().find(|item| item.id == id).expect("item");
    assert_eq!(item.url, old_url, "the row kept the unpersisted new URL");
    assert!(matches!(item.status, DownloadStatus::Paused));
    assert!(guard.relinking.is_empty(), "the row must not stay locked");
    assert_eq!(
        guard.ids_revision,
        revision_before.wrapping_add(2),
        "initial relink write and its rollback each bump ids_revision"
    );
    drop(guard);
    assert_eq!(
        load_part_meta(&meta_path).expect("meta").url,
        old_url,
        "the meta file must still match the restored row URL"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// Naming probes the disk outside the state lock; parallel adds must still never share a target.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn parallel_adds_of_one_name_get_distinct_targets() {
    let dir = fresh_dir("parallel_names");
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
    let workers: Vec<_> = (0..8)
        .map(|_| {
            let engine = Arc::clone(&engine);
            let url = url.clone();
            std::thread::spawn(move || {
                for _ in 0..8 {
                    engine
                        .add_download(AddDownloadRequest {
                            url: url.clone(),
                            filename: Some("same.bin".to_string()),
                            // Deliberate same-URL fixture (LG-R13-005): this test stresses
                            // filename reservation under parallel adds, not URL dedup.
                            force_duplicate: true,
                            ..Default::default()
                        })
                        .expect("add");
                }
            })
        })
        .collect();
    for worker in workers {
        worker.join().expect("worker");
    }

    let snap = engine.snapshot();
    let targets: std::collections::HashSet<String> = snap
        .items
        .iter()
        .map(|i| i.target_path.to_string_lossy().to_lowercase())
        .collect();
    let ids: std::collections::HashSet<DownloadId> = snap.items.iter().map(|i| i.id).collect();
    assert_eq!((snap.items.len(), targets.len(), ids.len()), (64, 64, 64));

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn queue_storm_respects_caps_and_never_resurrects_completed() {
    use std::collections::{HashMap, HashSet};

    fn is_final_status(status: &DownloadStatus) -> bool {
        matches!(
            status,
            DownloadStatus::Completed | DownloadStatus::Failed { .. }
        )
    }

    let dir = fresh_dir("queue_storm");
    let body = payload(4096);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            // No Accept-Ranges: every toy download stays on the single-stream path.
            return vec![Step::Write(head_ok(body.len(), ""))];
        }
        vec![
            Step::Write(head_ok(body.len(), "")),
            Step::Sleep(Duration::from_millis(30)),
            Step::Write(body.clone()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| {
        cfg.max_concurrent_downloads = 6;
        cfg.segments_per_download = 8;
    });
    let ids: Vec<DownloadId> = (0..200)
        .map(|i| {
            engine
                .add_download(AddDownloadRequest {
                    url: url.clone(),
                    filename: Some(format!("storm-{i:03}.bin")),
                    // Deliberate same-URL fixture (LG-R13-005): the storm stresses queue
                    // caps with one shared URL; URL dedup would collapse it to one row.
                    force_duplicate: true,
                    ..Default::default()
                })
                .expect("add")
        })
        .collect();
    assert_eq!(engine.snapshot().items.len(), 200);

    let mut canceled: HashSet<DownloadId> = HashSet::new();
    let mut terminal_seen: HashMap<DownloadId, DownloadStatus> = HashMap::new();

    let check = |snap: &EngineSnapshot,
                 canceled: &HashSet<DownloadId>,
                 terminal_seen: &mut HashMap<DownloadId, DownloadStatus>| {
        let active = snap.items.iter().filter(|i| i.status.is_active()).count();
        assert!(
            active <= 6,
            "more than 6 downloads active at once: {active}"
        );
        assert_eq!(
            snap.active_count, active,
            "active_count disagrees with the per-item statuses"
        );
        assert_eq!(
            snap.items.len(),
            200 - canceled.len(),
            "a removed row came back"
        );
        for item in snap.items.iter() {
            if terminal_seen
                .get(&item.id)
                .is_some_and(|previous| matches!(previous, DownloadStatus::Completed))
            {
                assert!(
                    matches!(item.status, DownloadStatus::Completed),
                    "completed download {:?} reverted to {:?}",
                    item.id,
                    item.status
                );
            }
            if is_final_status(&item.status) {
                terminal_seen.insert(item.id, item.status.clone());
            }
            if matches!(item.status, DownloadStatus::Completed) {
                assert_eq!(
                    item.total_bytes,
                    Some(item.downloaded_bytes),
                    "completed item {:?} reports {} of {:?} bytes",
                    item.id,
                    item.downloaded_bytes,
                    item.total_bytes
                );
            }
        }
    };

    // Deterministic xorshift so the storm is reproducible.
    let mut rng: u64 = 0x9E37_79B9_7F4A_7C15;
    let mut next_cancel = 0usize;
    let storm_deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < storm_deadline {
        let snap = engine.snapshot();
        check(&snap, &canceled, &mut terminal_seen);
        for _ in 0..4 {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            let id = ids[(rng as usize) % ids.len()];
            if canceled.contains(&id) {
                continue;
            }
            match rng % 5 {
                0 => engine.pause(id),
                1 => engine.resume(id),
                2 => {
                    engine.download_next(id);
                }
                _ => {}
            }
        }
        if canceled.len() < 20 && next_cancel < ids.len() {
            let id = ids[next_cancel];
            if !canceled.contains(&id) {
                engine.cancel_remove(id, false);
                canceled.insert(id);
            }
        }
        next_cancel += 1;
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    // Stop perturbing, requeue anything paused, and require a complete drain.
    engine.resume_all();
    let drain_deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let snap = engine.snapshot();
        check(&snap, &canceled, &mut terminal_seen);
        let outstanding = snap
            .items
            .iter()
            .filter(|item| !is_final_status(&item.status))
            .count();
        // `execute_download` persists the completed row before `run_download_task` removes
        // the task from `active` and increments the lifetime counter in the same critical
        // section. A drained snapshot can therefore still be one increment behind, so wait
        // for the task table as well before asserting on the completion stats.
        let tasks_running = engine
            .state
            .lock()
            .map(|guard| !guard.active.is_empty())
            .unwrap_or(true);
        if outstanding == 0 && snap.active_count == 0 && !tasks_running {
            break;
        }
        assert!(
            Instant::now() < drain_deadline,
            "the queue did not drain: {outstanding} items still running"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let final_snap = engine.snapshot();
    assert_eq!(final_snap.items.len(), 200 - canceled.len());
    assert!(
        final_snap
            .items
            .iter()
            .all(|item| matches!(item.status, DownloadStatus::Completed))
    );
    assert_eq!(final_snap.active_count, 0);
    let completed_rows = final_snap
        .items
        .iter()
        .filter(|item| matches!(item.status, DownloadStatus::Completed))
        .count();
    assert!(
        final_snap.stats.total_completed_count as usize >= completed_rows,
        "completion stats lost finished downloads: {} < {completed_rows}",
        final_snap.stats.total_completed_count
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// `wait_for_active_tasks` returning means the quit path observed no running work. A caller
// reading `snapshot()` right afterwards must not see the `Finalizing` value the task
// published before it wrote the final status.
#[tokio::test]
async fn wait_for_active_tasks_publishes_the_quiescent_state() {
    let dir = fresh_dir("wait_publishes");
    let target = dir.join("done.bin");
    let item = DownloadItem {
        id: DownloadId(1),
        url: "https://example.com/done.bin".to_string(),
        filename: "done.bin".to_string(),
        part_path: part_path_for(&target),
        meta_path: meta_path_for(&target),
        target_path: target,
        status: DownloadStatus::Finalizing,
        total_bytes: Some(1),
        downloaded_bytes: 1,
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
    };
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState {
            items: vec![item],
            ..Default::default()
        },
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.publish_snapshot();
    assert!(matches!(
        engine.snapshot().items[0].status,
        DownloadStatus::Finalizing
    ));

    if let Ok(mut guard) = engine.state.lock()
        && let Some(item) = Arc::make_mut(&mut guard.items).front_mut()
    {
        Arc::make_mut(item).status = DownloadStatus::Completed;
    }
    engine.wait_for_active_tasks(Duration::from_millis(200));
    assert!(
        matches!(engine.snapshot().items[0].status, DownloadStatus::Completed),
        "a stale Finalizing snapshot survived the wait"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn state_save_lock_prevents_older_snapshot_from_winning() {
    let dir = fresh_dir("state_save_lock");
    let engine = engine_for(&dir, |_| {});
    let path = dir.join("state.toml");
    let guard = engine
        .state_persister
        .test_save_lock()
        .lock()
        .expect("hold save lock");

    let worker = Arc::clone(&engine);
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    let handle = std::thread::spawn(move || {
        worker
            .state
            .lock()
            .expect("state")
            .stats
            .total_completed_count = 1;
        ready_tx.send(()).expect("signal");
        worker.persist_state();
    });

    ready_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("worker reached persist");
    engine
        .state
        .lock()
        .expect("state")
        .stats
        .total_completed_count = 2;
    drop(guard);
    handle.join().expect("worker");

    let loaded = PersistedState::load_from(&path);
    assert_eq!(loaded.stats.total_completed_count, 2);
    let _ = fs::remove_dir_all(&dir);
}

// LG-025: the quit path waits (bounded) for the state writer before the IPC pipe is
// released, so a detached worker cannot rename an older snapshot over a newer
// instance's state. While the save lock is wedged the wait must time out; after the
// release it must join the worker.
#[tokio::test]
async fn quit_wait_for_state_writer_is_bounded_and_then_joins() {
    let dir = fresh_dir("state_writer_quit_wait");
    let engine = engine_for(&dir, |_| {});
    let guard = engine
        .state_persister
        .test_save_lock()
        .lock()
        .expect("hold save lock");
    engine.request_persist_state();

    assert!(
        !engine.wait_for_state_writer(Duration::from_millis(150)),
        "wedged writer must time out instead of hanging quit"
    );
    drop(guard);
    assert!(
        engine.wait_for_state_writer(Duration::from_secs(5)),
        "released writer must join"
    );

    let _ = fs::remove_dir_all(&dir);
}

// LG-019: URL userinfo credentials live in a memory-only Authorization header; the
// persisted URL/referrer and the state file never carry them (or their base64 form).
#[tokio::test]
async fn url_userinfo_credentials_are_memory_only() {
    let dir = fresh_dir("userinfo_memory_only");
    let engine = engine_for(&dir, |_| {});
    let id = engine
        .add_download(AddDownloadRequest {
            url: "https://user:pass@127.0.0.1:1/secret.zip".to_string(),
            referrer: Some("https://user:pass@example.com/page".to_string()),
            ..Default::default()
        })
        .expect("add");

    let item = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == id)
        .expect("row")
        .clone();
    assert_eq!(item.url, "https://127.0.0.1:1/secret.zip");
    assert!(item.had_url_auth);
    assert_eq!(item.url_auth_header.as_deref(), Some("Basic dXNlcjpwYXNz"));
    assert_eq!(item.referrer.as_deref(), Some("https://example.com/page"));

    engine.flush_state().expect("flush");
    let saved = fs::read_to_string(dir.join("state.toml")).expect("state file");
    assert!(!saved.contains("user:pass"), "{saved}");
    assert!(!saved.contains("dXNlcjpwYXNz"), "{saved}");

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn startup_with_200_persisted_items_restores_paused_and_does_not_block() {
    let dir = fresh_dir("startup_200");
    let state_file = dir.join("state.toml");
    let mut items = Vec::new();
    for i in 0..200u64 {
        let name = format!("item-{i:03}.bin");
        let target = dir.join(&name);
        let status = match i % 4 {
            0 => DownloadStatus::Completed,
            1 => DownloadStatus::Downloading,
            2 => DownloadStatus::Probing,
            _ => DownloadStatus::Queued,
        };
        items.push(DownloadItem {
            id: DownloadId(i + 1),
            url: format!("https://example.com/{name}"),
            filename: name.clone(),
            part_path: part_path_for(&target),
            meta_path: meta_path_for(&target),
            target_path: target,
            status,
            total_bytes: Some(4096),
            downloaded_bytes: 1024,
            speed_bps: 1234,
            eta_secs: Some(7),
            supports_ranges: i % 2 == 0,
            etag: Some("\"v1\"".to_string()),
            last_modified: None,
            referrer: None,
            user_agent: Some("LeanGet-Test/1".to_string()),
            cookies: None,
            had_cookies: false,
            url_auth_header: None,
            had_url_auth: false,
            post_phase: None,
            post_started_unix: None,
            created_at_unix: i,
            segment_progress: vec![0.25, 0.5],
            // None of the target files exist; startup must not probe or block on them.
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
    }
    PersistedState {
        items,
        stats: PersistedStats {
            total_bytes_downloaded: 200 * 1024,
            total_completed_count: 50,
            peak_speed_bps: 1_000_000,
        },
        ..Default::default()
    }
    .save_to(&state_file)
    .expect("write 200-item state");

    let loaded = PersistedState::load_from(&state_file);
    assert_eq!(loaded.items.len(), 200);
    assert!(
        loaded.items.iter().all(|item| !matches!(
            item.status,
            DownloadStatus::Queued | DownloadStatus::Downloading | DownloadStatus::Probing
        )),
        "no download may be left in a transient state after a restart"
    );
    for item in &loaded.items {
        assert_eq!(item.speed_bps, 0, "stale speed must be cleared on load");
        assert_eq!(item.eta_secs, None, "stale ETA must be cleared on load");
    }
    assert!(
        loaded
            .items
            .iter()
            .filter(|item| matches!(item.status, DownloadStatus::Paused))
            .count()
            >= 100,
        "in-flight statuses must be restored as Paused"
    );

    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        loaded,
        state_file,
    )
    .expect("a 200-item state must not block startup");
    let snap = engine.snapshot();
    assert_eq!(snap.items.len(), 200);
    assert_eq!(
        snap.active_count, 0,
        "nothing may start before the user asks"
    );
    assert_eq!(snap.stats.total_completed_count, 50);
    // A missing final file is left untouched at startup; the duplicate guard ignores it.
    assert!(
        engine
            .find_existing_completed("https://example.com/item-000.bin")
            .is_none()
    );
    let next = engine
        .add_download(AddDownloadRequest {
            url: "https://127.0.0.1:1/next.bin".to_string(),
            ..Default::default()
        })
        .expect("add after restore");
    assert_eq!(
        next.0, 201,
        "ids must continue after the largest persisted id"
    );
    assert_eq!(engine.snapshot().items.len(), 201);
    engine.cancel_remove(next, false);

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn requested_state_persist_is_flushed_on_shutdown() {
    let dir = fresh_dir("state_flush");
    let engine = engine_for(&dir, |_| {});
    add_url(&engine, "https://example.com/flush-me.bin");
    engine.flush_state().expect("flush state");
    let loaded = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(loaded.items.len(), 1);
    assert_eq!(loaded.items[0].url, "https://example.com/flush-me.bin");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn site_rule_subfolder_keeps_components_and_rejects_escapes() {
    assert_eq!(
        site_rule_subfolder_path("Work/Invoices").as_deref(),
        Some(std::path::Path::new("Work/Invoices"))
    );
    assert_eq!(
        site_rule_subfolder_path("Work\\Invoices").as_deref(),
        Some(std::path::Path::new("Work/Invoices"))
    );
    assert!(site_rule_subfolder_path("..").is_none());
    assert!(site_rule_subfolder_path("A/../../B").is_none());
    assert!(site_rule_subfolder_path("C:\\Windows").is_none());
    assert_eq!(site_rule_subfolder_path(""), None);
}

#[tokio::test]
async fn auto_sha256_site_rule_and_duplicate_guard_work() {
    let dir = fresh_dir("site_rule_sha");
    let body = payload(2048);
    let tmp_hash_file = dir.join("hashref.bin");
    fs::write(&tmp_hash_file, &body).expect("seed");
    let want_sha = compute_sha256_hex(&tmp_hash_file).expect("hash");

    let (url, _log, server) = spawn_script_server(chunked_get_handler(body.len(), body)).await;
    let engine = engine_for(&dir, |cfg| {
        cfg.site_rules.push(SiteRule {
            domain: "127.0.0.1".into(),
            subfolder: Some("LocalHost".into()),
            max_connections: Some(2),
            show_mini: true,
        });
    });
    assert!(engine.matching_rule_shows_mini(&url));
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url: url.clone(),
            expected_sha256: Some(want_sha.clone()),
            ..Default::default()
        })
        .expect("add");
    let done = wait_for_item_within(
        &mut rx,
        id,
        |item| is_final(&item.status) && item.sha256_verified.is_some(),
        10,
    )
    .await
    .expect("final with sha result");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(done.sha256_verified, Some(true));
    assert!(done.target_path.to_string_lossy().contains("LocalHost"));
    assert!(engine.find_existing_completed(&url).is_some());
    assert!(engine.snapshot().stats.total_completed_count >= 1);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn duplicate_guard_uses_the_canonical_url_without_fragments() {
    // AIO P3-7: ingestion stores the canonical URL and the duplicate lookup compares the
    // same form, so a `#fragment` no longer hides an existing completed download.
    let dir = fresh_dir("canonical_duplicate");
    let (url, _log, server) = spawn_script_server(ranged_handler(payload(2048), "")).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();

    let id = add_url(&engine, &format!("{url}#section-2"));
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(
        done.url, url,
        "the stored URL must drop the fragment that is never sent on the wire"
    );
    assert!(
        engine.find_existing_completed(&url).is_some(),
        "a fragment-less lookup must find the completed row"
    );
    assert!(
        engine
            .find_existing_completed(&format!("{url}#another"))
            .is_some(),
        "a new fragment must not make the same resource look new"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R18-004 integration: the queued URL's host (`localhost`) matches no
// rule, but the probe's redirect target (`127.0.0.1`, port-stripped by
// `host_str`) matches a cap-1 rule — the transfer must run single-segment.
// Distinct loopback hostnames are what make origin/final distinguishable in
// the script-server harness (both servers bind 127.0.0.1).
#[tokio::test]
async fn redirect_target_rule_caps_segments_after_probe() {
    let dir = fresh_dir("r18_redirect_rule_cap");
    let body = payload(64 * 1024);
    let range_gets = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&range_gets);
    // ETag keeps this on the ranged path (LG-004: a validatorless fresh
    // download restarts single-stream, so no Range GET would ever be sent
    // and the segment cap could not be observed).
    let inner = ranged_handler(body.clone(), "ETag: \"v1\"\r\n");
    let (target_url, _target_log, target_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.range().is_some() {
                let _ = counter.fetch_add(1, Ordering::Relaxed);
            }
            inner(req)
        }))
        .await;

    let location = target_url.clone();
    let (source_url, _source_log, source_server) =
        spawn_script_server(Arc::new(move |_req| {
            vec![Step::Write(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes(),
            )]
        }))
        .await;
    let queued_url = source_url.clone(); // loopback original: LG-008 guard rejects public->private hops; the 127.0.0.1 rule cap must still govern after the probe

    let engine = engine_for(&dir, |cfg| {
        cfg.segments_per_download = 4;
        cfg.site_rules.push(SiteRule {
            domain: "127.0.0.1".into(),
            subfolder: None,
            max_connections: Some(1),
            show_mini: false,
        });
    });
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &queued_url);
    let done = wait_within(&mut rx, id, is_final, 10)
        .await
        .expect("redirect download final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);
    assert_eq!(
        range_gets.load(Ordering::Relaxed),
        1,
        "final-host rule cap 1 must govern the segment count after the probe"
    );

    source_server.abort();
    target_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-005: a second add of a URL that is still in flight (here Queued: the synchronous
// body never awaits, so spawned transfer tasks do not run) returns the existing row's id
// instead of silently downloading a second copy to `<name> (1)`. The fragment-only and
// host-case variants canonicalize to the same URL and dedup too.
#[tokio::test]
async fn inflight_double_add_returns_existing_id_without_a_second_row() {
    let dir = fresh_dir("url_dedup_inflight");
    let engine = engine_for(&dir, |_| {});
    let url = "https://example.com/a.bin";
    let id = add_url(&engine, url);
    // LG-R15-006: the first add reports Created; a double-add reports
    // AlreadyQueued(existing) instead of looking like a new download.
    let outcome = engine
        .add_download_detailed(AddDownloadRequest {
            url: url.to_string(),
            ..Default::default()
        })
        .expect("double add");
    assert_eq!(outcome, AddOutcome::AlreadyQueued(id));
    assert!(outcome.is_already_queued());
    assert_eq!(outcome.id(), id);
    assert_eq!(add_url(&engine, url), id, "exact double-add must dedup");
    assert_eq!(
        add_url(&engine, &format!("{url}#section-2")),
        id,
        "a fragment-only difference must dedup"
    );
    assert_eq!(
        add_url(&engine, "https://EXAMPLE.com/a.bin"),
        id,
        "host case must not make the same URL look new"
    );
    assert_eq!(
        engine.snapshot().items.len(),
        1,
        "no second row may be created"
    );
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-005: Paused still blocks. A restart restores in-flight rows as Paused, so leaving
// Paused out would reopen the double-download hole for every restored queue.
#[tokio::test]
async fn paused_existing_row_blocks_a_duplicate_add() {
    let dir = fresh_dir("url_dedup_paused");
    let engine = engine_for(&dir, |_| {});
    let url = "https://example.com/paused.bin";
    let id = add_url(&engine, url);
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.item_mut(id).expect("row").status = DownloadStatus::Paused;
    }
    assert_eq!(add_url(&engine, url), id);
    // LG-R15-006: a paused existing row also reports AlreadyQueued, so the UI
    // can say "already queued (paused)" instead of a silent clear.
    let outcome = engine
        .add_download_detailed(AddDownloadRequest {
            url: url.to_string(),
            ..Default::default()
        })
        .expect("paused double add");
    assert_eq!(outcome, AddOutcome::AlreadyQueued(id));
    assert_eq!(engine.snapshot().items.len(), 1);
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-005: deliberate re-download stays possible once the existing row is finished —
// Completed and Failed rows do not block a new add (existing semantics unchanged).
#[tokio::test]
async fn completed_existing_row_allows_a_new_download() {
    let dir = fresh_dir("url_dedup_completed");
    let engine = engine_for(&dir, |_| {});
    let url = "https://example.com/done.bin";
    let id = add_url(&engine, url);
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.item_mut(id).expect("row").status = DownloadStatus::Completed;
    }
    let again = add_url(&engine, url);
    assert_ne!(again, id, "a completed row must not absorb a re-download");
    assert_eq!(engine.snapshot().items.len(), 2);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn failed_existing_row_allows_a_new_download() {
    let dir = fresh_dir("url_dedup_failed");
    let engine = engine_for(&dir, |_| {});
    let url = "https://example.com/failed.bin";
    let id = add_url(&engine, url);
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.item_mut(id).expect("row").status = DownloadStatus::Failed {
            error: "boom".to_string(),
        };
    }
    let again = add_url(&engine, url);
    assert_ne!(again, id, "a failed row must not absorb a retry-by-readd");
    assert_eq!(engine.snapshot().items.len(), 2);
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-005: the query is part of the canonical URL, so signed URLs that differ only in
// their query stay distinct downloads while an identical query still dedups.
#[tokio::test]
async fn different_query_is_a_different_download() {
    let dir = fresh_dir("url_dedup_query");
    let engine = engine_for(&dir, |_| {});
    let id = add_url(&engine, "https://example.com/a.bin?token=one");
    assert_eq!(add_url(&engine, "https://example.com/a.bin?token=one"), id);
    let other = add_url(&engine, "https://example.com/a.bin?token=two");
    assert_ne!(other, id, "a different query must not dedup");
    assert_eq!(engine.snapshot().items.len(), 2);
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-005: `force_duplicate` is the deliberate-download escape hatch (the UI duplicate
// prompt's "Download again"); it bypasses the in-flight check even for a live row.
#[tokio::test]
async fn force_duplicate_bypasses_the_inflight_check() {
    let dir = fresh_dir("url_dedup_forced");
    let engine = engine_for(&dir, |_| {});
    let url = "https://example.com/forced.bin";
    let id = add_url(&engine, url);
    let forced = engine
        .add_download_detailed(AddDownloadRequest {
            url: url.to_string(),
            force_duplicate: true,
            ..Default::default()
        })
        .expect("forced add");
    assert!(
        matches!(forced, AddOutcome::Created(_)),
        "a forced add is a new row, never AlreadyQueued: {forced:?}"
    );
    let forced = forced.id();
    assert_ne!(forced, id);
    assert_eq!(engine.snapshot().items.len(), 2);
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-005: batch intake dedups within the batch too — each entry is checked against
// the rows committed by the entries before it, so only the first copy lands.
#[tokio::test]
async fn batch_add_dedups_within_the_batch() {
    let dir = fresh_dir("url_dedup_batch");
    let engine = engine_for(&dir, |_| {});
    let requests: Vec<AddDownloadRequest> = [
        "https://example.com/batch.bin",
        "https://example.com/batch.bin",
        "https://example.com/batch.bin#frag",
        "https://example.com/other.bin",
    ]
    .into_iter()
    .map(|url| AddDownloadRequest {
        url: url.to_string(),
        ..Default::default()
    })
    .collect();
    let results = engine.add_downloads_batch_detailed(requests);
    assert_eq!(results.len(), 4);
    assert!(
        results.iter().all(|(_, result)| result.is_ok()),
        "a deduped add is a success for its URL: {results:?}"
    );
    // LG-R15-006: per-URL outcomes split Created vs AlreadyQueued (1 created
    // for batch.bin + 2 absorbed + 1 created for other.bin).
    let created = results
        .iter()
        .filter(|(_, r)| matches!(r, Ok(AddOutcome::Created(_))))
        .count();
    let deduped = results
        .iter()
        .filter(|(_, r)| matches!(r, Ok(AddOutcome::AlreadyQueued(_))))
        .count();
    assert_eq!((created, deduped), (2, 2), "batch outcomes: {results:?}");
    let first_id = results[0].1.as_ref().expect("first batch.bin").id();
    assert!(
        matches!(results[1].1, Ok(AddOutcome::AlreadyQueued(id)) if id == first_id),
        "second batch.bin must absorb into the first row: {results:?}"
    );
    assert_eq!(
        engine.snapshot().items.len(),
        2,
        "the repeated URL must land once, plus the distinct one"
    );
    let _ = fs::remove_dir_all(&dir);
}

// LG-R16-P2-1: a relink rewrites a row's URL under the state lock without
// inserting/removing a row. It must still bump `ids_revision` (the batch
// map's staleness watermark), or a batch built before the relink would
// trust its stale miss for the new URL at commit and create a duplicate
// row. Interleaving is made deterministic by snapshotting the batch state
// before the relink and feeding it to `add_download_inner` afterwards;
// `max_concurrent = 0` keeps every row forever Queued/Paused so no task
// status churn races the assertions.
#[tokio::test]
async fn relink_during_batch_still_dedups_the_new_url() {
    let dir = fresh_dir("relink_batch_watermark");
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 0);
    let id = add_url(&engine, "https://example.com/old-link.bin");
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.active.remove(&id);
        guard.item_mut(id).expect("row").status = DownloadStatus::Paused;
    }
    let (mut batch, revision_before) = {
        let guard = engine.state.lock().expect("state lock");
        (BatchIntake::snapshot_for_test(&guard), guard.ids_revision)
    };

    engine
        .update_url(id, "https://example.com/new-link.bin".to_string())
        .expect("relink");
    {
        let guard = engine.state.lock().expect("state lock");
        assert_eq!(
            guard.ids_revision,
            revision_before.wrapping_add(1),
            "the relink URL rewrite bumps ids_revision exactly once"
        );
        let item = guard.items.iter().find(|item| item.id == id).expect("item");
        assert_eq!(item.url, "https://example.com/new-link.bin");
    }

    let outcome = engine
        .add_download_inner(
            AddDownloadRequest {
                url: "https://example.com/new-link.bin".to_string(),
                ..Default::default()
            },
            Some(&mut batch),
        )
        .expect("batch add of the relinked URL");
    assert_eq!(
        outcome,
        AddOutcome::AlreadyQueued(id),
        "the stale batch map must fall back to the state scan and dedup"
    );
    assert_eq!(engine.snapshot().items.len(), 1, "no duplicate row");
    let _ = fs::remove_dir_all(&dir);
}

// LG-R16-P2-2: a force-duplicated URL has two unfinished rows; the batch
// map keys the newest. When that mapped row leaves unfinished status (no
// `ids_revision` bump), the entry check must consult state on the
// invalidated hit so the second, still-unfinished row absorbs the add
// instead of the stale miss creating a third row at commit.
#[tokio::test]
async fn batch_entry_stale_hit_finds_the_second_unfinished_row() {
    let dir = fresh_dir("batch_entry_stale_hit");
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 0);
    let url = "https://example.com/twice.bin";
    let first = add_url(&engine, url);
    let second = engine
        .add_download_detailed(AddDownloadRequest {
            url: url.to_string(),
            force_duplicate: true,
            ..Default::default()
        })
        .expect("forced second row")
        .id();
    assert_ne!(first, second);
    let mut batch = {
        let guard = engine.state.lock().expect("state lock");
        BatchIntake::snapshot_for_test(&guard)
    };
    // The mapped (newest) row completes; status-only, no revision bump.
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.item_mut(second).expect("row").status = DownloadStatus::Completed;
    }

    let outcome = engine
        .add_download_inner(
            AddDownloadRequest {
                url: url.to_string(),
                ..Default::default()
            },
            Some(&mut batch),
        )
        .expect("batch add after mapped row completed");
    assert_eq!(
        outcome,
        AddOutcome::AlreadyQueued(first),
        "the still-unfinished first row must absorb the add"
    );
    assert_eq!(engine.snapshot().items.len(), 2, "no third row");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn snapshot_rows_are_copy_on_write_and_insert_bumps_the_membership_revision() {
    let dir = fresh_dir("snapshot_cow");
    let (url, _log, server) = spawn_script_server(ranged_handler(payload(2048), "")).await;
    let engine = engine_for(&dir, |_| {});

    let id_one = engine
        .add_download(AddDownloadRequest {
            url: url.clone(),
            filename: Some("one.bin".to_string()),
            ..Default::default()
        })
        .expect("add first");
    let snap_one = engine.snapshot();
    assert_eq!(snap_one.items.len(), 1);
    let revision_one = snap_one.ids_revision;

    let id_two = engine
        .add_download(AddDownloadRequest {
            url: url.clone(),
            filename: Some("two.bin".to_string()),
            // Deliberate same-URL fixture (LG-R13-005): COW revision needs a second row.
            force_duplicate: true,
            ..Default::default()
        })
        .expect("add second");
    let snap_two = engine.snapshot();

    assert_eq!(snap_two.items.len(), 2);
    assert_eq!(snap_two.ids_revision, revision_one.wrapping_add(1));
    assert!(snap_two.items.iter().any(|i| i.id == id_two));
    // The previously published snapshot is a point-in-time view: `Arc::make_mut` must have
    // cloned the rows instead of mutating the list the old snapshot still shares.
    assert_eq!(
        snap_one.items.len(),
        1,
        "a published snapshot was mutated through COW"
    );
    assert_eq!(snap_one.items[0].id, id_one);
    assert_eq!(snap_one.ids_revision, revision_one);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn status_transitions_do_not_bump_the_membership_revision() {
    let dir = fresh_dir("revision_status");
    let body = payload(2048);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), ""))];
        }
        vec![
            Step::Write(head_ok(body.len(), "")),
            Step::Sleep(Duration::from_millis(400)),
            Step::Write(body.clone()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    wait_within(&mut rx, id, |s| s.is_active(), 5)
        .await
        .expect("download active");
    let revision = engine.snapshot().ids_revision;

    engine.pause(id);
    wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Paused), 5)
        .await
        .expect("download paused");

    assert_eq!(
        engine.snapshot().ids_revision,
        revision,
        "a status-only change must not look like a membership change"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn content_revision_bumps_on_status_and_filename_changes_not_on_progress_syncs() {
    let dir = fresh_dir("content_revision");
    let row_one = capped_row(&dir, 1, DownloadStatus::Paused);
    let row_two = capped_row(&dir, 2, DownloadStatus::Paused);
    let id_one = row_one.id;
    let id_two = row_two.id;
    let persisted = PersistedState {
        items: vec![row_one, row_two],
        ..Default::default()
    };
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        persisted,
        dir.join("state.toml"),
    )
    .expect("engine");
    let content =
        |engine: &Arc<DownloadEngine>| engine.state.lock().expect("state lock").content_revision;
    let ids = |engine: &Arc<DownloadEngine>| engine.state.lock().expect("state lock").ids_revision;

    let baseline = content(&engine);
    assert_eq!(ids(&engine), 0, "fresh engine starts at ids_revision 0");

    // Queue-API status transition on an inactive row (setup puts it in Queued
    // directly, the way the existing revision tests stage rows under the lock).
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.item_mut(id_two).expect("row two").status = DownloadStatus::Queued;
    }
    engine.pause(id_two);
    assert_ne!(
        content(&engine),
        baseline,
        "pause must bump content_revision"
    );
    assert_eq!(
        ids(&engine),
        0,
        "a status-only change must not bump ids_revision"
    );
    let after_pause = content(&engine);

    // resume() bumps again (schedule activation to Probing may bump further).
    engine.resume(id_two);
    assert_ne!(
        content(&engine),
        after_pause,
        "resume must bump content_revision"
    );
    assert_eq!(ids(&engine), 0);
    let after_resume = content(&engine);

    // Filename rename through the sync funnel (the path task-start and claim renames take).
    let mut renamed = {
        let guard = engine.state.lock().expect("state lock");
        (**guard
            .items
            .iter()
            .find(|i| i.id == id_two)
            .expect("row two"))
        .clone()
    };
    renamed.filename = "renamed.bin".to_string();
    renamed.target_path = dir.join("renamed.bin");
    engine.sync_item_metadata(&renamed);
    assert_ne!(
        content(&engine),
        after_resume,
        "a filename rename must bump content_revision"
    );
    assert_eq!(
        engine.snapshot().content_revision,
        content(&engine),
        "the published snapshot carries the same content_revision"
    );

    // A progress-only sync (status and filename unchanged) must NOT bump, or
    // the UI row-index cache could never hit during an active download.
    let before_noop = content(&engine);
    engine.sync_item_metadata(&renamed);
    assert_eq!(
        content(&engine),
        before_noop,
        "an unchanged sync must not bump content_revision"
    );

    // Complete and fail transitions through the same funnel bump each time.
    renamed.status = DownloadStatus::Completed;
    engine.sync_item_metadata(&renamed);
    assert_ne!(content(&engine), before_noop, "complete must bump");
    let after_complete = content(&engine);
    renamed.status = DownloadStatus::Failed {
        error: "boom".to_string(),
    };
    engine.sync_item_metadata(&renamed);
    assert_ne!(content(&engine), after_complete, "fail must bump");
    assert_eq!(
        ids(&engine),
        0,
        "status/filename syncs never touch membership"
    );

    // Removal bumps both revisions.
    let before_remove = content(&engine);
    engine.cancel_remove(id_one, false);
    assert_eq!(ids(&engine), 1, "removal bumps ids_revision");
    assert_ne!(
        content(&engine),
        before_remove,
        "removal bumps content_revision"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn clear_completed_removes_only_completed_rows_and_bumps_the_revision_once() {
    let dir = fresh_dir("clear_completed_revision");
    let body = payload(2048);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), ""))];
        }
        vec![
            Step::Write(head_ok(body.len(), "")),
            Step::Sleep(Duration::from_millis(500)),
            Step::Write(body.clone()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
    let mut rx = engine.subscribe();

    // The first download sleeps in its body; the second stays queued behind the limit and is
    // paused, so it is not terminal and must survive `clear_completed`.
    let done_id = add_url(&engine, &url);
    wait_within(&mut rx, done_id, |s| s.is_active(), 5)
        .await
        .expect("first active");
    // Deliberate same-URL fixture (LG-R13-005): the held row must exist beside the active one.
    let held_id = engine
        .add_download(AddDownloadRequest {
            url: url.clone(),
            force_duplicate: true,
            ..Default::default()
        })
        .expect("add held");
    engine.pause(held_id);
    let done = wait_within(&mut rx, done_id, is_final, 5)
        .await
        .expect("first final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );

    let before = engine.snapshot();
    assert!(before.has_completed);
    assert_eq!(before.items.len(), 2);
    let revision = before.ids_revision;

    engine.clear_completed();
    let after = engine.snapshot();
    assert_eq!(
        after.items.len(),
        1,
        "only the completed row may be removed"
    );
    assert_eq!(after.items[0].id, held_id);
    assert!(!after.has_completed);
    assert_eq!(after.ids_revision, revision.wrapping_add(1));

    // Nothing left to clear: a second call is a no-op, not another revision bump.
    engine.clear_completed();
    assert_eq!(engine.snapshot().ids_revision, revision.wrapping_add(1));

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn snapshot_reports_max_active_eta_and_ignores_inactive_rows() {
    let dir = fresh_dir("snapshot_active_eta");
    let engine = engine_for(&dir, |_| {});
    // Spawned transfer tasks do not run before this synchronous test body finishes (it
    // has no awaits), so the statuses/ETAs set under the lock are what build_snapshot sees.
    let first = add_url(&engine, "https://example.com/first.bin");
    let second = add_url(&engine, "https://example.com/second.bin");
    let paused = add_url(&engine, "https://example.com/paused.bin");
    let completed = add_url(&engine, "https://example.com/completed.bin");
    {
        let mut guard = engine.state.lock().expect("state lock");
        {
            let row = guard.item_mut(first).expect("first row");
            row.status = DownloadStatus::Downloading;
            row.eta_secs = Some(30);
        }
        {
            let row = guard.item_mut(second).expect("second row");
            row.status = DownloadStatus::Downloading;
            row.eta_secs = Some(90);
        }
        {
            let row = guard.item_mut(paused).expect("paused row");
            row.status = DownloadStatus::Paused;
            row.eta_secs = Some(900);
        }
        {
            let row = guard.item_mut(completed).expect("completed row");
            row.status = DownloadStatus::Completed;
            row.eta_secs = Some(500);
        }
        assert_eq!(build_snapshot(&guard, 0).active_eta_max, Some(90));

        // An active row without an ETA makes the aggregate unknown (not
        // the max of the rest); inactive ETAs are ignored.
        guard.item_mut(second).expect("second row").eta_secs = None;
        assert_eq!(build_snapshot(&guard, 0).active_eta_max, None);

        // Mixed finalizing (stored ETA 0) + unknown downloading row must
        // not collapse to "ETA 0s" either.
        guard.item_mut(first).expect("first row").status = DownloadStatus::Finalizing;
        guard.item_mut(first).expect("first row").eta_secs = Some(0);
        assert_eq!(build_snapshot(&guard, 0).active_eta_max, None);
        guard.item_mut(first).expect("first row").status = DownloadStatus::Downloading;
        guard.item_mut(first).expect("first row").eta_secs = Some(30);

        guard.item_mut(first).expect("first row").eta_secs = None;
        assert_eq!(build_snapshot(&guard, 0).active_eta_max, None);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn sample_active_progress_updates_every_active_row_in_one_pass() {
    let dir = fresh_dir("sample_single_pass");
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 1);
    // Rows only: with one concurrency slot and no awaited task, only `first` is auto-started
    // and the spawned transfer tasks never get polled before the synchronous sample below.
    let first = add_url(&engine, "https://example.com/first.bin");
    let second = add_url(&engine, "https://example.com/second.bin");
    let idle = add_url(&engine, "https://example.com/idle.bin");
    let finalizing = add_url(&engine, "https://example.com/finalizing.bin");

    {
        let mut guard = engine.state.lock().expect("state lock");
        for id in [first, second] {
            let mut ctrl = test_control();
            ctrl.live_bytes = Arc::new(AtomicU64::new(4_096));
            ctrl.last_sample_bytes = 0;
            ctrl.last_sample_at = Instant::now() - Duration::from_secs(1);
            // Segment fractions are computed into the row buffer in the
            // apply pass: first -> 0.5 and (zero length) 1.0, second -> 0.25.
            ctrl.segment_counters = Arc::new(Mutex::new(if id == first {
                vec![
                    (Arc::new(AtomicU64::new(50)), Arc::new(AtomicU64::new(100))),
                    (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0))),
                ]
            } else {
                vec![(Arc::new(AtomicU64::new(25)), Arc::new(AtomicU64::new(100)))]
            }));
            guard.active.insert(id, ctrl);
        }
        // An active Finalizing row with sentinel values: the sample must
        // leave downloaded/speed/segment_progress untouched (0.123 differs
        // from the 0.99 its counters would produce) and out of the total.
        let mut fin_ctrl = test_control();
        fin_ctrl.live_bytes = Arc::new(AtomicU64::new(4_096));
        fin_ctrl.last_sample_bytes = 0;
        fin_ctrl.last_sample_at = Instant::now() - Duration::from_secs(1);
        fin_ctrl.segment_counters = Arc::new(Mutex::new(vec![(
            Arc::new(AtomicU64::new(99)),
            Arc::new(AtomicU64::new(100)),
        )]));
        guard.active.insert(finalizing, fin_ctrl);
        let fin_row = guard
            .item_mut(finalizing)
            .expect("finalizing row must exist");
        fin_row.status = DownloadStatus::Finalizing;
        fin_row.downloaded_bytes = 555;
        fin_row.speed_bps = 12_345;
        fin_row.segment_progress = vec![0.123];
    }

    assert!(engine.sample_active_progress());

    let guard = engine.state.lock().expect("state lock");
    for id in [first, second] {
        let item = guard.items.iter().find(|i| i.id == id).expect("active row");
        assert_eq!(
            item.downloaded_bytes, 4_096,
            "active row {id:?} was skipped by the single pass"
        );
        assert!(item.speed_bps > 0, "active row {id:?} kept a zero speed");
    }
    let idle_row = guard.items.iter().find(|i| i.id == idle).expect("idle row");
    assert_eq!(
        idle_row.downloaded_bytes, 0,
        "a row without an active control must stay untouched"
    );
    // Segment fractions landed in the rows' own buffers with the old values.
    let first_row = guard
        .items
        .iter()
        .find(|i| i.id == first)
        .expect("active row");
    assert_eq!(first_row.segment_progress, vec![0.5, 1.0]);
    let second_row = guard
        .items
        .iter()
        .find(|i| i.id == second)
        .expect("active row");
    assert_eq!(second_row.segment_progress, vec![0.25]);
    // The Finalizing row kept every sentinel value...
    let fin_row = guard
        .items
        .iter()
        .find(|i| i.id == finalizing)
        .expect("finalizing row");
    assert_eq!(fin_row.downloaded_bytes, 555);
    assert_eq!(fin_row.speed_bps, 12_345);
    assert_eq!(fin_row.segment_progress, vec![0.123]);
    // ...and its would-be speed is not in the tick total (peak was 0 before).
    let applied_speed: u64 = guard
        .items
        .iter()
        .filter(|i| i.id == first || i.id == second)
        .map(|i| i.speed_bps)
        .sum();
    assert_eq!(guard.stats.peak_speed_bps, applied_speed);
    drop(guard);

    // Second tick through the reused scratch map: `first` advances again,
    // while the retired `second` (sentinel value set by hand) is not touched.
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.active.remove(&second);
        guard
            .item_mut(second)
            .expect("retired row")
            .downloaded_bytes = 777;
        let ctrl = guard.active.get_mut(&first).expect("first control");
        ctrl.live_bytes.store(8_192, Ordering::Relaxed);
        ctrl.last_sample_bytes = 0;
        ctrl.last_sample_at = Instant::now() - Duration::from_secs(1);
    }
    assert!(engine.sample_active_progress());
    let guard = engine.state.lock().expect("state lock");
    let first_row = guard
        .items
        .iter()
        .find(|i| i.id == first)
        .expect("first row");
    assert_eq!(first_row.downloaded_bytes, 8_192);
    // The reused buffer is rewritten (clear+extend), not appended to.
    assert_eq!(first_row.segment_progress, vec![0.5, 1.0]);
    let second_row = guard
        .items
        .iter()
        .find(|i| i.id == second)
        .expect("retired row");
    assert_eq!(
        second_row.downloaded_bytes, 777,
        "a retired row must not receive a stale scratch update"
    );
}

// P3-4: removing a row that still had a crash-left claim marker must not leave it behind.
// The marker must be the row's own (magic + id + name): an empty/foreign file
// at the marker name proves nothing and is kept (see the sibling test below).
#[tokio::test]
async fn cancel_remove_deletes_a_leftover_claim_marker() {
    let dir = fresh_dir("cancel_claim_marker");
    let target = dir.join("claimed.bin");
    let marker = DownloadEngine::claim_marker_for(&target);
    fs::write(&target, b"").expect("placeholder");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState {
            items: vec![DownloadItem {
                id: DownloadId(1),
                url: "https://example.com/claimed.bin".to_string(),
                filename: "claimed.bin".to_string(),
                target_path: target.clone(),
                part_path: dir.join("claimed.bin.leanget.part"),
                meta_path: dir.join("claimed.bin.leanget.meta"),
                status: DownloadStatus::Completed,
                total_bytes: Some(0),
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
            }],
            ..Default::default()
        },
        dir.join("state.toml"),
    )
    .expect("engine");
    let row = engine.snapshot().items[0].clone();
    fs::write(&marker, DownloadEngine::claim_marker_body(&row, None)).expect("own marker");

    engine.cancel_remove(DownloadId(1), false);
    for _ in 0..100 {
        if !marker.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        !marker.exists(),
        "the claim marker must be swept with the row"
    );
    assert!(
        target.exists(),
        "delete_completed_file=false must keep the target"
    );
    let _ = fs::remove_dir_all(&dir);
}

fn capped_row(dir: &Path, id: u64, status: DownloadStatus) -> DownloadItem {
    DownloadItem {
        id: DownloadId(id),
        url: format!("https://example.com/capped-{id}.bin"),
        filename: format!("capped-{id}.bin"),
        target_path: dir.join(format!("capped-{id}.bin")),
        part_path: dir.join(format!("capped-{id}.bin.leanget.part")),
        meta_path: dir.join(format!("capped-{id}.bin.leanget.meta")),
        status,
        total_bytes: Some(1),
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
    }
}

// A foreign file at the claim-marker name (no LeanGet magic naming this row)
// must survive cancel_remove, while the row's own part/meta are still swept.
#[tokio::test]
async fn cancel_remove_keeps_a_foreign_claim_marker() {
    let dir = fresh_dir("cancel_foreign_marker");
    let row = capped_row(&dir, 1, DownloadStatus::Completed);
    let marker = DownloadEngine::claim_marker_for(&row.target_path);
    fs::write(&row.part_path, b"part").expect("part");
    fs::write(&row.meta_path, b"meta").expect("meta");
    fs::write(&marker, b"user file, not a marker").expect("foreign marker");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState {
            items: vec![row],
            ..Default::default()
        },
        dir.join("state.toml"),
    )
    .expect("engine");

    engine.cancel_remove(DownloadId(1), false);
    for _ in 0..200 {
        if engine.deletion_jobs_in_flight.load(Ordering::SeqCst) == 0 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        engine.deletion_jobs_in_flight.load(Ordering::SeqCst),
        0,
        "deletion jobs must drain"
    );
    assert!(
        !dir.join("capped-1.bin.leanget.part").exists(),
        "own part swept"
    );
    assert_eq!(
        fs::read(&marker).expect("foreign marker kept"),
        b"user file, not a marker"
    );
    let _ = fs::remove_dir_all(&dir);
}

// A persisted row must never (re)acquire a credential at engine start: a
// hand-planted state URL with userinfo (or a planted header value) is
// scrubbed and dropped, keeping only `had_url_auth`.
#[tokio::test]
async fn persisted_userinfo_does_not_resurrect_a_credential() {
    let dir = fresh_dir("persisted_userinfo");
    let mut row = capped_row(&dir, 1, DownloadStatus::Paused);
    row.url = "https://user:pass@example.com/capped-1.bin".to_string();
    row.url_auth_header = Some("Basic cGxhbnRlZA==".to_string());
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState {
            items: vec![row],
            ..Default::default()
        },
        dir.join("state.toml"),
    )
    .expect("engine");

    let item = engine.snapshot().items[0].clone();
    assert_eq!(item.url, "https://example.com/capped-1.bin");
    assert_eq!(item.url_auth_header, None, "no credential from state");
    assert!(item.had_url_auth, "only the had-credentials fact survives");
    let _ = fs::remove_dir_all(&dir);
}

// Pause/pause-all must not overwrite a latched CancelRemove or
// CancelPostProcessing on an active control.
#[tokio::test]
async fn pause_does_not_overwrite_a_latched_cancel() {
    let dir = fresh_dir("pause_latch");
    let engine = engine_for(&dir, |_| {});
    let id = DownloadId(7);
    let rx = {
        let mut guard = engine.state.lock().expect("state lock");
        let (rx, _live) = DownloadEngine::register_task(&mut guard, id, 0);
        rx
    };
    engine.cancel_remove(id, true);
    assert_eq!(*rx.borrow(), StopReason::CancelRemove);
    engine.pause_all();
    assert_eq!(
        *rx.borrow(),
        StopReason::CancelRemove,
        "pause_all must keep the removal latch"
    );
    {
        let mut guard = engine.state.lock().expect("state lock");
        let ctrl = guard.active.get_mut(&id).expect("ctrl");
        let _ = ctrl
            .cancel_tx
            .send_replace(StopReason::CancelPostProcessing);
    }
    engine.pause(id);
    assert_eq!(
        *rx.borrow(),
        StopReason::CancelPostProcessing,
        "pause must keep the post-processing cancel latch"
    );
    let _ = fs::remove_dir_all(&dir);
}

// A poisoned proxy-error lock must not make set_proxy report success while
// the stale error stays in force.
#[tokio::test]
async fn set_proxy_recovers_a_poisoned_error_lock() {
    let dir = fresh_dir("proxy_poison");
    let engine = engine_for(&dir, |_| {});
    {
        let engine = Arc::clone(&engine);
        let _ = std::thread::spawn(move || {
            let mut guard = engine.proxy_error.write().expect("write lock");
            *guard = Some("stale proxy error".to_string());
            panic!("poison the proxy error lock");
        })
        .join();
    }
    assert!(engine.proxy_config_error().is_some());
    engine.set_proxy(None).expect("set proxy");
    assert_eq!(
        engine.proxy_config_error(),
        None,
        "the cleared error must actually be stored"
    );
    let _ = fs::remove_dir_all(&dir);
}

// Re-adding an unfinished URL with a requested hash and fresh cookies merges
// them into the absorbed row instead of silently dropping both.
#[tokio::test]
async fn absorbed_readd_merges_hash_and_cookies() {
    let dir = fresh_dir("absorbed_merge");
    let engine = engine_for(&dir, |cfg| cfg.max_concurrent_downloads = 0);
    let url = "https://example.com/merge.bin";
    let id = add_url(&engine, url);
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.active.remove(&id);
        guard.item_mut(id).expect("row").status = DownloadStatus::Paused;
    }
    let hash = "a".repeat(64);
    let outcome = engine
        .add_download_detailed(AddDownloadRequest {
            url: url.to_string(),
            cookies: Some("sid=fresh".to_string()),
            expected_sha256: Some(hash.clone()),
            ..Default::default()
        })
        .expect("re-add");
    assert_eq!(outcome, AddOutcome::AlreadyQueued(id));
    let row = engine.snapshot().items[0].clone();
    assert_eq!(row.expected_sha256.as_deref(), Some(hash.as_str()));
    assert_eq!(row.cookies.as_deref(), Some("sid=fresh"));
    assert!(row.had_cookies);
    let _ = fs::remove_dir_all(&dir);
}

// A batch add refused at the cap must release its reserved name, so a later
// batch item for the same filename is not deduped around a phantom.
#[tokio::test]
async fn refused_batch_add_releases_its_reserved_name() {
    let dir = fresh_dir("batch_reserved_release");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState {
            items: vec![capped_row(&dir, 1, DownloadStatus::Paused)],
            ..Default::default()
        },
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.state.lock().expect("state lock").item_cap = 1;
    let mut batch = {
        let guard = engine.state.lock().expect("state lock");
        BatchIntake::snapshot_for_test(&guard)
    };
    let refused = engine.add_download_inner(
        AddDownloadRequest {
            url: "https://example.com/refused.bin".to_string(),
            filename: Some("refused.bin".to_string()),
            ..Default::default()
        },
        Some(&mut batch),
    );
    assert!(
        matches!(refused, Err(EngineError::QueueFull(1))),
        "{refused:?}"
    );
    // Capacity frees up; the same batch must now hand out the plain name.
    engine.state.lock().expect("state lock").item_cap = 10;
    let outcome = engine
        .add_download_inner(
            AddDownloadRequest {
                url: "https://example.com/other.bin".to_string(),
                filename: Some("refused.bin".to_string()),
                ..Default::default()
            },
            Some(&mut batch),
        )
        .expect("second batch add");
    let row = engine
        .snapshot()
        .items
        .iter()
        .find(|item| item.id == outcome.id())
        .expect("created row")
        .clone();
    assert_eq!(
        row.filename, "refused.bin",
        "no phantom reservation may shift the name"
    );
    let _ = fs::remove_dir_all(&dir);
}

// LG-001: intake must enforce the state-row cap, not only the loader. Oldest
// terminal rows are pruned to make room and the capped queue round-trips.
#[tokio::test]
async fn intake_prunes_oldest_terminal_rows_at_the_state_cap() {
    let dir = fresh_dir("intake_cap_prune");
    let persisted = PersistedState {
        items: vec![
            capped_row(&dir, 1, DownloadStatus::Completed),
            capped_row(&dir, 2, DownloadStatus::Completed),
        ],
        ..Default::default()
    };
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        persisted,
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.state.lock().expect("state lock").item_cap = 2;

    let id = engine
        .add_download(AddDownloadRequest {
            url: "http://127.0.0.1:1/new.bin".to_string(),
            ..Default::default()
        })
        .expect("add at cap prunes an oldest terminal row");
    let snap = engine.snapshot();
    assert_eq!(snap.items.len(), 2, "cap must hold: {:?}", snap.items.len());
    assert_eq!(snap.items[0].id, id);
    assert!(snap.items.iter().any(|i| i.id == DownloadId(1)));
    assert!(
        !snap.items.iter().any(|i| i.id == DownloadId(2)),
        "the oldest terminal row must be the one pruned"
    );

    engine.flush_state().expect("flush capped state");
    let loaded = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(loaded.items.len(), 2);
    assert!(!dir.join("state.toml.corrupt").exists());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn intake_refuses_when_the_cap_is_full_of_live_rows() {
    let dir = fresh_dir("intake_cap_live");
    let persisted = PersistedState {
        items: vec![
            capped_row(&dir, 1, DownloadStatus::Paused),
            capped_row(&dir, 2, DownloadStatus::Paused),
        ],
        ..Default::default()
    };
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        persisted,
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.state.lock().expect("state lock").item_cap = 2;

    let err = engine
        .add_download(AddDownloadRequest {
            url: "http://127.0.0.1:1/new.bin".to_string(),
            ..Default::default()
        })
        .expect_err("cap full of live rows must refuse intake");
    assert!(matches!(err, EngineError::QueueFull(2)), "{err:?}");
    let ids: Vec<u64> = engine.snapshot().items.iter().map(|i| i.id.0).collect();
    assert_eq!(ids, vec![1, 2], "a refused add must not mutate the queue");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn batch_intake_reports_queue_full_per_url_at_the_cap() {
    let dir = fresh_dir("intake_cap_batch");
    let persisted = PersistedState {
        items: vec![
            capped_row(&dir, 1, DownloadStatus::Completed),
            capped_row(&dir, 2, DownloadStatus::Completed),
        ],
        ..Default::default()
    };
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        persisted,
        dir.join("state.toml"),
    )
    .expect("engine");
    engine.state.lock().expect("state lock").item_cap = 2;

    let requests = (0..3)
        .map(|i| AddDownloadRequest {
            url: format!("http://127.0.0.1:1/batch-{i}.bin"),
            filename: Some(format!("batch-{i}.bin")),
            ..Default::default()
        })
        .collect();
    let results = engine.add_downloads_batch_detailed(requests);
    assert_eq!(results.len(), 3);
    assert!(results[0].1.is_ok(), "{:?}", results[0].1);
    assert!(results[1].1.is_ok(), "{:?}", results[1].1);
    assert!(
        matches!(&results[2].1, Err(EngineError::QueueFull(2))),
        "third URL must report the full queue: {:?}",
        results[2].1
    );
    let snap = engine.snapshot();
    assert_eq!(snap.items.len(), 2);
    let names: Vec<&str> = snap.items.iter().map(|i| i.filename.as_str()).collect();
    assert_eq!(names, vec!["batch-1.bin", "batch-0.bin"]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn matching_site_rule_handles_uppercase_www_and_subdomains() {
    // LG-R15-006: stored domains are lowercase by entry-point invariant
    // (`normalize_site_domain` at Config load/save and in the settings UI), so
    // `matching_site_rule` compares allocation-free; exercise the rule as stored.
    let rules = vec![SiteRule {
        domain: crate::config::normalize_site_domain("WWW.Example.COM").expect("domain"),
        subfolder: None,
        max_connections: Some(2),
        show_mini: false,
    }];
    let exact = Url::parse("https://example.com/file.bin").expect("url");
    let www = Url::parse("https://WWW.EXAMPLE.COM/file.bin").expect("url");
    let sub = Url::parse("https://cdn.example.com/file.bin").expect("url");
    let other = Url::parse("https://notexample.com/file.bin").expect("url");

    assert!(matching_site_rule(&rules, &exact).is_some());
    assert!(matching_site_rule(&rules, &www).is_some());
    assert!(matching_site_rule(&rules, &sub).is_some());
    assert!(matching_site_rule(&rules, &other).is_none());
}

#[test]
fn matching_site_rule_matches_unicode_domain_as_punycode() {
    // A rule entered with a Unicode domain is stored punycoded, so it matches
    // the xn-- host `Url::host_str()` reports for the same download URL.
    let domain = crate::config::normalize_site_domain("www.München.DE").expect("domain");
    let rules = vec![SiteRule {
        domain,
        subfolder: None,
        max_connections: Some(2),
        show_mini: false,
    }];
    let unicode_url = Url::parse("https://münchen.de/file.bin").expect("url");
    let sub = Url::parse("https://www.münchen.de/file.bin").expect("url");
    let punycode_url = Url::parse("https://xn--mnchen-3ya.de/file.bin").expect("url");
    let other = Url::parse("https://munchen.de/file.bin").expect("url");

    assert!(matching_site_rule(&rules, &unicode_url).is_some());
    assert!(matching_site_rule(&rules, &sub).is_some());
    assert!(matching_site_rule(&rules, &punycode_url).is_some());
    assert!(matching_site_rule(&rules, &other).is_none());
}

// LG-R18-004: pure re-match decision after the probe resolves the redirect
// target. Final-host rule wins over the queued-URL rule for the segment cap.
#[test]
fn segment_cap_after_probe_final_rule_wins_over_original() {
    let rule = |domain: &str, subfolder: Option<&str>, cap: Option<u8>| SiteRule {
        domain: domain.to_string(),
        subfolder: subfolder.map(str::to_string),
        max_connections: cap,
        show_mini: false,
    };
    let original = Url::parse("https://example.com/file.bin").expect("url");
    let redirected = Url::parse("https://cdn.example.com/file.bin").expect("url");
    let elsewhere = Url::parse("https://other.test/file.bin").expect("url");

    // Final rule only: caps segments the original-URL activation left at global.
    let rules = vec![rule("cdn.example.com", None, Some(2))];
    let decision = segment_cap_after_probe(4, &rules, &original, &redirected, None);
    assert_eq!(decision.cap, 2);
    assert!(!decision.final_subfolder_differs);

    // Both rules exist and differ: final wins (raises above the original cap).
    let rules = vec![
        rule("example.com", None, Some(1)),
        rule("cdn.example.com", None, Some(3)),
    ];
    assert_eq!(
        segment_cap_after_probe(4, &rules, &original, &redirected, None).cap,
        3
    );
    // ... and lowers below it when the final cap is the smaller one.
    let rules = vec![
        rule("example.com", None, Some(8)),
        rule("cdn.example.com", None, Some(2)),
    ];
    assert_eq!(
        segment_cap_after_probe(4, &rules, &original, &redirected, None).cap,
        2
    );

    // Final rule exists without its own cap: it replaces the original rule,
    // so the original cap no longer governs the (redirected) transfer.
    let rules = vec![
        rule("example.com", None, Some(1)),
        rule("cdn.example.com", None, None),
    ];
    assert_eq!(
        segment_cap_after_probe(4, &rules, &original, &redirected, None).cap,
        4
    );

    // No final rule: the original rule still governs.
    let rules = vec![rule("example.com", None, Some(2))];
    assert_eq!(
        segment_cap_after_probe(4, &rules, &original, &elsewhere, None).cap,
        2
    );

    // Neither rule: global cap, still clamped by a final-host throttle.
    let decision = segment_cap_after_probe(4, &[], &original, &elsewhere, Some(1));
    assert_eq!(decision.cap, 1);
    assert_eq!(
        segment_cap_after_probe(4, &[], &original, &elsewhere, None).cap,
        4
    );

    // Subfolder: warn-only flag when the final rule's subfolder differs from
    // the intake (original-rule) subfolder; identical or absent never warns.
    let rules = vec![
        rule("example.com", Some("Orig"), None),
        rule("cdn.example.com", Some("Final"), None),
    ];
    assert!(
        segment_cap_after_probe(4, &rules, &original, &redirected, None).final_subfolder_differs
    );
    let rules = vec![
        rule("example.com", Some("Orig"), None),
        rule("cdn.example.com", Some("Orig"), None),
    ];
    assert!(
        !segment_cap_after_probe(4, &rules, &original, &redirected, None).final_subfolder_differs
    );
    let rules = vec![
        rule("example.com", Some("Orig"), None),
        rule("cdn.example.com", None, None),
    ];
    assert!(
        !segment_cap_after_probe(4, &rules, &original, &redirected, None).final_subfolder_differs
    );
    // Same URL (no redirect): final and original are the same rule, no warn.
    let rules = vec![rule("example.com", Some("Orig"), Some(2))];
    let decision = segment_cap_after_probe(4, &rules, &original, &original, None);
    assert_eq!(decision.cap, 2);
    assert!(!decision.final_subfolder_differs);
}

// LG-R18-005: the engine seam remote-ZIP extraction uses to honour the
// source URL's site-rule subfolder (same sanitization as intake).
#[tokio::test]
async fn matching_rule_subfolder_uses_intake_sanitization() {
    let dir = fresh_dir("rule_subfolder_seam");
    let engine = engine_for(&dir, |cfg| {
        cfg.site_rules.push(SiteRule {
            domain: "127.0.0.1".into(),
            subfolder: Some("LocalHost".into()),
            max_connections: Some(2),
            show_mini: false,
        });
    });
    assert_eq!(
        engine.matching_rule_subfolder("http://127.0.0.1:1234/a.zip"),
        Some(std::path::PathBuf::from("LocalHost"))
    );
    assert_eq!(
        engine.matching_rule_subfolder("https://example.com/a.zip"),
        None
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn stalled_unfinished_eta_clears_zero_instead_of_sticking() {
    let now = Instant::now();
    let mut ctrl = test_control();
    ctrl.eta_warm_secs = 5.0;
    assert_eq!(stable_eta_secs(&mut ctrl, 1000, 100, 100, now), Some(9));
    // Speed drops to zero while still incomplete: after counting past zero, ETA clears to None.
    assert_eq!(
        stable_eta_secs(&mut ctrl, 1000, 100, 0, now + Duration::from_secs(10)),
        None
    );
    assert_eq!(ctrl.eta_shown, None);
}

#[test]
fn record_host_cap_evicts_earliest_expiry_instead_of_clearing() {
    let caps: Mutex<HashMap<String, (u8, Instant)>> = Mutex::new(HashMap::new());
    let now = Instant::now();
    {
        let mut g = caps.lock().expect("lock");
        for i in 0..HOST_CAP_LIMIT {
            g.insert(
                format!("h{i}.example.com"),
                (2, now + Duration::from_secs(10 + i as u64)),
            );
        }
    }
    record_host_cap(&caps, "https://new.example.com/a.bin", 1);
    let g = caps.lock().expect("lock");
    assert_eq!(g.len(), HOST_CAP_LIMIT);
    assert!(
        !g.contains_key("h0.example.com"),
        "earliest-expiry entry must be evicted"
    );
    assert!(g.contains_key("h1.example.com"));
    assert!(g.contains_key("new.example.com"));
}

#[tokio::test]
async fn cancel_remove_prunes_auxiliary_queues() {
    let dir = fresh_dir("cancel_remove_aux");
    let row = capped_row(&dir, 1, DownloadStatus::Paused);
    let id = row.id;
    let persisted = PersistedState {
        items: vec![row],
        ..Default::default()
    };
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        persisted,
        dir.join("state.toml"),
    )
    .expect("engine");
    {
        let mut guard = engine.state.lock().expect("state lock");
        guard.priority_ids.push(id);
        guard.deferred_post_processing.push(PendingPostProcessing {
            id,
            resumes: 1,
            target_path: dir.join("file-1.bin"),
        });
        guard.post_resumes.insert(id, 1);
    }
    engine.cancel_remove(id, false);
    let guard = engine.state.lock().expect("state lock");
    assert!(!guard.priority_ids.contains(&id));
    assert!(guard.deferred_post_processing.iter().all(|e| e.id != id));
    assert!(!guard.post_resumes.contains_key(&id));
    drop(guard);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn resume_post_processing_does_not_stamp_extraction_abandoned_when_done() {
    let dir = fresh_dir("pp_no_spurious_extract_err");
    let archive_path = dir.join("bundle.zip");
    fs::write(&archive_path, b"not-a-real-zip").expect("write file");
    let mut row = capped_row(&dir, 1, DownloadStatus::Completed);
    row.filename = "bundle.zip".to_string();
    row.target_path = archive_path.clone();
    row.post_extract_done = true;
    row.expected_sha256 = Some("0".repeat(64));
    let id = row.id;
    let persisted = PersistedState {
        items: vec![row],
        post_processing: vec![PendingPostProcessing {
            id,
            resumes: MAX_POST_PROCESSING_RESUMES,
            target_path: archive_path,
        }],
        ..Default::default()
    };
    let mut cfg = test_config(&dir);
    cfg.auto_extract_zip = true;
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        persisted,
        dir.join("state.toml"),
    )
    .expect("engine");
    let given_up = engine.resume_interrupted_post_processing();
    assert_eq!(given_up, 1);
    let snap = engine.snapshot();
    let item = snap.items.iter().find(|i| i.id == id).expect("item");
    assert!(item.sha256_error.is_some());
    assert_eq!(
        item.extract_error, None,
        "completed extraction must not be stamped as abandoned"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn resume_post_processing_drops_stale_and_counts_finished_once() {
    let dir = fresh_dir("pp_stale_finished");
    // Row 1: work already done (finished) with a duplicate entry.
    let mut done = capped_row(&dir, 1, DownloadStatus::Completed);
    done.post_extract_done = true;
    done.downloaded_bytes = 10;
    // Row 2: not Completed -> its entry is stale.
    let paused = capped_row(&dir, 2, DownloadStatus::Paused);
    // Row 3: Completed, target missing, already at the resume cap ->
    // given up with a marker instead of kept forever.
    let mut missing = capped_row(&dir, 3, DownloadStatus::Completed);
    missing.expected_sha256 = Some("0".repeat(64));
    missing.downloaded_bytes = 20;
    let entry = |id: u64, resumes: u8, name: &str| PendingPostProcessing {
        id: DownloadId(id),
        resumes,
        target_path: dir.join(name),
    };
    let persisted = PersistedState {
        items: vec![done, paused, missing],
        post_processing: vec![
            entry(1, 0, "capped-1.bin"),
            entry(1, 0, "capped-1.bin"),
            entry(2, 0, "capped-2.bin"),
            entry(3, MAX_POST_PROCESSING_RESUMES, "capped-3.bin"),
            entry(99, 0, "gone.bin"),
        ],
        ..Default::default()
    };
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        persisted,
        dir.join("state.toml"),
    )
    .expect("engine");
    let given_up = engine.resume_interrupted_post_processing();
    assert_eq!(given_up, 1, "only the missing-at-cap entry is given up");
    let snap = engine.snapshot();
    // Finished + given-up counted exactly once each despite duplicates.
    assert_eq!(snap.stats.total_completed_count, 2);
    assert_eq!(snap.stats.total_bytes_downloaded, 30);
    let missing_row = snap
        .items
        .iter()
        .find(|i| i.id == DownloadId(3))
        .expect("missing row");
    assert!(
        missing_row.sha256_error.is_some(),
        "abandoned marker recorded"
    );
    let guard = engine.state.lock().expect("state lock");
    assert!(
        guard.deferred_post_processing.is_empty(),
        "stale/finished/given-up entries are all dropped: {:?}",
        guard.deferred_post_processing
    );
    drop(guard);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn proxy_client_init_error_never_exposes_credentials() {
    let err = build_redirectless_http_client(Some("http://user:s3cret@127.0.0.1:99999"))
        .expect_err("an out-of-range proxy port must fail client init");
    let shown = err.to_string();
    assert!(!shown.contains("s3cret"), "{shown}");
    assert!(
        !err.proxy_reason().contains("s3cret"),
        "{}",
        err.proxy_reason()
    );
}

#[tokio::test]
async fn set_connection_time_budget_updates_live_and_clamps() {
    let dir = fresh_dir("conn-budget-live");
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &test_config(&dir),
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");

    assert_eq!(engine.connection_time_budget(), None);

    engine.set_connection_time_budget(Some(900));
    assert_eq!(
        engine.connection_time_budget(),
        Some(Duration::from_secs(900))
    );

    engine.set_connection_time_budget(Some(10));
    assert_eq!(
        engine.connection_time_budget(),
        Some(Duration::from_secs(crate::config::MIN_MAX_CONNECTION_SECS))
    );

    engine.set_connection_time_budget(Some(100_000));
    assert_eq!(
        engine.connection_time_budget(),
        Some(Duration::from_secs(crate::config::MAX_MAX_CONNECTION_SECS))
    );

    engine.set_connection_time_budget(Some(0));
    assert_eq!(engine.connection_time_budget(), None);

    engine.set_connection_time_budget(Some(3_600));
    engine.set_connection_time_budget(None);
    assert_eq!(engine.connection_time_budget(), None);

    let _ = fs::remove_dir_all(&dir);
}

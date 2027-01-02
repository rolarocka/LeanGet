use super::*;
use crate::config::*;
use crate::core::model::*;
use crate::core::test_support::*;
use std::fs;
use std::sync::atomic::AtomicUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn item_for_hash(filename: &str) -> DownloadItem {
    DownloadItem {
        id: DownloadId(1),
        url: format!("https://example.com/{filename}"),
        filename: filename.to_string(),
        target_path: PathBuf::from(filename),
        part_path: PathBuf::from(format!("{filename}.leanget.part")),
        meta_path: PathBuf::from(format!("{filename}.leanget.meta")),
        status: DownloadStatus::Completed,
        total_bytes: Some(10),
        downloaded_bytes: 10,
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
        expected_sha256: Some("abcd".to_string()),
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

// P3-6: a requested verification that cannot run must be visible, not a neutral chip.
#[test]
fn a_requested_hash_that_cannot_run_sets_a_visible_error() {
    let mut item = item_for_hash("locked.bin");
    let message = apply_expected_hash(&mut item, "abcd", Err("access denied".to_string()))
        .expect("a failure must produce a log line");
    assert_eq!(item.sha256_verified, None);
    assert_eq!(item.sha256_error.as_deref(), Some("access denied"));
    assert!(message.contains("locked.bin"), "{message}");
}

#[test]
fn a_successful_hash_clears_a_previous_error() {
    let mut item = item_for_hash("ok.bin");
    item.sha256_error = Some("old failure".to_string());
    assert!(apply_expected_hash(&mut item, "ABCD", Ok("abcd".to_string())).is_none());
    assert_eq!(item.sha256_verified, Some(true));
    assert_eq!(item.sha256_error, None);
}

#[test]
fn skipped_entries_message_names_the_count() {
    assert_eq!(skipped_entries_message(1), "1 archive entry skipped");
    assert_eq!(skipped_entries_message(3), "3 archive entries skipped");
}

#[test]
fn a_hash_mismatch_is_a_verdict_not_an_error() {
    let mut item = item_for_hash("bad.bin");
    assert!(apply_expected_hash(&mut item, "abcd", Ok("ffff".to_string())).is_none());
    assert_eq!(item.sha256_verified, Some(false));
    assert_eq!(item.sha256_error, None);
}

// P2 spec-gate: auto-extraction (and the recycle that follows it) may only proceed when
// no hash was requested or the requested hash verified; mismatch, error, and pending block.
#[test]
fn auto_extract_gate_requires_a_verified_match_when_hash_was_requested() {
    // No expected hash requested: nothing to gate on, proceeds exactly as before.
    assert!(allow_auto_extract(None, None, None));
    // Verified match proceeds.
    assert!(allow_auto_extract(Some("abcd"), Some(true), None));
    // Mismatch blocks.
    assert!(!allow_auto_extract(Some("abcd"), Some(false), None));
    // Hash step errored blocks.
    assert!(!allow_auto_extract(
        Some("abcd"),
        None,
        Some("access denied")
    ));
    // Still pending blocks too: the predicate must require the verified verdict itself,
    // not rely on the hash step having settled it before the extract step.
    assert!(!allow_auto_extract(Some("abcd"), None, None));
    // Inconsistent persisted state (stale verdict plus a recorded error)
    // fails closed instead of extracting on the verdict alone.
    assert!(!allow_auto_extract(
        Some("abcd"),
        Some(true),
        Some("access denied")
    ));
}

// Claim rollback must retain the identity captured from create_new; a swapped-in file
// at the same path is foreign and must survive cleanup.
#[test]
fn claim_placeholder_cleanup_requires_captured_identity() {
    let dir = fresh_dir("claim_placeholder_identity");
    let path = dir.join("claimed.bin");
    let displaced = dir.join("displaced-placeholder.bin");
    fs::write(&path, b"").expect("placeholder");
    let identity = crate::io::win32_file::file_object_identity_of(
        &fs::File::open(&path).expect("open placeholder"),
    )
    .expect("placeholder identity");

    fs::rename(&path, &displaced).expect("displace original placeholder");
    fs::write(&path, b"foreign content").expect("plant foreign replacement");
    remove_claim_placeholder(&path, Some(identity));
    assert_eq!(
        fs::read(&path).expect("foreign replacement"),
        b"foreign content"
    );
    assert!(
        displaced.exists(),
        "the original object was not deleted by its new name"
    );

    remove_claim_placeholder(&path, None);
    assert!(
        path.exists(),
        "unknown identity must never trigger path-based deletion"
    );

    remove_claim_placeholder(&displaced, Some(identity));
    assert!(
        !displaced.exists(),
        "the original placeholder can be safely removed"
    );

    // A replacement may reuse the file ID after deletion; creation time must
    // still prevent cleanup from treating it as the original placeholder.
    let reused_path = dir.join("reused.bin");
    fs::write(&reused_path, b"").expect("seed reusable placeholder");
    let reused_identity = crate::io::win32_file::file_object_identity_of(
        &fs::File::open(&reused_path).expect("open reusable placeholder"),
    )
    .expect("reusable placeholder identity");
    fs::remove_file(&reused_path).expect("remove original reusable placeholder");
    fs::write(&reused_path, b"").expect("create replacement");
    let mut stale_identity = reused_identity;
    stale_identity.3 = stale_identity.3.wrapping_add(2);
    remove_claim_placeholder(&reused_path, Some(stale_identity));
    assert!(
        reused_path.exists(),
        "a replacement with a different creation identity must survive"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claim_placeholder_identity_check_fails_closed_when_unknown() {
    let dir = fresh_dir("claim_placeholder_unknown_identity");
    let path = dir.join("claimed.bin");
    fs::write(&path, b"").expect("placeholder");
    let file = fs::File::open(&path).expect("open placeholder");
    assert!(
        !claim_placeholder_matches(&file, None),
        "unknown expected identity must never authorize cleanup"
    );
    let identity = claim_placeholder_identity(&file).expect("placeholder identity");
    assert!(claim_placeholder_matches(&file, Some(identity)));
    drop(file);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn claim_placeholder_cleanup_preserves_nonempty_file() {
    use std::io::Write as _;

    let dir = fresh_dir("claim_placeholder_nonempty");
    let path = dir.join("claimed.bin");
    fs::write(&path, b"").expect("placeholder");
    let mut file = fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .expect("open placeholder for mutation");
    let identity =
        crate::io::win32_file::file_object_identity_of(&file).expect("placeholder identity");
    file.write_all(b"foreign data").expect("write foreign data");
    drop(file);

    remove_claim_placeholder(&path, Some(identity));
    assert_eq!(
        fs::read(&path).expect("nonempty replacement survives"),
        b"foreign data"
    );
    let _ = fs::remove_dir_all(&dir);
}

// Claim rollback deletes by ownership, not by name: a foreign file swapped
// in at the placeholder name survives, a foreign marker protects both
// names, and only the row's own placeholder+marker pair is unlinked.
#[test]
fn remove_own_claim_never_deletes_foreign_files() {
    let dir = fresh_dir("remove_own_claim");
    let mut item = item_for_hash("claimed.bin");
    item.target_path = dir.join("claimed.bin");
    let marker = DownloadEngine::claim_marker_for(&item.target_path);
    let anchor = crate::io::win32_file::open_dir_anchor(&dir).expect("target directory anchor");

    // Own marker, but the placeholder was replaced by a foreign file.
    fs::write(&item.target_path, b"").expect("placeholder");
    let first_placeholder = fs::File::open(&item.target_path).expect("open placeholder");
    let first_id = crate::io::win32_file::file_object_identity_of(&first_placeholder)
        .expect("placeholder identity");
    drop(first_placeholder);
    fs::rename(&item.target_path, dir.join("displaced-placeholder.bin"))
        .expect("displace original placeholder");
    fs::write(&item.target_path, b"foreign content").expect("foreign target");
    fs::write(
        &marker,
        DownloadEngine::claim_marker_body(&item, Some(first_id)),
    )
    .expect("own marker");
    remove_own_claim(&item, Some(first_id), &anchor);
    assert_eq!(
        fs::read(&item.target_path).expect("foreign target kept"),
        b"foreign content"
    );
    assert!(!marker.exists(), "own marker is still cleaned up");

    // Foreign marker next to an empty placeholder: neither name is touched.
    fs::remove_file(&item.target_path).expect("remove foreign target");
    fs::write(&item.target_path, b"").expect("placeholder");
    let placeholder_file = fs::File::open(&item.target_path).expect("open placeholder");
    let placeholder_id = crate::io::win32_file::file_object_identity_of(&placeholder_file)
        .expect("placeholder identity");
    drop(placeholder_file);
    fs::write(&marker, b"user file").expect("foreign marker");
    remove_own_claim(&item, Some(placeholder_id), &anchor);
    assert!(item.target_path.exists(), "placeholder kept");
    assert_eq!(
        fs::read(&marker).expect("foreign marker kept"),
        b"user file"
    );

    // The row's own pair is removed only with the captured identity.
    fs::write(
        &marker,
        DownloadEngine::claim_marker_body(&item, Some(placeholder_id)),
    )
    .expect("own marker");
    remove_own_claim(&item, Some(placeholder_id), &anchor);
    assert!(!item.target_path.exists(), "own placeholder removed");
    assert!(!marker.exists(), "own marker removed");
    drop(anchor);
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn claim_marker_removal_deletes_only_the_validated_handle() {
    let dir = fresh_dir("claim_marker_handle");
    let mut item = item_for_hash("claimed.bin");
    item.target_path = dir.join("claimed.bin");
    let marker = DownloadEngine::claim_marker_for(&item.target_path);
    let displaced = dir.join("displaced-marker.bin");
    let anchor = crate::io::win32_file::open_dir_anchor(&dir).expect("target directory anchor");

    fs::write(&marker, DownloadEngine::claim_marker_body(&item, None)).expect("own marker");
    let marker_handle =
        open_claim_marker_if_matches(&marker, &item, &anchor).expect("validated marker handle");

    // Simulate a path swap after validation: deletion must affect the opened
    // marker object, never the foreign file now occupying the marker name.
    fs::rename(&marker, &displaced).expect("displace validated marker");
    fs::write(&marker, b"foreign marker").expect("foreign replacement");
    assert!(atomic_fs::delete_file_via_handle(&marker_handle));
    drop(marker_handle);
    assert_eq!(
        fs::read(&marker).expect("foreign marker survives"),
        b"foreign marker"
    );
    assert!(!displaced.exists(), "validated marker object was deleted");

    fs::write(&marker, b"not our marker").expect("nonmatching marker");
    assert!(
        open_claim_marker_if_matches(&marker, &item, &anchor).is_none(),
        "foreign marker must not be accepted for cleanup"
    );
    drop(anchor);
    let _ = fs::remove_dir_all(&dir);
}

// LG-006: a gate claimed while the finalization rename backs off on a
// transient (Defender-style) lock must surface as Paused, not Failed,
// with .part/.meta intact and the claim placeholder/marker removed.
#[tokio::test]
async fn finalize_abort_during_rename_backoff_returns_paused_and_keeps_part() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = fresh_dir("finalize_abort_rename");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = None;
    let target_path = item.target_path.clone();
    let part_path = item.part_path.clone();
    let meta_path = item.meta_path.clone();
    let marker = DownloadEngine::claim_marker_for(&target_path);
    fs::write(&part_path, b"complete payload").expect("write part");
    fs::write(&meta_path, b"meta").expect("write meta");

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let ready = Arc::new(AtomicBool::new(false));
    let release_holder = Arc::new(AtomicBool::new(false));
    let holder = {
        let lock_part = part_path.clone();
        let ready = Arc::clone(&ready);
        let abort_flag = Arc::clone(&shutting_down);
        let release_holder = Arc::clone(&release_holder);
        std::thread::spawn(move || {
            // No sharing at all: renaming this .part fails with a
            // sharing violation for as long as the holder lives.
            let file = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&lock_part)
                .expect("hold part open");
            ready.store(true, Ordering::SeqCst);
            std::thread::sleep(Duration::from_millis(200));
            abort_flag.store(true, Ordering::SeqCst);
            // Keep holding the lock until finalize has returned: dropping
            // the file right after setting the flag races the next rename
            // attempt, which may then legitimately succeed (CI flake).
            while !release_holder.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
            drop(file);
        })
    };
    while !ready.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(1));
    }
    let (_tx, running_rx) = watch::channel(StopReason::Running);
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");
    let (_returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &running_rx,
        &|| {},
        expected_dir,
    );
    release_holder.store(true, Ordering::SeqCst);
    holder.join().expect("holder thread");
    assert!(
        matches!(result, Err(TaskAbort::Paused)),
        "abort during rename backoff must return Paused"
    );
    assert_eq!(
        fs::read(&part_path).expect("part read"),
        b"complete payload",
        ".part must stay intact for the next start"
    );
    assert!(meta_path.exists(), ".meta must stay intact");
    assert!(!target_path.exists(), "claim placeholder must be removed");
    assert!(!marker.exists(), "claim marker must be removed");
    let _ = fs::remove_dir_all(&dir);
}

// Foreign-sidecar protection (task.rs, Content-Disposition rename): the rename
// branch runs precisely when no valid meta proved the sidecars under the old
// name are ours, so a stale .part planted there may be another download's or a
// foreign file that merely matches the name. It must survive the rename
// byte-for-byte; deleting it could destroy foreign partial data. (This test
// previously asserted removal, contradicting that documented semantics.)
#[tokio::test]
async fn content_disposition_rename_keeps_unproven_stale_part_file() {
    let dir = fresh_dir("cd_cleanup");
    let body = payload(4096);
    let handler_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        let extra = "Content-Disposition: attachment; filename=\"after.bin\"\r\n";
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(handler_body.len(), extra))];
        }
        vec![
            Step::Write(head_ok(handler_body.len(), extra)),
            Step::Write(handler_body.clone()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("before.bin".to_string()),
            ..Default::default()
        })
        .expect("add");

    let old_part = part_path_for(&dir.join("before.bin"));
    fs::write(&old_part, b"stale partial bytes").expect("stale part");

    let done = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Completed)).await;
    assert_eq!(done.filename, "after.bin");
    assert_eq!(
        fs::read(&old_part).expect("stale part must survive the rename"),
        b"stale partial bytes",
        "an unproven .part under the pre-rename name is foreign data and must be kept"
    );
    assert_eq!(fs::read(&done.target_path).expect("target"), body);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

/// Ages a test file without a `filetime` dependency so the sweep's stale check can fire.
fn set_age(path: &Path, age: Duration) {
    let modified = SystemTime::now() - age;
    fs::File::options()
        .write(true)
        .open(path)
        .expect("open for mtime")
        .set_modified(modified)
        .expect("set mtime");
}

// P3-4: a crash between claim and rename (or during Remote-ZIP extraction) must not leave
// permanent droppings, and the sweep must never touch a live or ordinary file.
#[test]
fn startup_sweep_removes_only_stale_claim_and_remote_zip_temp_files() {
    let dir = fresh_dir("sweep_artifacts");
    let old = STALE_DOWNLOAD_ARTIFACT_AGE + Duration::from_secs(60);
    let stale_claim = dir.join("a.bin.leanget.claim");
    let fresh_claim = dir.join("b.bin.leanget.claim");
    let foreign_claim = dir.join("g.bin.leanget.claim");
    let legacy_claim = dir.join("legacy.bin.leanget.claim");
    let stale_tmp = dir.join("c.bin.tmp.123.7");
    let stale_target = dir.join("a.bin");
    let swapped_claim = dir.join("swapped.bin.leanget.claim");
    let swapped_target = dir.join("swapped.bin");
    let legacy_target = dir.join("legacy.bin");
    let ordinary = dir.join("f.bin");

    let mut stale_item = item_for_hash("a.bin");
    stale_item.target_path = stale_target.clone();
    fs::write(&stale_target, b"").expect("seed crash placeholder");
    let stale_file = fs::File::open(&stale_target).expect("open crash placeholder");
    let stale_identity =
        crate::io::win32_file::file_object_identity_of(&stale_file).expect("placeholder identity");
    drop(stale_file);
    fs::write(
        &stale_claim,
        DownloadEngine::claim_marker_body(&stale_item, Some(stale_identity)),
    )
    .expect("seed claim");

    let mut fresh_item = item_for_hash("b.bin");
    fresh_item.target_path = dir.join("b.bin");
    fs::write(
        &fresh_claim,
        DownloadEngine::claim_marker_body(&fresh_item, None),
    )
    .expect("seed fresh claim");

    // A replacement zero-byte file must survive even if the filesystem reuses
    // the original file ID: the creation timestamp is part of the fingerprint.
    let mut swapped_item = item_for_hash("swapped.bin");
    swapped_item.target_path = swapped_target.clone();
    fs::write(&swapped_target, b"").expect("seed original placeholder");
    let original = fs::File::open(&swapped_target).expect("open original placeholder");
    let original_identity =
        crate::io::win32_file::file_object_identity_of(&original).expect("original identity");
    drop(original);
    let mut stale_identity = original_identity;
    stale_identity.3 = stale_identity.3.wrapping_add(2);
    fs::write(
        &swapped_claim,
        DownloadEngine::claim_marker_body(&swapped_item, Some(stale_identity)),
    )
    .expect("seed swapped claim");
    set_age(&swapped_claim, old);
    fs::remove_file(&swapped_target).expect("remove original placeholder");
    fs::write(&swapped_target, b"").expect("create replacement placeholder");

    // Legacy markers are swept, but without an object identity their sibling
    // is never deleted by name alone.
    fs::write(&legacy_target, b"").expect("seed legacy empty file");
    fs::write(
        &legacy_claim,
        format!("{LEGACY_CLAIM_MARKER_MAGIC}\nid=3\nname=legacy.bin\n"),
    )
    .expect("seed legacy marker");

    for path in [&foreign_claim, &stale_tmp, &ordinary] {
        fs::write(path, b"user data").expect("seed");
    }
    for path in [&stale_claim, &legacy_claim] {
        set_age(path, old);
    }
    set_age(&foreign_claim, old);
    set_age(&stale_tmp, old);
    set_age(&ordinary, old);

    sweep_stale_download_artifacts(&dir);

    assert!(!stale_claim.exists(), "stale claim marker must be swept");
    assert!(
        !stale_target.exists(),
        "the original identity-matched crash placeholder must be removed"
    );
    assert!(
        !swapped_claim.exists(),
        "stale swapped claim marker must be swept"
    );
    assert!(
        swapped_target.exists(),
        "a replacement zero-byte file must survive stale-claim cleanup"
    );
    assert!(!legacy_claim.exists(), "legacy marker must be swept");
    assert!(
        legacy_target.exists(),
        "legacy marker without a file identity must not delete its sibling"
    );
    assert!(
        foreign_claim.exists(),
        "a claim-named user file without our magic is never swept"
    );
    assert!(
        stale_tmp.exists(),
        "tmp-pattern files carry no owner marker and are not swept by name"
    );
    assert!(
        fresh_claim.exists(),
        "a recent claim marker may belong to a live finalize"
    );
    assert!(ordinary.exists(), "ordinary user files are never swept");
    let _ = fs::remove_dir_all(&dir);
}

// P3-1: a symlink planted under the claim name (or as the claim's 0-byte
// placeholder) must survive the startup sweep together with its target,
// even when the target is stale and carries the magic body / zero length.
#[test]
fn startup_sweep_keeps_planted_symlink_claim_and_placeholder_targets() {
    let dir = fresh_dir("sweep_reparse");
    let old = STALE_DOWNLOAD_ARTIFACT_AGE + Duration::from_secs(60);

    let victim_claim = dir.join("victim-claim.bin");
    fs::write(
        &victim_claim,
        format!("{CLAIM_MARKER_MAGIC}\nid=1\nname=a.bin\n"),
    )
    .expect("seed victim claim");
    set_age(&victim_claim, old);
    let link_claim = dir.join("a.bin.leanget.claim");
    std::os::windows::fs::symlink_file(&victim_claim, &link_claim).expect("plant claim symlink");
    // R12: age the links themselves (nofollow — `set_age` above only aged the
    // targets), so their survival can only be attributed to the reparse
    // guard, not to a still-fresh link mtime.
    fs::set_times_nofollow(
        &link_claim,
        fs::FileTimes::new().set_modified(SystemTime::now() - old),
    )
    .expect("age planted claim link");
    let link_age = SystemTime::now()
        .duration_since(
            fs::symlink_metadata(&link_claim)
                .and_then(|m| m.modified())
                .expect("link mtime"),
        )
        .expect("link mtime in the past");
    assert!(
        link_age >= STALE_DOWNLOAD_ARTIFACT_AGE,
        "planted link itself must be aged past the sweep threshold (aged {link_age:?})"
    );

    let real_claim = dir.join("b.bin.leanget.claim");
    let link_placeholder = dir.join("b.bin");
    fs::write(&link_placeholder, b"").expect("seed original placeholder");
    let original_placeholder =
        fs::File::open(&link_placeholder).expect("open original placeholder");
    let original_identity = crate::io::win32_file::file_object_identity_of(&original_placeholder)
        .expect("original placeholder identity");
    drop(original_placeholder);
    let mut real_item = item_for_hash("b.bin");
    real_item.target_path = link_placeholder.clone();
    fs::write(
        &real_claim,
        DownloadEngine::claim_marker_body(&real_item, Some(original_identity)),
    )
    .expect("seed claim");
    set_age(&real_claim, old);
    fs::remove_file(&link_placeholder).expect("remove original placeholder");
    let victim_placeholder = dir.join("victim-placeholder.bin");
    fs::write(&victim_placeholder, b"").expect("seed victim placeholder");
    set_age(&victim_placeholder, old);
    std::os::windows::fs::symlink_file(&victim_placeholder, &link_placeholder)
        .expect("plant placeholder symlink");
    fs::set_times_nofollow(
        &link_placeholder,
        fs::FileTimes::new().set_modified(SystemTime::now() - old),
    )
    .expect("age planted placeholder link");
    let placeholder_link_age = SystemTime::now()
        .duration_since(
            fs::symlink_metadata(&link_placeholder)
                .and_then(|m| m.modified())
                .expect("link mtime"),
        )
        .expect("link mtime in the past");
    assert!(
        placeholder_link_age >= STALE_DOWNLOAD_ARTIFACT_AGE,
        "planted placeholder link itself must be aged past the sweep threshold (aged {placeholder_link_age:?})"
    );

    sweep_stale_download_artifacts(&dir);

    assert!(
        fs::symlink_metadata(&link_claim).is_ok_and(|m| m.file_type().is_symlink()),
        "a planted symlink claim must survive the sweep"
    );
    assert!(
        victim_claim.exists(),
        "the claim symlink target must be kept"
    );
    assert!(
        !real_claim.exists(),
        "the regular stale magic claim beside them must still be swept"
    );
    assert!(
        fs::symlink_metadata(&link_placeholder).is_ok_and(|m| m.file_type().is_symlink()),
        "a symlink placeholder must survive the sweep"
    );
    assert!(
        victim_placeholder.exists(),
        "the placeholder symlink target must be kept"
    );

    let _ = fs::remove_file(&link_claim);
    let _ = fs::remove_file(&link_placeholder);
    let _ = fs::remove_dir_all(&dir);
}

// A foreign file under the claim-marker name (no magic, or another row's
// magic marker) must never be unlinked by the claim: the placeholder is
// released and the claim deduplicates around it. Only this row's own stale
// marker (magic + id + name) may be replaced in place.
#[tokio::test]
async fn claim_never_unlinks_a_foreign_marker_and_deduplicates_around_it() {
    for (tag, marker_body) in [
        ("foreign", "user data".to_string()),
        (
            "other_row",
            format!("{CLAIM_MARKER_MAGIC}\nid=99\nname=payload.bin\n"),
        ),
    ] {
        let dir = fresh_dir(&format!("claim_foreign_marker_{tag}"));
        let engine = engine_for(&dir, |_| {});
        let mut item = item_for_hash("payload.bin");
        item.target_path = dir.join("payload.bin");
        let marker = DownloadEngine::claim_marker_for(&item.target_path);
        let anchor = crate::io::win32_file::open_dir_anchor(&dir).expect("target directory anchor");
        fs::write(&marker, &marker_body).expect("seed foreign marker");

        let (claimed, _placeholder_id) = claim_final_target_on_disk(&engine.state, item, &anchor)
            .unwrap_or_else(|_| panic!("claim must dedup around a {tag} marker"));
        assert_eq!(
            claimed.target_path,
            dir.join("payload (1).bin"),
            "{tag} marker must push the claim to the deduped name"
        );
        assert_eq!(claimed.filename, "payload (1).bin");
        assert_eq!(
            fs::read_to_string(&marker).expect("foreign marker read"),
            marker_body,
            "a {tag} marker must stay byte-identical"
        );
        assert!(
            !dir.join("payload.bin").exists(),
            "the released placeholder must not linger"
        );
        let claimed_marker = DownloadEngine::claim_marker_for(&claimed.target_path);
        assert!(
            open_claim_marker_if_matches(&claimed_marker, &claimed, &anchor).is_some(),
            "the deduped claim must carry this row's marker"
        );
        drop(anchor);
        let _ = fs::remove_dir_all(&dir);
    }

    // Valid use: this row's own stale marker (crash after marker write,
    // placeholder already gone) is replaced and the name is kept.
    let dir = fresh_dir("claim_own_marker");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    let marker = DownloadEngine::claim_marker_for(&item.target_path);
    let anchor = crate::io::win32_file::open_dir_anchor(&dir).expect("target directory anchor");
    fs::write(&marker, DownloadEngine::claim_marker_body(&item, None)).expect("seed own marker");
    let (claimed, _placeholder_id) = claim_final_target_on_disk(&engine.state, item, &anchor)
        .unwrap_or_else(|_| panic!("own claim"));
    assert_eq!(claimed.target_path, dir.join("payload.bin"));
    assert!(open_claim_marker_if_matches(&marker, &claimed, &anchor).is_some());
    drop(anchor);
    let _ = fs::remove_dir_all(&dir);

    // A matching row ID/name is not enough to reuse a stale marker: the
    // marker must still identify the exact empty file object at that path.
    let dir = fresh_dir("claim_reused_marker_identity");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    let marker = DownloadEngine::claim_marker_for(&item.target_path);
    fs::write(&item.target_path, b"").expect("seed original placeholder");
    let original = fs::File::open(&item.target_path).expect("open original placeholder");
    let original_identity = crate::io::win32_file::file_object_identity_of(&original)
        .expect("original placeholder identity");
    drop(original);
    let anchor = crate::io::win32_file::open_dir_anchor(&dir).expect("target directory anchor");
    let mut stale_identity = original_identity;
    stale_identity.3 = stale_identity.3.wrapping_add(2);
    fs::write(
        &marker,
        DownloadEngine::claim_marker_body(&item, Some(stale_identity)),
    )
    .expect("seed old marker");
    fs::remove_file(&item.target_path).expect("remove original placeholder");
    fs::write(&item.target_path, b"").expect("create replacement placeholder");
    let (claimed, _placeholder_id) = claim_final_target_on_disk(&engine.state, item, &anchor)
        .unwrap_or_else(|_| panic!("replacement must be treated as foreign"));
    assert_eq!(claimed.target_path, dir.join("payload (1).bin"));
    assert!(
        dir.join("payload.bin").exists(),
        "replacement zero-byte file must survive claim reuse"
    );
    drop(anchor);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn concurrent_same_filename_deduplicates_in_memory() {
    let dir = std::env::temp_dir().join(format!("leanget_eng_dedup_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("mkdir");

    let cfg = test_config(&dir);
    let engine = DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &cfg,
        PersistedState::default(),
        dir.join("state.toml"),
    )
    .expect("engine");

    let id1 = engine
        .add_download(AddDownloadRequest {
            url: "https://127.0.0.1:1/same.zip".to_string(),
            filename: Some("same.zip".to_string()),
            ..Default::default()
        })
        .expect("add 1");
    let id2 = engine
        .add_download(AddDownloadRequest {
            url: "https://127.0.0.1:1/same.zip".to_string(),
            filename: Some("same.zip".to_string()),
            // Deliberate same-URL fixture (LG-R13-005): filename dedup is under test here.
            force_duplicate: true,
            ..Default::default()
        })
        .expect("add 2");

    let snap = engine.snapshot();
    let p1 = &snap
        .items
        .iter()
        .find(|i| i.id == id1)
        .expect("i1")
        .target_path;
    let p2 = &snap
        .items
        .iter()
        .find(|i| i.id == id2)
        .expect("i2")
        .target_path;
    assert_ne!(p1, p2);

    engine.cancel_remove(id1, false);
    engine.cancel_remove(id2, false);
    let _ = fs::remove_dir_all(&dir);
}

// E1: finalization must never silently replace a file that appeared at the target.
#[tokio::test]
async fn finalize_never_replaces_existing_target() {
    let dir = fresh_dir("e1");
    let body = payload(64 * 1024);
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(body.clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(100),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let target = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == id)
        .expect("item")
        .target_path
        .clone();
    // A foreign file shows up at the reserved target while the download is running.
    fs::write(&target, b"user file").expect("sentinel");

    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&target).expect("sentinel intact"), b"user file");
    assert_ne!(done.target_path, target);
    assert_eq!(fs::read(&done.target_path).expect("download"), body);
    assert!(!done.part_path.exists());

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_does_not_replace_an_empty_foreign_target() {
    let dir = fresh_dir("e1_empty");
    let body = payload(64 * 1024);
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(body.clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(100),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let target = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == id)
        .expect("item")
        .target_path
        .clone();
    // A foreign empty file must not be mistaken for LeanGet's crash placeholder.
    fs::write(&target, b"").expect("empty sentinel");

    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::metadata(&target).expect("sentinel exists").len(), 0);
    assert_ne!(done.target_path, target);
    assert_eq!(fs::read(&done.target_path).expect("download"), body);
    assert!(!DownloadEngine::claim_marker_for(&done.target_path).exists());

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E2: concurrent Content-Disposition renames must reserve unique names atomically.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn content_disposition_renames_reserve_unique_targets() {
    let dir = fresh_dir("e2");
    let handler: Handler = Arc::new(|req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                10,
                "Content-Disposition: attachment; filename=\"report.bin\"\r\n",
            ))];
        }
        vec![
            Step::Sleep(Duration::from_millis(500)),
            Step::Write(head_ok(10, "")),
            Step::Write(vec![7u8; 10]),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |c| c.max_concurrent_downloads = 6);
    let mut rx = engine.subscribe();
    let ids: Vec<DownloadId> = (0..6)
        .map(|i| {
            engine
                .add_download(AddDownloadRequest {
                    url: url.clone(),
                    filename: Some(format!("f{i}.bin")),
                    // Deliberate same-URL fixture (LG-R13-005): CD renames are under test.
                    force_duplicate: true,
                    ..Default::default()
                })
                .expect("add")
        })
        .collect();
    for id in &ids {
        wait_within(
            &mut rx,
            *id,
            |s| matches!(s, DownloadStatus::Downloading | DownloadStatus::Completed),
            10,
        )
        .await
        .expect("downloading");
    }
    let mut live: Vec<String> = engine
        .snapshot()
        .items
        .iter()
        .map(|i| i.target_path.to_string_lossy().to_lowercase())
        .collect();
    live.sort();
    live.dedup();
    assert_eq!(
        live.len(),
        6,
        "targets collided while downloading: {live:?}"
    );

    let mut finals = Vec::new();
    for id in &ids {
        let done = wait_within(&mut rx, *id, is_final, 10)
            .await
            .expect("final");
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{:?}",
            done.status
        );
        assert!(done.target_path.exists());
        finals.push(done.target_path.to_string_lossy().to_lowercase());
    }
    finals.sort();
    finals.dedup();
    assert_eq!(finals.len(), 6);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

/// HEAD without `Accept-Ranges`/`Content-Type`, so the transfer takes the single-stream path;
/// the GET answer is whatever the test scripts.
async fn single_stream_outcome(
    tag: &str,
    filename: &str,
    get_head: &'static str,
    body: &'static [u8],
) -> (DownloadItem, Arc<DownloadEngine>, std::path::PathBuf) {
    let dir = fresh_dir(tag);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), ""))];
        }
        let head = format!(
            "HTTP/1.1 {get_head}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        vec![Step::Write(head.into_bytes()), Step::Write(body.to_vec())]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some(filename.to_string()),
            ..Default::default()
        })
        .expect("add");
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    server.abort();
    (done, engine, dir)
}

fn failure_text(item: &DownloadItem) -> &str {
    match &item.status {
        DownloadStatus::Failed { error } => error,
        other => panic!("expected a failure, got {other:?}"),
    }
}

#[tokio::test]
async fn single_stream_html_page_is_not_saved_under_a_binary_name() {
    let (done, _engine, dir) = single_stream_outcome(
        "single_html",
        "archive.zip",
        "200 OK\r\nContent-Type: text/html; charset=utf-8\r\n",
        b"<html>please log in</html>",
    )
    .await;
    assert!(
        failure_text(&done).contains("web page instead of a file"),
        "{:?}",
        done.status
    );
    assert!(
        !done.target_path.exists(),
        "HTML must not be published as the file"
    );
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_stream_cloudflare_challenge_keeps_the_hint() {
    let (done, _engine, dir) = single_stream_outcome(
        "single_cf",
        "archive.zip",
        "403 Forbidden\r\ncf-mitigated: challenge\r\n",
        b"blocked",
    )
    .await;
    assert!(
        failure_text(&done).contains("Cloudflare browser challenge"),
        "{:?}",
        done.status
    );
    assert!(!done.target_path.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_stream_rate_limit_caps_the_host() {
    let (done, engine, dir) = single_stream_outcome(
        "single_429",
        "archive.zip",
        "429 Too Many Requests\r\nRetry-After: 0\r\n",
        b"slow down",
    )
    .await;
    assert!(failure_text(&done).contains("429"), "{:?}", done.status);
    let cap = engine
        .host_caps
        .lock()
        .expect("host caps")
        .get("127.0.0.1")
        .map(|(cap, _)| *cap);
    assert_eq!(cap, Some(1));
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn single_stream_html_is_accepted_for_pages_and_attachments() {
    const PAGE: &[u8] = b"<html>real content</html>";
    for (tag, filename, head) in [
        (
            "single_page",
            "page.html",
            "200 OK\r\nContent-Type: text/html\r\n",
        ),
        (
            "single_attach",
            "export.dat",
            "200 OK\r\nContent-Type: text/html\r\nContent-Disposition: attachment\r\n",
        ),
    ] {
        let (done, _engine, dir) = single_stream_outcome(tag, filename, head, PAGE).await;
        assert!(
            matches!(done.status, DownloadStatus::Completed),
            "{filename}: {:?}",
            done.status
        );
        assert_eq!(fs::read(&done.target_path).expect("read target"), PAGE);
        let _ = fs::remove_dir_all(&dir);
    }
}

// LG-007: a ranged restart (200 instead of 206) whose response is
// text/html but carries an attachment disposition must complete via the
// single-stream restart, not fail as an HTML interstitial.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ranged_restart_attachment_html_completes_instead_of_failing() {
    let dir = fresh_dir("ranged_restart_attach");
    let body = payload(4 * 1024 * 1024);
    let restart_mode = Arc::new(AtomicBool::new(false));
    let handler_body = body.clone();
    let flag = Arc::clone(&restart_mode);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                handler_body.len(),
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        if flag.load(Ordering::SeqCst) {
            // Server ignores Range/If-Range and answers 200 with an HTML
            // content type but an explicit attachment disposition.
            return vec![
                Step::Write(head_ok(
                    handler_body.len(),
                    "Content-Type: text/html\r\nContent-Disposition: attachment; filename=\"export.dat\"\r\n",
                )),
                Step::Write(handler_body.clone()),
            ];
        }
        match req.range() {
            Some((s, e)) => {
                let e = e.min(handler_body.len() - 1);
                let mut steps = vec![Step::Write(partial_head(
                    s,
                    e,
                    handler_body.len(),
                    "ETag: \"v1\"\r\n",
                ))];
                for chunk in handler_body[s..=e].chunks(8192) {
                    steps.push(Step::Write(chunk.to_vec()));
                    steps.push(Step::Sleep(Duration::from_millis(50)));
                }
                steps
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
    let running = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
    engine.pause_all();
    {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(10)))
            .await
            .expect("waiter");
    }
    assert!(
        load_part_meta(&running.meta_path).is_some(),
        "paused ranged transfer must leave resume metadata"
    );
    restart_mode.store(true, Ordering::SeqCst);
    engine.resume_all();
    let done = wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Completed), 15)
        .await
        .expect("ranged restart with attachment disposition must complete");
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// RB-20 acceptance: once resume progress exists, a 206 total that disagrees with the probe
// must still fail (keeping the partial data) instead of falling back and discarding it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn total_conflict_with_resume_progress_still_fails() {
    let dir = fresh_dir("rb20_resume_conflict");
    // 3 MiB across 4 segments (768 KiB each): the first 512 KiB hand-off commits while the
    // remaining 256 KiB per segment is still streaming, so progress is visible before the
    // pause even with the 512 KiB double-buffered write buffers (P-01).
    let body = payload(3 * 1024 * 1024);
    let conflict = Arc::new(AtomicBool::new(false));
    let handler_body = body.clone();
    let flag = Arc::clone(&conflict);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                handler_body.len(),
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let reported_total = if flag.load(Ordering::SeqCst) {
            handler_body.len() + 1
        } else {
            handler_body.len()
        };
        match req.range() {
            Some((s, e)) => {
                let e = e.min(handler_body.len() - 1);
                let mut steps = vec![Step::Write(partial_head(
                    s,
                    e,
                    reported_total,
                    "ETag: \"v1\"\r\n",
                ))];
                for chunk in handler_body[s..=e].chunks(8192) {
                    steps.push(Step::Write(chunk.to_vec()));
                    steps.push(Step::Sleep(Duration::from_millis(50)));
                }
                steps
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
    wait_for_item_within(
        &mut rx,
        id,
        |item| matches!(item.status, DownloadStatus::Downloading) && item.downloaded_bytes > 0,
        10,
    )
    .await
    .expect("progress before pause");
    engine.pause_all();
    {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(10)))
            .await
            .expect("waiter");
    }
    conflict.store(true, Ordering::SeqCst);
    engine.resume_all();
    let done = wait_within(&mut rx, id, is_failed, 15)
        .await
        .expect("resume total mismatch must fail");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert!(!done.target_path.exists());
    assert!(
        done.meta_path.exists(),
        "resume progress must be kept for a later retry"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// Hashing and extraction run after the final rename. Until they finish the download must
// still count as active (sleep inhibitor, "after completion" actions) and stay in the list.
#[tokio::test]
async fn post_processing_keeps_the_download_active_until_it_finishes() {
    let dir = fresh_dir("finalizing");
    let body = payload(4096);
    let (url, _log, server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
    let engine = engine_for(&dir, |_| {});
    let gate = Arc::new(PostProcessingGate::default());
    *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("post-processing reached");

    // Let the 20 Hz ticker run a few times while the task is held.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let held = engine.snapshot();
    assert_eq!(
        held.active_count, 1,
        "post-processing must keep the engine busy"
    );
    assert!(!held.has_completed, "nothing is clearable yet");
    assert_eq!(held.total_speed_bps, 0);
    assert_eq!(held.items[0].speed_bps, 0);
    assert_eq!(held.items[0].eta_secs, Some(0));
    assert!(held.items[0].target_path.exists());
    let saved = PersistedState::load_from(&dir.join("state.toml"));
    assert!(
        matches!(saved.items[0].status, DownloadStatus::Completed),
        "a restart now must not download again: {:?}",
        saved.items[0].status
    );

    engine.clear_completed();
    engine.pause(id);
    assert_eq!(
        engine.snapshot().items.len(),
        1,
        "the row stays until the task is done"
    );

    gate.release.notify_one();
    let done = wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Completed), 10)
        .await
        .expect("completed");
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);
    let after = engine.snapshot();
    assert_eq!(after.active_count, 0);
    assert!(after.has_completed);
    assert_eq!(after.stats.total_completed_count, 1);
    assert_eq!(after.stats.total_bytes_downloaded, 4096);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-007: a panic inside a download task must not leak the active slot. The row ends
// Failed("internal error") and the scheduler can use the slot again.
#[tokio::test]
async fn a_panicking_task_marks_the_row_failed_and_frees_the_slot() {
    let dir = fresh_dir("panic_guard");
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    engine.force_task_panic.store(true, Ordering::SeqCst);
    let id = add_url(&engine, "https://127.0.0.1:1/panic.bin");

    let failed = wait_within(&mut rx, id, is_failed, 10)
        .await
        .expect("panicking task must surface as a Failed row");
    assert!(
        matches!(&failed.status, DownloadStatus::Failed { error } if error.contains("internal error")),
        "{:?}",
        failed.status
    );
    assert!(
        engine.state.lock().expect("state").active.is_empty(),
        "the active slot must be freed"
    );
    assert_eq!(engine.snapshot().running_tasks, 0);

    let _ = fs::remove_dir_all(&dir);
}

// The UI offers no removal while finalizing, but a click can race the status change: the
// existing `cancel_remove` contract still holds once the task finishes.
#[tokio::test]
async fn removal_during_post_processing_deletes_the_file_when_asked() {
    let dir = fresh_dir("finalizing_remove");
    let body = payload(4096);
    let (url, _log, server) = spawn_script_server(ranged_handler(body, "")).await;
    let engine = engine_for(&dir, |_| {});
    let gate = Arc::new(PostProcessingGate::default());
    *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
    let id = add_url(&engine, &url);
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("post-processing reached");
    let target = engine.snapshot().items[0].target_path.clone();

    engine.cancel_remove(id, true);
    assert!(engine.snapshot().items.is_empty());
    gate.release.notify_one();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while target.exists() || !engine.state.lock().expect("state").active.is_empty() {
        assert!(
            std::time::Instant::now() < deadline,
            "removal did not finish"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(engine.snapshot().stats.total_completed_count, 0);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// AR-052: a planted symlink at the predictable .part name must not
// redirect the ranged reserve/write into the victim file on resume.
// The victim is sized exactly like the download so the resume
// metadata check (part length == total, following the link) passes
// and the reserve guard is the thing that has to refuse.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn planted_symlink_at_part_path_is_refused_on_resume() {
    let dir = fresh_dir("part_symlink_resume");
    let body = payload(512 * 1024);
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(body.clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(50),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let running = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;
    engine.pause_all();
    {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(10)))
            .await
            .expect("waiter");
    }
    let item = running;
    assert!(
        load_part_meta(&item.meta_path).is_some(),
        "paused transfer must leave resume metadata"
    );
    let victim = dir.join("victim.bin");
    let victim_bytes = vec![b'O'; body.len()];
    fs::write(&victim, &victim_bytes).expect("victim");
    fs::remove_file(&item.part_path).expect("remove real part");
    std::os::windows::fs::symlink_file(&victim, &item.part_path).expect("plant symlink");

    engine.resume_all();
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert_eq!(
        fs::read(&victim).expect("victim read"),
        victim_bytes,
        "no reserved/written byte may land in the symlink target"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// AR-052 fresh-download variant: a planted junction at the .part name
// is unlinked as a stale artifact (never followed), the download
// completes into a regular file, and the junction target stays empty.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn planted_junction_at_part_path_is_not_followed_fresh() {
    let dir = fresh_dir("part_junction_single");
    let victim_dir = dir.join("victim_dir");
    fs::create_dir_all(&victim_dir).expect("mkdir");
    let part = dir.join("victim.bin.leanget.part");
    std::os::windows::fs::symlink_dir(&victim_dir, &part).expect("plant junction");
    let body = payload(4096);
    let (url, server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(body.clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: false,
        chunk_delay: Duration::from_millis(1),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("victim.bin".to_string()),
            ..Default::default()
        })
        .expect("add");
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(!is_failed(&done.status), "{:?}", done.status);
    assert_eq!(fs::read(&done.target_path).expect("target read"), body);
    assert_eq!(
        fs::read_dir(&victim_dir).expect("victim dir").count(),
        0,
        "nothing may be written through the junction"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// The last progress sample can predate the final bytes; the rows must not keep showing
// half-filled segment bars (or a speed) for as long as hashing and extraction take.
#[tokio::test]
async fn entering_finalizing_fills_the_segment_bars() {
    let dir = fresh_dir("finalizing_bars");
    let engine = engine_for(&dir, |_| {});
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
    add_url(&engine, &url);
    let item = {
        let mut guard = engine.state.lock().expect("state");
        let entry = Arc::make_mut(&mut Arc::make_mut(&mut guard.items)[0]);
        entry.status = DownloadStatus::Finalizing;
        entry.segment_progress = vec![0.4, 0.9];
        entry.speed_bps = 5;
        entry.clone()
    };

    engine.sync_item_metadata(&item);

    let row = engine.snapshot().items[0].clone();
    assert_eq!(row.segment_progress, vec![1.0, 1.0]);
    assert_eq!(row.speed_bps, 0);

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

/// Runs a ZIP download until post-processing is reached and holds it there, as a quit or a
/// crash would. Returns the directory, the held engine and the archive bytes.
async fn interrupted_in_post_processing(
    tag: &str,
    expected_sha: bool,
) -> (std::path::PathBuf, Arc<DownloadEngine>, Vec<u8>) {
    let dir = fresh_dir(tag);
    let source = dir.join("source.bin");
    write_test_zip(&source, &[("inner.txt", b"inner payload")], &[]);
    let body = fs::read(&source).expect("zip bytes");
    let digest =
        expected_sha.then(|| crate::core::hash::compute_sha256_hex(&source).expect("digest"));
    let (url, _log, _server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
    let engine = engine_for(&dir, |cfg| cfg.auto_extract_zip = true);
    let gate = Arc::new(PostProcessingGate::default());
    *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
    engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("bundle.zip".to_string()),
            expected_sha256: digest,
            ..Default::default()
        })
        .expect("add");
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("post-processing reached");
    (dir, engine, body)
}

/// The next start, before anything asked it to resume.
fn restart(dir: &std::path::Path, persisted: PersistedState) -> Arc<DownloadEngine> {
    DownloadEngine::new(
        tokio::runtime::Handle::current(),
        &Config {
            auto_extract_zip: true,
            ..test_config(dir)
        },
        persisted,
        dir.join("state-restarted.toml"),
    )
    .expect("restarted engine")
}

// Quitting right after the rename must never leave an unmarked file, and the state file has
// to stay readable for a build that does not know `Finalizing`.
#[tokio::test]
async fn the_finished_file_is_marked_and_saved_compatibly_before_post_processing() {
    let (dir, engine, _body) = interrupted_in_post_processing("motw_first", false).await;
    let target = engine.snapshot().items[0].target_path.clone();

    let mut ads = target.as_os_str().to_os_string();
    ads.push(":Zone.Identifier");
    let zone = fs::read_to_string(std::path::PathBuf::from(ads)).expect("zone stream");
    assert!(zone.contains("ZoneId=3"), "{zone}");
    let saved = fs::read_to_string(dir.join("state.toml")).expect("state file");
    assert!(saved.contains("\"Completed\""), "{saved}");
    assert!(!saved.contains("\"Finalizing\""), "{saved}");
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn interrupted_post_processing_is_finished_after_a_restart() {
    let (dir, held, body) = interrupted_in_post_processing("resume_post", true).await;
    let persisted = PersistedState::load_from(&dir.join("state.toml"));

    let engine = restart(&dir, persisted);
    let mut rx = engine.subscribe();
    assert_eq!(engine.resume_interrupted_post_processing(), 0);
    let id = engine.snapshot().items[0].id;
    let done = wait_for_item_within(
        &mut rx,
        id,
        |item| item.status == DownloadStatus::Completed && item.sha256_verified.is_some(),
        10,
    )
    .await
    .expect("post-processing finished after the restart");
    assert_eq!(done.sha256_verified, Some(true));
    assert_eq!(
        fs::read(dir.join("bundle").join("inner.txt")).expect("extracted"),
        b"inner payload"
    );
    assert_eq!(
        fs::read(&done.target_path).expect("archive untouched"),
        body
    );
    let stats = engine.snapshot().stats;
    assert_eq!(stats.total_completed_count, 1);
    assert_eq!(stats.total_bytes_downloaded, body.len() as u64);
    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

// P2 spec-gate: a mismatched expected SHA-256 keeps the archive on disk unextracted and
// unrecycled, settles Completed with a visible skip marker, and does not burn resumes.
#[tokio::test]
async fn a_hash_mismatch_blocks_auto_extraction_and_recycle() {
    let dir = fresh_dir("hash_gate_mismatch");
    let source = dir.join("source.bin");
    write_test_zip(&source, &[("inner.txt", b"inner payload")], &[]);
    let body = fs::read(&source).expect("zip bytes");
    let (url, _log, server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
    let engine = engine_for(&dir, |cfg| {
        cfg.auto_extract_zip = true;
        cfg.recycle_archive_after_extract = true;
    });
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("bundle.zip".to_string()),
            expected_sha256: Some("0".repeat(64)),
            ..Default::default()
        })
        .expect("add");
    let done = wait_for_item_within(
        &mut rx,
        id,
        |item| {
            item.status == DownloadStatus::Completed
                && item.sha256_verified == Some(false)
                && item.post_extract_done
        },
        10,
    )
    .await
    .expect("hash-gated post-processing settles");
    assert_eq!(done.sha256_verified, Some(false));
    assert_eq!(
        done.extract_error.as_deref(),
        Some("skipped: SHA-256 verification failed")
    );
    assert!(done.post_extract_done);
    assert_eq!(
        fs::read(&done.target_path).expect("archive survives"),
        body,
        "a mismatched archive must not be recycled"
    );
    assert!(
        !dir.join("bundle").join("inner.txt").exists(),
        "a mismatched archive must not be extracted"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// P2 spec-gate control: without an expected hash, extraction proceeds exactly as before.
#[tokio::test]
async fn auto_extraction_without_an_expected_hash_proceeds() {
    let dir = fresh_dir("hash_gate_no_expected");
    let source = dir.join("source.bin");
    write_test_zip(&source, &[("inner.txt", b"inner payload")], &[]);
    let body = fs::read(&source).expect("zip bytes");
    let (url, _log, server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
    let engine = engine_for(&dir, |cfg| cfg.auto_extract_zip = true);
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("bundle.zip".to_string()),
            ..Default::default()
        })
        .expect("add");
    let done = wait_for_item_within(
        &mut rx,
        id,
        |item| item.status == DownloadStatus::Completed && item.post_extract_done,
        10,
    )
    .await
    .expect("extraction finishes");
    assert_eq!(done.sha256_verified, None);
    assert_eq!(done.extract_error, None);
    assert_eq!(
        fs::read(dir.join("bundle").join("inner.txt")).expect("extracted"),
        b"inner payload"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// A file that takes the process down during post-processing must not do so on every start.
#[tokio::test]
async fn post_processing_is_not_resumed_forever() {
    let (dir, held, _body) = interrupted_in_post_processing("resume_limit", false).await;
    let mut persisted = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(persisted.post_processing.len(), 1);
    persisted.post_processing[0].resumes = MAX_POST_PROCESSING_RESUMES;

    let engine = restart(&dir, persisted);
    assert_eq!(engine.resume_interrupted_post_processing(), 1);
    let snap = engine.snapshot();
    assert_eq!(snap.active_count, 0);
    assert_eq!(snap.items[0].status, DownloadStatus::Completed);
    assert!(
        !dir.join("bundle").exists(),
        "nothing may be extracted any more"
    );
    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

// RB-15: extraction success (and the hash result) is persisted before the task completes;
// a crash in that window must not re-extract the archive into a duplicate `bundle (1)`
// folder on the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn extraction_success_is_persisted_before_completion_and_not_repeated_after_restart() {
    let dir = fresh_dir("post_extract_persist");
    let source = dir.join("source.bin");
    write_test_zip(&source, &[("inner.txt", b"inner payload")], &[]);
    let body = fs::read(&source).expect("zip bytes");
    let digest = crate::core::hash::compute_sha256_hex(&source).expect("digest");
    let (url, _log, _server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
    let engine = engine_for(&dir, |cfg| cfg.auto_extract_zip = true);
    let gate = Arc::new(PostProcessingGate::default());
    *engine.post_extract_gate.lock().expect("gate") = Some(Arc::clone(&gate));
    engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("bundle.zip".to_string()),
            expected_sha256: Some(digest),
            ..Default::default()
        })
        .expect("add");
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("extraction outcome persisted");

    let persisted = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(persisted.post_processing.len(), 1);
    assert!(
        persisted.items[0].post_extract_done,
        "post_extract_done must be persisted before completion"
    );
    assert_eq!(persisted.items[0].sha256_verified, Some(true));
    assert!(dir.join("bundle").join("inner.txt").is_file());

    // Simulate a crash right here: the next start sees the completed work in the persisted
    // snapshot and must drop the pending entry without extracting a second folder.
    let restarted = restart(&dir, persisted);
    assert_eq!(restarted.resume_interrupted_post_processing(), 0);
    restarted.flush_state().expect("flush restarted state");
    let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
    assert!(
        saved.post_processing.is_empty(),
        "finished post-processing must not stay pending"
    );
    assert_eq!(saved.items[0].status, DownloadStatus::Completed);
    assert!(
        !dir.join("bundle (1)").exists(),
        "restart must not create a duplicate extraction folder"
    );

    gate.release.notify_one();
    tokio::task::yield_now().await;
    drop(restarted);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13 rehash: a row persisted with `sha256_verified = Some(true)` and extraction
// still pending must be re-hashed on resume when no handle proves the verdict is
// fresh (cross-run resume). A same-size valid archive swapped in between runs then
// settles via the existing mismatch path (no extraction, archive kept), while the
// untouched control file still re-verifies and extracts.
#[tokio::test]
async fn a_resumed_verified_row_rehashes_and_blocks_a_swapped_archive() {
    fn stored_zip(payload: &[u8], comment_len: usize) -> Vec<u8> {
        use std::io::{Cursor, Write as _};
        let mut buf = Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Stored);
            writer.start_file("inner.txt", options).expect("zip entry");
            writer.write_all(payload).expect("zip write");
            if comment_len > 0 {
                writer
                    .set_comment("x".repeat(comment_len))
                    .expect("zip comment");
            }
            let _ = writer.finish().expect("zip finish");
        }
        buf.into_inner()
    }

    let (dir, held, body) = interrupted_in_post_processing("resume_rehash_swap", true).await;
    let mut persisted = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(persisted.post_processing.len(), 1);
    persisted.items[0].sha256_verified = Some(true);
    assert!(!persisted.items[0].post_extract_done);
    let target = persisted.items[0].target_path.clone();

    // Same-size valid ZIP with different content: stored bytes shrink 1:1 with the
    // payload, and any shortfall is padded into the archive comment.
    let mut swapped_payload = b"other payload".to_vec();
    let mut swapped = stored_zip(&swapped_payload, 0);
    while swapped.len() > body.len() {
        swapped_payload.pop().expect("payload to shrink");
        swapped = stored_zip(&swapped_payload, 0);
    }
    if swapped.len() < body.len() {
        swapped = stored_zip(&swapped_payload, body.len() - swapped.len());
    }
    assert_eq!(swapped.len(), body.len(), "swap must be same-size");
    assert_ne!(swapped, body, "swap must differ from the verified archive");
    fs::write(&target, &swapped).expect("swap target");

    let engine = restart(&dir, persisted);
    let mut rx = engine.subscribe();
    let id = engine.snapshot().items[0].id;
    assert_eq!(engine.resume_interrupted_post_processing(), 0);
    let done = wait_for_item_within(
        &mut rx,
        id,
        |item| {
            item.status == DownloadStatus::Completed
                && item.sha256_verified.is_some()
                && item.post_extract_done
        },
        10,
    )
    .await
    .expect("rehash settles the resumed row");
    assert_eq!(done.sha256_verified, Some(false));
    assert_eq!(
        done.extract_error.as_deref(),
        Some("skipped: SHA-256 verification failed")
    );
    assert!(done.post_extract_done);
    assert!(
        !dir.join("bundle").exists(),
        "swapped archive must not be extracted"
    );
    assert_eq!(
        fs::read(&target).expect("archive kept"),
        swapped,
        "swapped archive must stay on disk unextracted and unrecycled"
    );
    drop(held);
    let _ = fs::remove_dir_all(&dir);

    // Control: the untouched file still re-verifies and extracts on resume.
    let (dir, held, body) = interrupted_in_post_processing("resume_rehash_control", true).await;
    let mut persisted = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(persisted.post_processing.len(), 1);
    persisted.items[0].sha256_verified = Some(true);
    assert!(!persisted.items[0].post_extract_done);

    let engine = restart(&dir, persisted);
    let mut rx = engine.subscribe();
    let id = engine.snapshot().items[0].id;
    assert_eq!(engine.resume_interrupted_post_processing(), 0);
    let done = wait_for_item_within(
        &mut rx,
        id,
        |item| item.status == DownloadStatus::Completed && item.post_extract_done,
        10,
    )
    .await
    .expect("control resume finishes");
    assert_eq!(done.sha256_verified, Some(true));
    assert_eq!(done.extract_error, None);
    assert_eq!(
        fs::read(dir.join("bundle").join("inner.txt")).expect("extracted"),
        b"inner payload"
    );
    assert_eq!(
        fs::read(&done.target_path).expect("archive kept"),
        body,
        "untouched archive must survive the control resume"
    );
    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

// RB-16: giving up on interrupted post-processing must be visible on the row (hash/
// extraction were requested but abandoned), not just in the log.
#[tokio::test]
async fn post_processing_give_up_marks_the_abandoned_steps_on_the_row() {
    let (dir, held, _body) = interrupted_in_post_processing("resume_limit_visible", true).await;
    let mut persisted = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(persisted.post_processing.len(), 1);
    persisted.post_processing[0].resumes = MAX_POST_PROCESSING_RESUMES;

    let engine = restart(&dir, persisted);
    assert_eq!(engine.resume_interrupted_post_processing(), 1);
    let snap = engine.snapshot();
    let row = &snap.items[0];
    assert_eq!(row.status, DownloadStatus::Completed);
    assert!(row.expected_sha256.is_some());
    assert!(
        row.sha256_error
            .as_deref()
            .is_some_and(|error| error.contains("repeated interruptions")),
        "hash give-up must be visible on the row: {:?}",
        row.sha256_error
    );
    assert!(
        row.extract_error
            .as_deref()
            .is_some_and(|error| error.contains("repeated interruptions")),
        "extraction give-up must be visible on the row: {:?}",
        row.extract_error
    );

    engine.flush_state().expect("flush");
    let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
    assert!(saved.items[0].sha256_error.is_some());
    assert!(saved.items[0].extract_error.is_some());
    assert!(saved.post_processing.is_empty());
    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

// Smoke runs and instances without IPC share the state file with the real app: merely
// starting an engine must not start work, and saving its state must not lose the entry.
#[tokio::test]
async fn an_engine_that_is_not_asked_to_resume_keeps_the_pending_work() {
    let (dir, held, _body) = interrupted_in_post_processing("resume_deferred", false).await;
    let persisted = PersistedState::load_from(&dir.join("state.toml"));

    let engine = restart(&dir, persisted);
    assert_eq!(engine.snapshot().active_count, 0);
    engine.flush_state().expect("flush");
    let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
    assert_eq!(saved.post_processing.len(), 1);
    assert_eq!(saved.post_processing[0].resumes, 0);
    assert!(!dir.join("bundle").exists());
    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

// A download folder that is not mounted at startup must not lose the pending verification:
// the entry stays while the row exists, so a later start can still finish it.
#[tokio::test]
async fn post_processing_waits_when_the_target_file_is_missing() {
    let (dir, held, _body) = interrupted_in_post_processing("resume_missing", false).await;
    let persisted = PersistedState::load_from(&dir.join("state.toml"));
    assert_eq!(persisted.post_processing.len(), 1);
    let target = persisted.items[0].target_path.clone();
    fs::remove_file(&target).expect("remove target");

    let engine = restart(&dir, persisted);
    assert_eq!(engine.resume_interrupted_post_processing(), 0);
    let snap = engine.snapshot();
    assert_eq!(snap.active_count, 0, "a missing file must not start work");
    assert_eq!(snap.items[0].status, DownloadStatus::Completed);
    engine.flush_state().expect("flush");
    let saved = PersistedState::load_from(&dir.join("state-restarted.toml"));
    assert_eq!(
        saved.post_processing.len(),
        1,
        "the pending entry must survive a missing target"
    );
    assert_eq!(saved.post_processing[0].resumes, 0);
    assert!(!dir.join("bundle").exists());
    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

// The limit only holds if the attempt is on disk before the work starts, and it must count
// crashes, not the user quitting.
#[tokio::test]
async fn a_resume_attempt_is_saved_before_the_work_and_forgiven_on_an_orderly_quit() {
    let (dir, held, _body) = interrupted_in_post_processing("resume_count", false).await;
    let persisted = PersistedState::load_from(&dir.join("state.toml"));
    let engine = restart(&dir, persisted);
    let gate = Arc::new(PostProcessingGate::default());
    *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
    let state_file = dir.join("state-restarted.toml");

    engine.resume_interrupted_post_processing();
    assert_eq!(
        PersistedState::load_from(&state_file).post_processing[0].resumes,
        1
    );
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("resumed work reached");

    engine.forgive_interrupted_post_processing();
    engine.flush_state().expect("flush");
    assert_eq!(
        PersistedState::load_from(&state_file).post_processing[0].resumes,
        0
    );
    drop(held);
    let _ = fs::remove_dir_all(&dir);
}

// Work that finishes while the app is quitting must be recorded, not repeated next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quit_waits_for_post_processing_that_is_about_to_end() {
    let (dir, engine, _body) = interrupted_in_post_processing("quit_grace", false).await;
    let gate = engine
        .post_processing_gate
        .lock()
        .expect("gate")
        .clone()
        .expect("held");
    let waiter = {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || {
            engine.wait_for_post_processing(Duration::from_secs(20))
        })
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        !waiter.is_finished(),
        "the quit must wait while the work runs"
    );

    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("returns as soon as the work ends")
        .expect("waiter");
    engine.flush_state().expect("flush");
    let saved = PersistedState::load_from(&dir.join("state.toml"));
    assert!(
        saved.post_processing.is_empty(),
        "nothing is left to repeat"
    );
    assert_eq!(saved.items[0].status, DownloadStatus::Completed);
    let _ = fs::remove_dir_all(&dir);
}

// Removing a `Finalizing` row takes it out of `items`, but its task keeps hashing and
// extracting. The engine must still report running work, or a queued sleep/shutdown fires
// in the middle of the write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_removed_finalizing_row_still_counts_as_running_work() {
    let (dir, engine, _body) = interrupted_in_post_processing("finalizing_removed", false).await;
    let gate = engine
        .post_processing_gate
        .lock()
        .expect("gate")
        .clone()
        .expect("held");
    let id = engine.snapshot().items[0].id;

    engine.cancel_remove(id, false);
    engine.publish_snapshot();
    let snap = engine.snapshot();
    assert!(!snap.items.iter().any(|item| item.id == id), "row is gone");
    assert_eq!(snap.active_count, 0, "no row claims to be active");
    assert_eq!(
        snap.running_tasks, 1,
        "the post-processing is still running"
    );

    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), async {
        while engine.snapshot().running_tasks > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the task ends");
    let _ = fs::remove_dir_all(&dir);
}

// A `Finalizing` row counts as active by its status alone.
#[tokio::test]
async fn finalizing_row_counts_as_active_and_survives_clear_completed() {
    let dir = fresh_dir("finalizing_row");
    let engine = engine_for(&dir, |_| {});
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
    let id = add_url(&engine, &url);
    if let Ok(mut guard) = engine.state.lock() {
        Arc::make_mut(&mut Arc::make_mut(&mut guard.items)[0]).status = DownloadStatus::Finalizing;
    }
    engine.publish_snapshot();

    let snap = engine.snapshot();
    assert_eq!(snap.active_count, 1);
    assert!(!snap.has_completed);
    engine.clear_completed();
    assert!(engine.snapshot().items.iter().any(|i| i.id == id));

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// On quit, `pause_all` stops an active transfer; `wait_for_active_tasks` must wait until it
// flushed its `.leanget.meta` resume metadata. A task already in post-processing is not
// cancelled and is allowed to finish within the same deadline.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_all_and_wait_for_active_tasks_flushes_a_transfer_and_lets_finalizing_finish() {
    let dir = fresh_dir("quit_flush");
    let body = payload(512 * 1024);
    let (url, slow_server) = spawn_mock_server(MockServerConfig {
        body: Arc::new(Mutex::new(body.clone())),
        etag: Arc::new(Mutex::new("\"v1\"".to_string())),
        accept_ranges: true,
        chunk_delay: Duration::from_millis(50),
        range_requests: Arc::new(AtomicUsize::new(0)),
    })
    .await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let running = wait_for_status(&mut rx, id, |s| matches!(s, DownloadStatus::Downloading)).await;

    engine.pause_all();
    {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(10)))
            .await
            .expect("waiter");
    }

    let paused = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == id)
        .cloned()
        .expect("row survives a pause");
    assert!(
        matches!(paused.status, DownloadStatus::Paused),
        "{:?}",
        paused.status
    );
    assert!(
        load_part_meta(&running.meta_path).is_some(),
        "the paused transfer must leave resume metadata behind"
    );
    engine.flush_state().expect("flush state");
    let saved = PersistedState::load_from(&dir.join("state.toml"));
    assert!(
        matches!(saved.items[0].status, DownloadStatus::Paused),
        "{:?}",
        saved.items[0].status
    );

    // Phase 1 flushed through the shutdown path, which latches
    // `final_flush_done`; phase 2 reuses this engine, so unlatch it.
    engine.final_flush_done.store(false, Ordering::SeqCst);

    // Phase 2: a finished file in post-processing must finish instead of being aborted.
    slow_server.abort();
    let finished = payload(4096);
    let (fast_url, _log, fast_server) =
        spawn_script_server(ranged_handler(finished.clone(), "")).await;
    let gate = Arc::new(PostProcessingGate::default());
    *engine.post_processing_gate.lock().expect("gate") = Some(Arc::clone(&gate));
    let id2 = engine
        .add_download(AddDownloadRequest {
            url: fast_url,
            filename: Some("finishing.bin".to_string()),
            ..Default::default()
        })
        .expect("add second");
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("post-processing reached");

    engine.pause_all();
    let waiter = {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(20)))
    };
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(!waiter.is_finished(), "post-processing is still running");

    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("returns when post-processing ends")
        .expect("waiter");
    let done = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == id2)
        .cloned()
        .expect("second row");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("target"), finished);

    fast_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-001 (external review 2026-12-06): Pause All — including the quit path in
// `main.rs`, which calls `pause_all()` + `wait_for_active_tasks` — must never abort a
// download that is already post-processing. The earlier quit test ran without an expected
// hash and without auto-extract, so it could not see the hash/extract steps being skipped.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pause_all_does_not_abort_finalizing_hash_and_extract() {
    let (dir, engine, body) = interrupted_in_post_processing("pause_finalizing_zip", true).await;
    let gate = engine
        .post_processing_gate
        .lock()
        .expect("gate")
        .clone()
        .expect("held");
    let id = engine.snapshot().items[0].id;
    assert_eq!(
        engine.snapshot().items[0].status,
        DownloadStatus::Finalizing
    );

    engine.pause_all();
    let waiter = {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(20)))
    };
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !waiter.is_finished(),
        "pause_all must not abort finalizing post-processing"
    );

    gate.release.notify_one();
    tokio::time::timeout(Duration::from_secs(10), waiter)
        .await
        .expect("waiter returns")
        .expect("waiter");

    let done = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == id)
        .cloned()
        .expect("row survives");
    assert_eq!(done.status, DownloadStatus::Completed);
    assert_eq!(
        done.sha256_verified,
        Some(true),
        "the expected SHA-256 must still be verified after pause_all"
    );
    assert_eq!(
        fs::read(dir.join("bundle").join("inner.txt")).expect("extracted entry"),
        b"inner payload",
        "auto-extract must still run after pause_all"
    );
    assert_eq!(fs::read(&done.target_path).expect("archive"), body);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

// LG-005 (engine half): the explicit Finalizing cancel aborts hash/extract
// cooperatively; the finished file stays and the row completes without them.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancel_post_processing_aborts_hash_and_extract_but_keeps_the_file() {
    let (dir, engine, body) = interrupted_in_post_processing("cancel_post", true).await;
    let gate = engine
        .post_processing_gate
        .lock()
        .expect("gate")
        .clone()
        .expect("held");
    let id = engine.snapshot().items[0].id;

    engine.cancel_post_processing(id);
    gate.release.notify_one();
    {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(10)))
            .await
            .expect("waiter");
    }

    let done = engine
        .snapshot()
        .items
        .iter()
        .find(|i| i.id == id)
        .cloned()
        .expect("row completes");
    assert_eq!(done.status, DownloadStatus::Completed);
    assert_eq!(done.sha256_verified, None, "hashing was cancelled");
    assert!(
        !dir.join("bundle").join("inner.txt").exists(),
        "extraction must not run after an explicit cancel"
    );
    assert_eq!(fs::read(&done.target_path).expect("archive"), body);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_on_disk_keeps_meta_on_metadata_error() {
    let dir = fresh_dir("finalize_meta_err");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = Some(16);
    let meta_path = item.meta_path.clone();
    // Do not create part_path so metadata() fails with NotFound.
    fs::write(&meta_path, b"meta").expect("write meta");

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (_tx, running_rx) = watch::channel(StopReason::Running);
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");
    let (_returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &running_rx,
        &|| {},
        expected_dir,
    );
    match result {
        Err(TaskAbort::Failed(msg)) => assert!(
            msg.contains("could not open part file"),
            "unexpected message: {msg}"
        ),
        _ => panic!("expected Failed on metadata error"),
    }
    assert!(
        meta_path.exists(),
        ".meta must not be deleted on metadata() error"
    );
    let _ = fs::remove_dir_all(&dir);
}

// LG-R16-001: the resume decision must use the `.part` length re-stat'ed
// after the probe, not the snapshot taken before it. A `.part` that shrinks
// or disappears between the original stat and the decision fails the gate
// (fresh-start arm discards meta + part) instead of resuming into
// zero-filled gaps.
#[tokio::test]
async fn resume_gate_uses_fresh_part_len_not_the_pre_probe_snapshot() {
    let dir = fresh_dir("resume_restat");
    let part_path = dir.join("payload.bin.leanget.part");
    fs::write(&part_path, b"0123456789").expect("write part");
    let meta = PartMeta {
        url: "https://example.com/payload.bin".to_string(),
        etag: None,
        last_modified: None,
        total_bytes: Some(10),
        supports_ranges: true,
        segments: Vec::new(),
        integrity: None,
    };
    assert!(
        resume_meta_matches_part_len(&meta, fresh_part_len_of(part_path.clone()).await),
        "untouched .part of meta length resumes"
    );
    fs::write(&part_path, b"four").expect("truncate part");
    assert!(
        !resume_meta_matches_part_len(&meta, fresh_part_len_of(part_path.clone()).await),
        "shrunk .part must not resume against the stale length"
    );
    fs::remove_file(&part_path).expect("delete part");
    assert!(
        !resume_meta_matches_part_len(&meta, fresh_part_len_of(part_path.clone()).await),
        "deleted .part must not resume"
    );
    let _ = fs::remove_dir_all(&dir);
}

// LG-R16-003: the hash/extract cancel watcher must also fire on a
// shutdown/flush gate (polled, since gates are plain atomics), while a plain
// Pause still never sets the flag (LG-001) and a later explicit cancel does.
#[tokio::test]
async fn cancel_watcher_fires_on_gate_but_not_on_pause() {
    async fn flag_within(flag: &AtomicBool, timeout: Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while std::time::Instant::now() < deadline {
            if flag.load(Ordering::SeqCst) {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        flag.load(Ordering::SeqCst)
    }

    let (tx, rx) = watch::channel(StopReason::Running);
    let flag = Arc::new(AtomicBool::new(false));
    let gate = Arc::new(AtomicBool::new(false));
    let watcher = spawn_cancel_watcher(&rx, Arc::clone(&flag), vec![Arc::clone(&gate)]);
    tx.send(StopReason::Pause).expect("send Pause");
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert!(
        !flag.load(Ordering::SeqCst),
        "Pause must never cancel post-processing (LG-001)"
    );
    gate.store(true, Ordering::SeqCst);
    assert!(
        flag_within(&flag, Duration::from_secs(2)).await,
        "a fired gate must set the cancel flag within a poll tick"
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), watcher).await;

    let (tx, rx) = watch::channel(StopReason::Running);
    let flag = Arc::new(AtomicBool::new(false));
    let watcher = spawn_cancel_watcher(&rx, Arc::clone(&flag), Vec::new());
    tx.send(StopReason::Pause).expect("send Pause");
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        !flag.load(Ordering::SeqCst),
        "Pause alone must not set the flag"
    );
    tx.send(StopReason::CancelPostProcessing)
        .expect("send explicit cancel");
    assert!(
        flag_within(&flag, Duration::from_secs(2)).await,
        "an explicit cancel after a Pause must still set the flag"
    );
    let _ = tokio::time::timeout(Duration::from_secs(2), watcher).await;
}

// LG-R16-004: a Pause claimed before finalize must publish nothing, remove
// any claim placeholder/marker, and leave .part/.meta intact.
#[tokio::test]
async fn finalize_with_pause_claimed_publishes_nothing_and_keeps_part() {
    let dir = fresh_dir("finalize_pause");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = Some(16);
    let target_path = item.target_path.clone();
    let part_path = item.part_path.clone();
    let meta_path = item.meta_path.clone();
    let marker = DownloadEngine::claim_marker_for(&target_path);
    fs::write(&part_path, b"complete payload").expect("write part");
    fs::write(&meta_path, b"meta").expect("write meta");

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (_tx, pause_rx) = watch::channel(StopReason::Pause);
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");
    let (_returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &pause_rx,
        &|| {},
        expected_dir,
    );
    assert!(
        matches!(result, Err(TaskAbort::Paused)),
        "pause during finalize must surface as Paused"
    );
    assert_eq!(
        fs::read(&part_path).expect("part read"),
        b"complete payload",
        ".part must stay intact"
    );
    assert!(meta_path.exists(), ".meta must stay intact");
    assert!(!target_path.exists(), "nothing may be published");
    assert!(!marker.exists(), "no claim marker may linger");
    let _ = fs::remove_dir_all(&dir);
}

// LG-R17-003 (RACER verifier gap): a Pause claimed after the claim (post-claim
// checkpoint, before the MOTW write) must publish nothing, remove the claim
// placeholder + marker it just created, and leave .part/.meta intact. The
// mid-claim hold needs no production hook: with a foreign file already at the
// target, the claim's dedup branch blocks in `reserved_target_names_in` on the
// state lock, which this test holds on the main thread while a second thread
// runs `finalize_on_disk`; the Pause lands before that lock is released, so the
// finalize thread can only resume into the post-claim checkpoint.
#[tokio::test]
async fn finalize_pause_claimed_after_claim_publishes_nothing_and_keeps_part() {
    let dir = fresh_dir("finalize_pause_after_claim");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = Some(16);
    let target_path = item.target_path.clone();
    let part_path = item.part_path.clone();
    let meta_path = item.meta_path.clone();
    // Foreign file at the target: `create_new` fails, no claim marker matches,
    // and the claim must deduplicate through the state lock held below.
    fs::write(&target_path, b"foreign").expect("write foreign target");
    fs::write(&part_path, b"complete payload").expect("write part");
    fs::write(&meta_path, b"meta").expect("write meta");
    let deduped_path = dir.join("payload (1).bin");
    let deduped_marker = DownloadEngine::claim_marker_for(&deduped_path);
    let target_marker = DownloadEngine::claim_marker_for(&target_path);

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (pause_tx, pause_rx) = watch::channel(StopReason::Running);
    let state = Arc::clone(&engine.state);
    let state_guard = engine.state.lock().expect("hold state lock");
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");
    let finalize = std::thread::spawn(move || {
        finalize_on_disk(
            &state,
            item,
            false,
            &shutting_down,
            &power_firing,
            &final_flush_done,
            &pause_rx,
            &|| {},
            expected_dir,
        )
    });
    // Give the finalize thread ample time to pass the initial checkpoint and
    // block inside the claim on the held state lock, then claim the Pause.
    std::thread::sleep(Duration::from_millis(500));
    pause_tx.send(StopReason::Pause).expect("send Pause");
    drop(state_guard);
    let (returned, result) = finalize.join().expect("finalize thread");

    assert!(
        matches!(result, Err(TaskAbort::Paused)),
        "pause after the claim must surface as Paused"
    );
    assert_eq!(
        returned.target_path, target_path,
        "the post-claim abort must return the pre-claim item, not the deduped claim"
    );
    assert_eq!(
        fs::read(&part_path).expect("part read"),
        b"complete payload",
        ".part must stay intact"
    );
    assert!(meta_path.exists(), ".meta must stay intact");
    assert_eq!(
        fs::read(&target_path).expect("target read"),
        b"foreign",
        "the foreign file at the target must stay untouched"
    );
    assert!(
        !deduped_path.exists(),
        "the claim placeholder for the deduped name must be removed"
    );
    assert!(
        !deduped_marker.exists(),
        "the claim marker for the deduped name must be removed"
    );
    assert!(!target_marker.exists(), "no claim marker may linger");
    let _ = fs::remove_dir_all(&dir);
}

// LG-R19-002: when the claim dedupes (foreign file at the target), the deduped
// target must be persisted to state.toml BEFORE the rename publishes it —
// the persist hook must observe .part/.meta still present and the deduped
// target still a 0-byte placeholder, and the snapshot it writes must already
// name the deduped target. A crash after that hook (rename/meta-delete window)
// then resurrects the deduped mapping, not the pre-claim one.
#[tokio::test]
async fn finalize_persists_deduped_target_before_rename() {
    let dir = fresh_dir("finalize_claim_persist");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = Some(16);
    let target_path = item.target_path.clone();
    let part_path = item.part_path.clone();
    let meta_path = item.meta_path.clone();
    let deduped_path = dir.join("payload (1).bin");
    fs::write(&target_path, b"foreign").expect("write foreign target");
    fs::write(&part_path, b"complete payload").expect("write part");
    fs::write(&meta_path, b"meta").expect("write meta");
    // Register the row the way intake would (engine_for starts empty), so the
    // persist snapshot has a row whose target the claim can rewrite.
    {
        let mut guard = engine.state.lock().expect("state lock");
        Arc::make_mut(&mut guard.items).push_front(Arc::new(item.clone()));
    }

    let before_rename = Arc::new(AtomicBool::new(false));
    let snapshot_names_deduped = Arc::new(AtomicBool::new(false));
    let real_persist = engine.state_persister.persist_callback();
    let hook = {
        let before_rename = Arc::clone(&before_rename);
        let snapshot_names_deduped = Arc::clone(&snapshot_names_deduped);
        let part_path = part_path.clone();
        let meta_path = meta_path.clone();
        let deduped_path = deduped_path.clone();
        let state_file = dir.join("state.toml");
        move || {
            before_rename.store(
                part_path.exists()
                    && meta_path.exists()
                    && fs::metadata(&deduped_path).is_ok_and(|m| m.is_file() && m.len() == 0),
                Ordering::SeqCst,
            );
            real_persist();
            snapshot_names_deduped.store(
                fs::read_to_string(&state_file).is_ok_and(|text| text.contains("payload (1).bin")),
                Ordering::SeqCst,
            );
        }
    };

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (_tx, running_rx) = watch::channel(StopReason::Running);
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");
    let (returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &running_rx,
        &hook,
        expected_dir,
    );
    assert!(result.is_ok(), "finalize must succeed");
    assert_eq!(returned.target_path, deduped_path);
    assert!(
        before_rename.load(Ordering::SeqCst),
        "persist hook must run before the rename (part/meta intact, placeholder only)"
    );
    assert!(
        snapshot_names_deduped.load(Ordering::SeqCst),
        "the pre-rename snapshot must already name the deduped target"
    );
    assert_eq!(
        fs::read(&deduped_path).expect("deduped read"),
        b"complete payload"
    );
    assert_eq!(
        fs::read(&target_path).expect("foreign read"),
        b"foreign",
        "the foreign file at the original target must stay untouched"
    );
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

// LG-R16-002: `recycle_after_extract` is computed before the extraction
// persist; a cancel claimed while held at the post-extract gate (watcher
// already aborted) must still keep the archive on disk.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recycle_is_skipped_when_cancelled_after_extract_persist() {
    let dir = fresh_dir("recycle_cancel_after_extract");
    let source = dir.join("source.bin");
    write_test_zip(&source, &[("inner.txt", b"inner payload")], &[]);
    let body = fs::read(&source).expect("zip bytes");
    let digest = crate::core::hash::compute_sha256_hex(&source).expect("digest");
    let (url, _log, _server) = spawn_script_server(ranged_handler(body.clone(), "")).await;
    let engine = engine_for(&dir, |cfg| {
        cfg.auto_extract_zip = true;
        cfg.recycle_archive_after_extract = true;
    });
    let gate = Arc::new(PostProcessingGate::default());
    *engine.post_extract_gate.lock().expect("gate") = Some(Arc::clone(&gate));
    engine
        .add_download(AddDownloadRequest {
            url,
            filename: Some("bundle.zip".to_string()),
            expected_sha256: Some(digest),
            ..Default::default()
        })
        .expect("add");
    tokio::time::timeout(Duration::from_secs(10), gate.reached.notified())
        .await
        .expect("extraction outcome persisted");

    let id = engine.snapshot().items[0].id;
    engine.cancel_post_processing(id);
    gate.release.notify_one();
    {
        let engine = Arc::clone(&engine);
        tokio::task::spawn_blocking(move || engine.wait_for_active_tasks(Duration::from_secs(10)))
            .await
            .expect("waiter");
    }

    assert!(
        dir.join("bundle").join("inner.txt").is_file(),
        "extraction itself completed before the cancel"
    );
    assert!(
        dir.join("bundle.zip").exists(),
        "archive must be kept when the cancel lands before the recycle"
    );
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn require_expected_dir_fails_cleanly_on_missing_dir_or_join_error() {
    let dir = fresh_dir("require_expected_dir");
    let missing = dir.join("does-not-exist");
    let target = missing.join("payload.bin");
    let meta = missing.join("payload.bin.leanget.meta");

    let missing_result = require_expected_dir(Ok(crate::io::win32_file::dir_identity(&missing)));
    assert!(
        matches!(missing_result, Err(TaskAbort::Failed(_))),
        "missing target folder identity must abort cleanly"
    );
    assert!(!target.exists(), "no target file may be published");
    assert!(!meta.exists(), "no inconsistent meta file may be written");

    let join_err = tokio::task::spawn_blocking(|| -> Option<crate::io::win32_file::DirIdentity> {
        panic!("simulated blocking pool failure");
    })
    .await;
    let join_result = require_expected_dir(join_err);
    assert!(
        matches!(join_result, Err(TaskAbort::Failed(_))),
        "join error while capturing dir identity must abort cleanly"
    );

    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_on_disk_disk_full_rename_cleans_claim_and_keeps_part() {
    let dir = fresh_dir("finalize_disk_full_rename");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = Some(16);
    let target_path = item.target_path.clone();
    let part_path = item.part_path.clone();
    let meta_path = item.meta_path.clone();
    let marker = DownloadEngine::claim_marker_for(&target_path);

    let part_bytes = b"complete payload";
    fs::write(&part_path, part_bytes).expect("write part");
    fs::write(&meta_path, b"meta").expect("write meta");
    let part_handle = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&part_path)
        .expect("open part for fault registration");
    let _rename_fault = rename_fault_inject::inject_rename_error(&part_handle, 112);

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (_tx, running_rx) = watch::channel(StopReason::Running);
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");

    let (_returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &running_rx,
        &|| {},
        expected_dir,
    );
    assert!(
        matches!(result, Err(TaskAbort::Failed(_))),
        "ERROR_DISK_FULL on final rename must return TaskAbort::Failed"
    );
    assert!(!target_path.exists(), "target file must not be published");
    assert!(
        !marker.exists(),
        "claim marker must be cleaned up on rename failure"
    );
    assert_eq!(
        fs::read(&part_path).expect("part read"),
        part_bytes,
        ".part must stay intact after rename failure"
    );
    assert!(
        meta_path.exists(),
        ".meta must stay intact after rename failure"
    );

    drop(part_handle);
    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_on_disk_refuses_repointed_dir_symlink() {
    let dir = fresh_dir("finalize_dir_symlink_swap");
    let dir_a = dir.join("dir_a");
    let dir_b = dir.join("dir_b");
    fs::create_dir_all(&dir_a).expect("create dir_a");
    fs::create_dir_all(&dir_b).expect("create dir_b");
    let link = dir.join("link");
    std::os::windows::fs::symlink_dir(&dir_a, &link).expect("link -> dir_a");

    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = link.join("payload.bin");
    item.part_path = link.join("payload.bin.leanget.part");
    item.meta_path = link.join("payload.bin.leanget.meta");
    item.total_bytes = Some(16);
    let part_bytes = b"complete payload";
    fs::write(&item.part_path, part_bytes).expect("write part");
    fs::write(&item.meta_path, b"meta").expect("write meta");

    // Capture the expected identity while `link` still resolves to `dir_a`.
    let expected_dir = crate::io::win32_file::dir_identity(&link).expect("dir_a identity");
    // Repoint `link` to `dir_b` before finalize runs.
    fs::remove_dir(&link).expect("remove link");
    std::os::windows::fs::symlink_dir(&dir_b, &link).expect("repoint link -> dir_b");
    assert_ne!(
        crate::io::win32_file::dir_identity(&link),
        Some(expected_dir),
        "repointed link must have a distinct directory identity"
    );

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (_tx, running_rx) = watch::channel(StopReason::Running);

    let (_returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &running_rx,
        &|| {},
        expected_dir,
    );
    assert!(
        matches!(result, Err(TaskAbort::Failed(_))),
        "repointed dir symlink must abort finalize with Failed"
    );
    assert!(
        !dir_b.join("payload.bin").exists(),
        "nothing may be published into dir_b"
    );
    assert_eq!(
        fs::read_dir(&dir_b).expect("read dir_b").count(),
        0,
        "dir_b must stay completely empty"
    );
    assert_eq!(
        fs::read(dir_a.join("payload.bin.leanget.part")).expect("read dir_a part"),
        part_bytes,
        "dir_a .part must remain intact"
    );

    drop(engine);
    let _ = fs::remove_dir(&link);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_on_disk_refuses_symlinked_part_file() {
    let dir = fresh_dir("finalize_part_symlink");
    let victim_dir = dir.join("victim");
    fs::create_dir_all(&victim_dir).expect("create victim dir");
    let victim = victim_dir.join("secret.txt");
    let victim_bytes = b"do not touch or rename me";
    fs::write(&victim, victim_bytes).expect("write victim");

    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = Some(victim_bytes.len() as u64);
    let target_path = item.target_path.clone();
    let part_path = item.part_path.clone();
    let marker = DownloadEngine::claim_marker_for(&target_path);

    std::os::windows::fs::symlink_file(&victim, &part_path).expect("plant file symlink");
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (_tx, running_rx) = watch::channel(StopReason::Running);

    let (_returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &running_rx,
        &|| {},
        expected_dir,
    );
    assert!(
        matches!(result, Err(TaskAbort::Failed(_))),
        "symlinked .part must abort finalize with Failed"
    );
    assert_eq!(
        fs::read(&victim).expect("victim read"),
        victim_bytes,
        "victim file must remain untouched and in place"
    );
    assert!(!target_path.exists(), "target file must not be published");
    assert!(!marker.exists(), "claim marker must be cleaned up");

    drop(engine);
    let _ = fs::remove_file(&part_path);
    let _ = fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn finalize_on_disk_exclusively_locked_part_without_abort_fails() {
    use std::os::windows::fs::OpenOptionsExt;
    let dir = fresh_dir("finalize_locked_no_abort");
    let engine = engine_for(&dir, |_| {});
    let mut item = item_for_hash("payload.bin");
    item.target_path = dir.join("payload.bin");
    item.part_path = dir.join("payload.bin.leanget.part");
    item.meta_path = dir.join("payload.bin.leanget.meta");
    item.total_bytes = Some(16);
    let target_path = item.target_path.clone();
    let part_path = item.part_path.clone();
    let meta_path = item.meta_path.clone();
    let marker = DownloadEngine::claim_marker_for(&target_path);

    let part_bytes = b"complete payload";
    fs::write(&part_path, part_bytes).expect("write part");
    fs::write(&meta_path, b"meta").expect("write meta");

    // Hold `.part` exclusively with no abort flag set across the full retry backoff.
    let lock_handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&part_path)
        .expect("hold part exclusively");
    let expected_dir = crate::io::win32_file::dir_identity(&dir).expect("dir identity");

    let shutting_down = Arc::new(AtomicBool::new(false));
    let power_firing = Arc::new(AtomicBool::new(false));
    let final_flush_done = Arc::new(AtomicBool::new(false));
    let (_tx, running_rx) = watch::channel(StopReason::Running);

    let (_returned, result) = finalize_on_disk(
        &engine.state,
        item,
        false,
        &shutting_down,
        &power_firing,
        &final_flush_done,
        &running_rx,
        &|| {},
        expected_dir,
    );
    drop(lock_handle);

    assert!(
        matches!(result, Err(TaskAbort::Failed(_))),
        "exclusively locked .part without abort must return Failed"
    );
    assert!(!target_path.exists(), "target file must not be published");
    assert!(!marker.exists(), "claim marker must be cleaned up");
    assert_eq!(
        fs::read(&part_path).expect("part read"),
        part_bytes,
        ".part must stay intact"
    );
    assert!(meta_path.exists(), ".meta must stay intact");

    drop(engine);
    let _ = fs::remove_dir_all(&dir);
}

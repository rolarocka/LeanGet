use super::*;

fn asset(version: &str, file_name: &str) -> VelopackAsset {
    VelopackAsset {
        // Real pending assets are rebuilt by `local_path_to_asset` with
        // `PackageId = manifest.id`; the fixtures model LeanGet's own pack.
        PackageId: "LeanGet.App".to_string(),
        Version: version.to_string(),
        Type: if file_name.contains("-delta") {
            "Delta".to_string()
        } else {
            "Full".to_string()
        },
        FileName: file_name.to_string(),
        ..Default::default()
    }
}

#[test]
fn feed_stays_on_latest_but_asset_urls_are_version_specific() {
    assert_eq!(
        feed_url("win").expect("win channel"),
        "https://github.com/rolarocka/LeanGet/releases/latest/download/releases.win.json"
    );
    assert_eq!(
        asset_url(&asset("0.1.5", "LeanGet.App-0.1.5-full.nupkg")).expect("package"),
        "https://github.com/rolarocka/LeanGet/releases/download/v0.1.5/LeanGet.App-0.1.5-full.nupkg"
    );
    // LG-007: an older delta lives in its own release, not under 'latest'.
    assert_eq!(
        asset_url(&asset("0.1.8", "LeanGet.App-0.1.8-delta.nupkg")).expect("delta"),
        "https://github.com/rolarocka/LeanGet/releases/download/v0.1.8/LeanGet.App-0.1.8-delta.nupkg"
    );
    for bad in [
        "",
        "../x.nupkg",
        "a/b.nupkg",
        "https://evil.example/x",
        ".hidden",
        "a b",
    ] {
        assert!(
            asset_url(&asset("0.1.8", bad)).is_err(),
            "{bad:?} must be rejected as a file name"
        );
    }
    for bad_version in [
        "", "0.1", "v0.1.8", "0.1.8.1", "../0.1.8", "0.1.8/x", "0.1.8-", "0.1.8-..", "a.b.c",
    ] {
        assert!(
            asset_url(&asset(bad_version, "LeanGet.App-0.1.8-delta.nupkg")).is_err(),
            "{bad_version:?} must be rejected as a version"
        );
    }
    assert!(valid_release_version("0.1.8-beta.1+build5"));
    assert!(feed_url("win/../x").is_err());
    assert!(feed_url("").is_err());
    for bad_channel in [".", "..", "win.", ".win", "win..x", "-win", "win-"] {
        assert!(feed_url(bad_channel).is_err(), "{bad_channel:?}");
    }
    assert!(feed_url(&"w".repeat(33)).is_err());
    // Asset name must match its claim: other app, wrong version, wrong type.
    let mut foreign = asset("0.1.8", "Other.App-0.1.8-full.nupkg");
    assert!(asset_url(&foreign).is_err());
    foreign.PackageId = "Other.App".to_string();
    assert!(asset_url(&foreign).is_err());
    assert!(asset_url(&asset("0.1.9", "LeanGet.App-0.1.8-full.nupkg")).is_err());
    let mut wrong_type = asset("0.1.8", "LeanGet.App-0.1.8-delta.nupkg");
    wrong_type.Type = "Full".to_string();
    assert!(asset_url(&wrong_type).is_err());
}

#[test]
fn feed_signature_verification_accepts_only_valid_offline_signatures() {
    // Fixed Ed25519 test vector over the empty message, generated independently
    // with Node's crypto (not LeanGet's key and not this code path).
    let public_key =
        decode_hex_bytes("7416456745381f5d49f1329d4c9eee67d4fdb6528a720c3642d074bbe360708a")
            .expect("vector public key");
    let signature = decode_hex_bytes(
        "ce44161f8129a40953a6624d335000f0ffbf73bc6aae33134dc5d5fe5b724477f4aa1935a512b6c80fa02db58f2198d48e0f332caf814dfc455b8a593461d809",
    )
    .expect("vector signature");
    assert!(verify_signature_with_key(b"", &signature, &public_key));
    assert!(!verify_signature_with_key(
        b"tampered",
        &signature,
        &public_key
    ));
    let mut forged = signature.clone();
    forged[0] ^= 1;
    assert!(!verify_signature_with_key(b"", &forged, &public_key));
    assert!(!verify_signature_with_key(
        b"",
        &signature[..63],
        &public_key
    ));
}

#[test]
fn pinned_feed_key_rejects_unsigned_or_forged_feeds() {
    // No valid signature for the pinned production key exists in a test: every
    // presented value must fail closed, even with a matching package SHA-256.
    assert!(verify_feed_signature(b"{\"Assets\":[]}", &[0u8; 64]).is_err());
    assert!(verify_feed_signature(b"{}", &[]).is_err());
    assert!(verify_feed_signature(b"{}", &[7u8; 63]).is_err());
}

#[test]
fn hex_signature_decoding_is_strict() {
    assert_eq!(
        decode_hex_bytes("00ff10").expect("lowercase hex"),
        vec![0, 255, 16]
    );
    assert_eq!(
        decode_hex_bytes("  00FF10\n").expect("trimmed uppercase hex"),
        vec![0, 255, 16]
    );
    assert!(decode_hex_bytes("abc").is_err(), "odd length");
    assert!(decode_hex_bytes("zz").is_err(), "non-hex");
}

#[test]
fn progress_is_clamped_to_whole_percent() {
    assert_eq!(progress_percent(0, 100), 0);
    assert_eq!(progress_percent(50, 200), 25);
    assert_eq!(progress_percent(300, 200), 100);
    assert_eq!(progress_percent(5, 0), 0);
    assert_eq!(progress_percent(u64::MAX, u64::MAX), 100);
}

#[test]
fn package_download_cap_rejects_oversized_streams() {
    assert_eq!(MAX_PACKAGE_BYTES, 128 * 1024 * 1024);
    assert!(!crate::core::update::body_over_cap(
        MAX_PACKAGE_BYTES,
        0,
        MAX_PACKAGE_BYTES
    ));
    assert!(crate::core::update::body_over_cap(
        MAX_PACKAGE_BYTES - 1,
        2,
        MAX_PACKAGE_BYTES
    ));
}

#[test]
fn package_hash_matching_is_case_insensitive_and_never_matches_empty() {
    assert!(package_hash_matches("AB12", "ab12"));
    assert!(package_hash_matches("ab12", "ab12"));
    assert!(!package_hash_matches("", ""));
    assert!(!package_hash_matches("   ", "   "));
    assert!(!package_hash_matches("ab12", "ab13"));
}

#[test]
fn apply_mode_matches_velopack_flag_order() {
    // Velopack: wait_exit_then_apply_updates(package, silent, restart, args).
    assert_eq!(ApplyMode::RestartNow.velopack_flags(), (false, true));
    assert_eq!(ApplyMode::OnExit.velopack_flags(), (true, false));
}

#[test]
fn http_errors_name_private_or_missing_release_assets() {
    let missing = http_status_error("update feed", reqwest::StatusCode::NOT_FOUND).to_string();
    assert!(missing.contains("404"), "{missing}");
    assert!(missing.contains("must be public"), "{missing}");
    let server = http_status_error(
        "update download",
        reqwest::StatusCode::INTERNAL_SERVER_ERROR,
    )
    .to_string();
    assert_eq!(
        server,
        "update download returned HTTP 500 Internal Server Error"
    );
}

#[test]
fn manager_classification_reports_a_broken_install() {
    let portable = classify_manager(Err(velopack::Error::NotInstalled("not installed".into())));
    assert!(matches!(portable, Ok(None)));
    let broken = match classify_manager(Err(velopack::Error::Other("sq.version is corrupt".into())))
    {
        Err(err) => err,
        Ok(_) => panic!("a broken install must surface"),
    };
    assert!(broken.contains("unreadable"), "{broken}");
    assert!(broken.contains("sq.version is corrupt"), "{broken}");
}

#[test]
fn feed_replay_below_the_highest_seen_version_is_refused() {
    // LG-R13-009: strict triplet only — no `v` prefix, no missing parts
    // defaulting to 0, no ignored extra components.
    assert_eq!(parse_version_tuple("0.1.8"), Some((0, 1, 8)));
    assert_eq!(parse_version_tuple("v0.1.8"), None);
    assert_eq!(parse_version_tuple("1.2"), None);
    assert_eq!(parse_version_tuple("1.2.3.4"), None);
    assert_eq!(parse_version_tuple("1"), None);
    assert_eq!(parse_version_tuple("junk"), None);
    // Prerelease/build suffix: triplet for the compare, floor never lowered.
    assert_eq!(parse_version_tuple("0.6.0-beta.1"), Some((0, 6, 0)));
    assert_eq!(parse_version_tuple("0.6.0+build5"), Some((0, 6, 0)));
    let key = |v: &str| parse_version_key(v).expect("strict version");
    assert!(check_feed_monotonic(Some(&key("0.1.7")), Some(&key("0.1.8"))).is_err());
    assert!(check_feed_monotonic(Some(&key("0.1.8")), Some(&key("0.1.8"))).is_ok());
    assert!(check_feed_monotonic(Some(&key("0.2.0")), Some(&key("0.1.8"))).is_ok());
    assert!(check_feed_monotonic(Some(&key("0.1.7")), None).is_ok());
    assert!(check_feed_monotonic(None, Some(&key("0.1.8"))).is_ok());
    // Prerelease precedence: release outranks its prereleases, and a
    // prerelease floor is not rounded up to the release.
    assert!(check_feed_monotonic(Some(&key("0.2.0-beta.1")), Some(&key("0.2.0"))).is_err());
    assert!(check_feed_monotonic(Some(&key("0.2.0")), Some(&key("0.2.0-beta.1"))).is_ok());
    assert!(check_feed_monotonic(Some(&key("0.2.0-beta.2")), Some(&key("0.2.0-beta.1"))).is_ok());
    assert!(check_feed_monotonic(Some(&key("0.2.0-beta.1")), Some(&key("0.2.0-beta.2"))).is_err());
    // Strict semver: leading zeros / oversize components are refused.
    for bad in [
        "01.2.3",
        "1.02.3",
        "1.2.03",
        "1.2.3-01",
        "1234567890.2.3",
        "1.2.3-",
        "1.2.3+",
        "1.2.3+a+b",
        "1.2.3-alpha..1",
    ] {
        assert_eq!(parse_version_key(bad), None, "{bad}");
        assert!(!valid_release_version(bad), "{bad}");
    }
    assert!(valid_release_version("1.2.3-alpha.1+001"));
    // Big numeric prerelease identifiers compare by magnitude, not overflow.
    assert_eq!(
        compare_version_keys(&key("1.0.0-99999999999999999999999"), &key("1.0.0-2")),
        std::cmp::Ordering::Greater
    );
}

fn feed_with_versions(versions: &[&str]) -> VelopackAssetFeed {
    VelopackAssetFeed {
        Assets: versions
            .iter()
            .map(|v| asset(v, &format!("LeanGet.App-{v}-full.nupkg")))
            .collect(),
    }
}

#[test]
fn corrupt_stored_highest_refuses_even_an_old_signed_feed() {
    // LG-R13-009(b): file EXISTS but corrupt => fail-closed (old signed
    // feed must not be accepted just because stored collapsed to None).
    let dir = temp_dir("replay_corrupt");
    let path = dir.join(FEED_HIGHEST_VERSION_FILE);
    std::fs::write(&path, b"not-a-version!!").expect("seed corrupt");
    let err = enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.1.7"]), &path, None)
        .expect_err("corrupt stored floor must refuse the feed");
    assert!(err.contains("refusing the feed"), "{err}");
    // A newer feed is refused too: corruption never degrades to accept-any.
    let err = enforce_feed_monotonic_with_floor(&feed_with_versions(&["9.9.9"]), &path, None)
        .expect_err("corrupt stored floor must refuse any feed");
    assert!(err.contains("refusing the feed"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn nonstrict_feed_versions_refuse_the_feed() {
    // LG-R13-009(a): 1.2.3.4 / 1.2 anywhere in the feed refuse it whole.
    let dir = temp_dir("replay_nonstrict");
    let path = dir.join(FEED_HIGHEST_VERSION_FILE);
    for bad in ["1.2.3.4", "1.2", "v1.2.3", "1"] {
        let err =
            enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.1.8", bad]), &path, None)
                .expect_err("nonstrict version must refuse the feed");
        assert!(err.contains("strict"), "{bad}: {err}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn missing_stored_highest_accepts_and_persists_then_refuses_replay() {
    // LG-R13-009(d): first seen (no file) accepts + persists; the next,
    // older feed is then refused. The embedded-floor seam is None here so
    // the stored-floor behaviour is tested in isolation.
    let dir = temp_dir("replay_first_seen");
    let path = dir.join(FEED_HIGHEST_VERSION_FILE);
    enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.2.0"]), &path, None)
        .expect("first seen");
    assert_eq!(std::fs::read_to_string(&path).expect("persisted"), "0.2.0");
    let err = enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.1.7"]), &path, None)
        .expect_err("replay below persisted floor");
    assert!(err.contains("replay refused"), "{err}");
    // A prerelease of the floor release is older than the floor: refused.
    assert!(
        enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.2.0-beta.1"]), &path, None)
            .is_err(),
        "prerelease below the release floor must be refused"
    );
    assert_eq!(std::fs::read_to_string(&path).expect("floor"), "0.2.0");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn prerelease_floor_persists_with_its_prerelease() {
    let dir = temp_dir("replay_prerelease_floor");
    let path = dir.join(FEED_HIGHEST_VERSION_FILE);
    enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.2.0-beta.1"]), &path, None)
        .expect("first seen");
    assert_eq!(
        std::fs::read_to_string(&path).expect("persisted"),
        "0.2.0-beta.1",
        "floor must not round up to the release triplet"
    );
    enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.2.0-beta.2"]), &path, None)
        .expect("newer prerelease accepted");
    assert_eq!(
        std::fs::read_to_string(&path).expect("floor"),
        "0.2.0-beta.2"
    );
    enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.2.0"]), &path, None)
        .expect("release outranks its prereleases");
    assert_eq!(std::fs::read_to_string(&path).expect("floor"), "0.2.0");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn persist_failure_blocks_offer_this_run() {
    // LG-R13-009(c): unwritable stored path (parent is a file, so the
    // atomic write cannot create its temp/parent) => Err, no offer.
    let dir = temp_dir("replay_persist_fail");
    let blocker = dir.join("blocker");
    std::fs::write(&blocker, b"x").expect("blocker file");
    let path = blocker.join(FEED_HIGHEST_VERSION_FILE);
    let err = enforce_feed_monotonic_with_floor(&feed_with_versions(&["0.2.0"]), &path, None)
        .expect_err("persist failure must block the update this run");
    assert!(err.contains("could not persist"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn development_builds_are_not_installed() {
    // Test binaries never live in a Velopack install folder.
    assert!(UpdateManager::new(NoneSource {}, None, None).is_err());
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("leanget_app_update_{tag}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn staged(version: &str, file_name: &str, sha256: &str, size: u64) -> StagedPackage {
    StagedPackage {
        version: version.to_string(),
        file_name: file_name.to_string(),
        sha256: sha256.to_string(),
        size,
    }
}

#[test]
fn pending_asset_rebuilt_by_velopack_has_no_digest() {
    // `local_path_to_asset` in velopack 1.2.161 always builds the pending asset this way.
    let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
    assert_eq!(pending.SHA256, "");
    assert_eq!(expected_staged_digest(&pending, None), None);
}

#[test]
fn staged_digest_prefers_the_recorded_feed_digest() {
    let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
    let record = staged("0.1.8", "LeanGet.App-0.1.8-full.nupkg", "AABB", 42);
    assert_eq!(
        expected_staged_digest(&pending, Some(&record)),
        Some(record)
    );
}

#[test]
fn staged_digest_ignores_records_for_other_packages() {
    let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
    let wrong_name = staged("0.1.8", "LeanGet.App-0.1.7-full.nupkg", "aabb", 42);
    let wrong_version = staged("0.1.7", "LeanGet.App-0.1.8-full.nupkg", "aabb", 42);
    assert_eq!(expected_staged_digest(&pending, Some(&wrong_name)), None);
    assert_eq!(expected_staged_digest(&pending, Some(&wrong_version)), None);
}

#[test]
fn staged_digest_never_trusts_the_pending_assets_own_digest() {
    // The pending asset is rebuilt from the local package; its SHA256
    // field is not signed-feed data and must not authorise an apply.
    let mut pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
    pending.SHA256 = "a".repeat(64);
    pending.Size = 42;
    assert_eq!(expected_staged_digest(&pending, None), None);
}

#[test]
fn staged_package_record_round_trips_through_toml() {
    let record = staged("0.1.8", "LeanGet.App-0.1.8-full.nupkg", "aabb", 42);
    let text = toml::to_string(&record).expect("serialise");
    assert_eq!(
        toml::from_str::<StagedPackage>(&text).expect("parse"),
        record
    );
}

#[test]
fn missing_package_is_reported_even_without_a_digest() {
    let dir = temp_dir("missing");
    let path = dir.join("missing.nupkg");
    let err = verify_staged_package(&path, "missing.nupkg", None).expect_err("missing package");
    assert!(err.contains("could not read"), "{err}");
}

#[test]
fn package_without_a_recorded_digest_is_refused() {
    let dir = temp_dir("no_digest");
    let path = dir.join("pkg.nupkg");
    std::fs::write(&path, b"package bytes").expect("write package");
    let err = verify_staged_package(&path, "pkg.nupkg", None).expect_err("no record, no apply");
    assert!(err.contains("refusing to apply unverified"), "{err}");
}

#[test]
fn matching_package_matches_a_case_insensitive_feed_digest() {
    let dir = temp_dir("match");
    let path = dir.join("pkg.nupkg");
    std::fs::write(&path, b"package bytes").expect("write package");
    let digest = crate::core::hash::compute_sha256_hex(&path).expect("hash");
    let size = std::fs::metadata(&path).expect("metadata").len();
    let expected = staged("0.1.8", "pkg.nupkg", &digest.to_ascii_uppercase(), size);
    assert!(verify_staged_package(&path, "pkg.nupkg", Some(&expected)).is_ok());
}

#[test]
fn tampered_package_fails_its_integrity_check() {
    let dir = temp_dir("tamper");
    let path = dir.join("pkg.nupkg");
    std::fs::write(&path, b"tampered bytes").expect("write package");
    let size = std::fs::metadata(&path).expect("metadata").len();
    let zero_digest = "0".repeat(64);
    let expected = staged("0.1.8", "pkg.nupkg", &zero_digest, size);
    let err = verify_staged_package(&path, "pkg.nupkg", Some(&expected)).expect_err("tampered");
    assert!(err.contains("integrity check"), "{err}");
}

#[test]
fn size_mismatch_is_rejected_even_when_the_digest_matches() {
    let dir = temp_dir("size");
    let path = dir.join("pkg.nupkg");
    std::fs::write(&path, b"package bytes").expect("write package");
    let digest = crate::core::hash::compute_sha256_hex(&path).expect("hash");
    let size = std::fs::metadata(&path).expect("metadata").len();
    let expected = staged("0.1.8", "pkg.nupkg", &digest, size + 1);
    let err = verify_staged_package(&path, "pkg.nupkg", Some(&expected)).expect_err("size");
    assert!(
        err.contains("bytes, but the signed feed announced"),
        "{err}"
    );
}

/// AIO P3-10: the apply-path harness around the exact rule production
/// uses. A pending asset rebuilt by Velopack carries an empty `SHA256`;
/// with no LeanGet record the package is refused, never auto-applied.
#[test]
fn apply_path_refuses_a_digestless_pending_asset_without_a_record() {
    let dir = temp_dir("harness_empty");
    let path = dir.join("LeanGet.App-0.1.8-full.nupkg");
    std::fs::write(&path, b"package bytes").expect("write package");
    let pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");

    let err = verify_staged_package_with_record(&pending, &path, None)
        .expect_err("a planted/legacy package must not be applied");
    assert!(err.contains("refusing to apply unverified"), "{err}");
}

#[test]
fn apply_path_reports_a_missing_package_even_for_a_digestless_asset() {
    let dir = temp_dir("harness_missing");
    let path = dir.join("missing.nupkg");
    let pending = asset("0.1.8", "missing.nupkg");

    let err = verify_staged_package_with_record(&pending, &path, None)
        .expect_err("a missing package must not be applied");
    assert!(err.contains("could not read"), "{err}");
}

#[test]
fn apply_path_accepts_a_package_matching_the_recorded_feed_digest() {
    let dir = temp_dir("harness_match");
    let path = dir.join("pkg.nupkg");
    std::fs::write(&path, b"package bytes").expect("write package");
    let digest = crate::core::hash::compute_sha256_hex(&path).expect("hash");
    let size = std::fs::metadata(&path).expect("metadata").len();
    let pending = asset("0.1.8", "pkg.nupkg");
    let record = staged("0.1.8", "pkg.nupkg", &digest.to_ascii_uppercase(), size);

    assert_eq!(
        verify_staged_package_with_record(&pending, &path, Some(&record)),
        Ok(())
    );
}

#[test]
fn apply_path_rejects_a_package_that_no_longer_matches_the_recorded_digest() {
    let dir = temp_dir("harness_swap");
    let path = dir.join("pkg.nupkg");
    std::fs::write(&path, b"package bytes").expect("write package");
    let size = std::fs::metadata(&path).expect("metadata").len();
    let pending = asset("0.1.8", "pkg.nupkg");
    // The signed feed announced a different package than the one now on disk.
    let record = staged("0.1.8", "pkg.nupkg", &"0".repeat(64), size);

    let err = verify_staged_package_with_record(&pending, &path, Some(&record))
        .expect_err("a swapped package must be refused");
    assert!(err.contains("integrity check"), "{err}");
}

#[test]
fn apply_path_refuses_a_record_for_another_version_or_an_empty_digest() {
    let dir = temp_dir("harness_stale_record");
    let path = dir.join("pkg.nupkg");
    std::fs::write(&path, b"package bytes").expect("write package");
    let size = std::fs::metadata(&path).expect("metadata").len();
    let pending = asset("0.1.8", "pkg.nupkg");

    // A stale record (another version) and an empty digest are both
    // "no authenticated digest for this package": refuse the apply.
    let stale = staged("0.1.7", "pkg.nupkg", &"0".repeat(64), size);
    assert!(verify_staged_package_with_record(&pending, &path, Some(&stale)).is_err());
    let empty = staged("0.1.8", "pkg.nupkg", "", size);
    assert!(verify_staged_package_with_record(&pending, &path, Some(&empty)).is_err());
}

fn staged_update(
    version: &str,
    file_name: &str,
    sha256: &str,
    size: u64,
    delta: bool,
) -> PackageUpdate {
    let target = VelopackAsset {
        PackageId: "LeanGet.App".to_string(),
        Version: version.to_string(),
        Type: "Full".to_string(),
        FileName: file_name.to_string(),
        SHA256: sha256.to_string(),
        Size: size,
        ..Default::default()
    };
    if delta {
        PackageUpdate {
            TargetFullRelease: target,
            BaseRelease: Some(VelopackAsset {
                PackageId: "LeanGet.App".to_string(),
                Version: "0.1.11".to_string(),
                Type: "Full".to_string(),
                FileName: "LeanGet.App-0.1.11-full.nupkg".to_string(),
                ..Default::default()
            }),
            DeltasToTarget: vec![VelopackAsset {
                PackageId: "LeanGet.App".to_string(),
                Version: version.to_string(),
                Type: "Delta".to_string(),
                FileName: format!("LeanGet.App-{version}-delta.nupkg"),
                ..Default::default()
            }],
            IsDowngrade: false,
        }
    } else {
        PackageUpdate {
            TargetFullRelease: target,
            BaseRelease: None,
            DeltasToTarget: Vec::new(),
            IsDowngrade: false,
        }
    }
}

#[test]
fn full_download_records_the_feed_digest_of_the_staged_bytes() {
    let feed_sha = "A".repeat(64);
    let update = staged_update(
        "0.1.12",
        "LeanGet.App-0.1.12-full.nupkg",
        &feed_sha,
        100,
        false,
    );
    let record = staged_record_from_download(&update, &feed_sha.to_ascii_lowercase(), 100)
        .expect("full download matches the feed");
    assert_eq!(record.sha256, feed_sha.to_ascii_lowercase());
    assert_eq!(record.size, 100);
    assert_eq!(record.file_name, "LeanGet.App-0.1.12-full.nupkg");
    assert_eq!(record.version, "0.1.12");
}

#[test]
fn full_download_that_differs_from_the_feed_digest_is_refused() {
    let update = staged_update(
        "0.1.12",
        "LeanGet.App-0.1.12-full.nupkg",
        &"a".repeat(64),
        100,
        false,
    );
    let err = staged_record_from_download(&update, &"b".repeat(64), 100)
        .expect_err("a full download must match the signed feed");
    assert!(err.contains("refusing to stage"), "{err}");
    let size_err = staged_record_from_download(&update, &"a".repeat(64), 101)
        .expect_err("a full download's size must match the signed feed");
    assert!(size_err.contains("refusing to stage"), "{size_err}");
}

#[test]
fn delta_download_records_the_reconstructed_package_digest() {
    // 0.1.12 observed: the delta-reconstructed full package is 8,257,957 B with SHA-256
    // 6a4616f0..., while the feed's full asset is 8,056,778 B with SHA-256 6d1c5052....
    let feed_sha = "6d1c5052".repeat(8);
    let reconstructed_sha = "6a4616f0".repeat(8);
    let update = staged_update(
        "0.1.12",
        "LeanGet.App-0.1.12-full.nupkg",
        &feed_sha,
        8_056_778,
        true,
    );
    let record = staged_record_from_download(&update, &reconstructed_sha, 8_257_957)
        .expect("a delta-reconstructed package is recorded by its measured bytes");
    assert_eq!(record.sha256, reconstructed_sha);
    assert_eq!(record.size, 8_257_957);
    assert_eq!(record.file_name, "LeanGet.App-0.1.12-full.nupkg");
    assert_eq!(record.version, "0.1.12");
}

#[test]
fn delta_fallback_full_download_keeps_the_feed_digest() {
    // Velopack falls back to downloading the full package when the delta fails; those
    // bytes match the feed digest even though the update carries a delta list.
    let feed_sha = "c".repeat(64);
    let update = staged_update(
        "0.1.12",
        "LeanGet.App-0.1.12-full.nupkg",
        &feed_sha,
        100,
        true,
    );
    let record = staged_record_from_download(&update, &feed_sha, 100)
        .expect("fallback full download matches the feed");
    assert_eq!(record.sha256, feed_sha);
    assert_eq!(record.size, 100);
}

#[test]
fn staged_record_requires_a_valid_feed_digest_and_measured_digest() {
    let update = staged_update("0.1.12", "LeanGet.App-0.1.12-full.nupkg", "", 100, true);
    let err = staged_record_from_download(&update, &"d".repeat(64), 100)
        .expect_err("a feed without a digest must not stage");
    assert!(err.contains("no valid SHA-256"), "{err}");

    let valid = staged_update(
        "0.1.12",
        "LeanGet.App-0.1.12-full.nupkg",
        &"e".repeat(64),
        100,
        true,
    );
    assert!(staged_record_from_download(&valid, "not-a-digest", 100).is_err());
}

#[test]
fn pending_asset_requires_matching_non_empty_digest_record() {
    let pending = asset("0.1.13", "LeanGet.App-0.1.13-full.nupkg");
    let good = Ok(Some(staged(
        "0.1.13",
        "LeanGet.App-0.1.13-full.nupkg",
        &"a".repeat(64),
        100,
    )));
    assert!(pending_asset_matches_record(&pending, &good));
    assert!(!pending_asset_matches_record(&pending, &Ok(None)));
    assert!(!pending_asset_matches_record(
        &pending,
        &Err("corrupt".to_string())
    ));
    let wrong_version = Ok(Some(staged(
        "0.1.12",
        "LeanGet.App-0.1.13-full.nupkg",
        &"a".repeat(64),
        100,
    )));
    assert!(!pending_asset_matches_record(&pending, &wrong_version));
    let empty_digest = Ok(Some(staged(
        "0.1.13",
        "LeanGet.App-0.1.13-full.nupkg",
        "   ",
        100,
    )));
    assert!(!pending_asset_matches_record(&pending, &empty_digest));
}

#[test]
fn checked_package_path_accepts_plain_names_and_refuses_traversal() {
    // LG-R18-005: the checked join is the only packages-dir path builder.
    let dir = temp_dir("checked_path");
    assert_eq!(
        checked_package_path(&dir, "LeanGet.App-0.1.12-full.nupkg").expect("plain name"),
        dir.join("LeanGet.App-0.1.12-full.nupkg")
    );
    for bad in [
        "",
        "../evil.nupkg",
        "..\\evil.nupkg",
        "a/b.nupkg",
        "a\\b.nupkg",
        "/evil.nupkg",
        ".hidden.nupkg",
        "a b.nupkg",
    ] {
        let err = checked_package_path(&dir, bad).expect_err("traversal must be refused");
        assert!(err.contains("invalid package name"), "{bad:?}: {err}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(windows)]
#[test]
fn checked_package_path_refuses_a_junctioned_packages_dir() {
    // LG-R18-005: a packages dir that is itself a symlink/junction (final
    // component reparse point) must refuse instead of redirecting joins.
    let dir = temp_dir("checked_path_junction");
    let real = dir.join("real_packages");
    std::fs::create_dir_all(&real).expect("real packages dir");
    let link = dir.join("packages");
    std::os::windows::fs::symlink_dir(&real, &link).expect("plant packages junction");
    let err = checked_package_path(&link, "LeanGet.App-0.1.12-full.nupkg")
        .expect_err("junctioned packages dir must be refused");
    assert!(err.contains("reparse point"), "{err}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn orphan_sweep_deletes_quarantined_and_stale_temps_but_spares_in_flight_and_fresh() {
    // LG-R18-006: aged own quarantined leftovers and stale temps go; a
    // fresh quarantine (maybe another process just created it), a foreign
    // package's quarantine and the in-flight temp are spared.
    let dir = temp_dir("orphan_sweep");
    let quarantined = dir.join("LeanGet.App-0.1.9-full.nupkg.quarantined");
    let fresh_temp = dir.join("LeanGet.App-0.1.11-full.nupkg.download");
    let in_flight_temp = dir.join("LeanGet.App-0.1.12-full.nupkg.download");
    let keep_pkg = dir.join("LeanGet.App-0.1.12-full.nupkg");
    let keep_other = dir.join("keep.txt");
    let foreign_quarantined = dir.join("Other.App-1.0.0-full.nupkg.quarantined");
    for path in [
        &quarantined,
        &fresh_temp,
        &in_flight_temp,
        &keep_pkg,
        &keep_other,
        &foreign_quarantined,
    ] {
        std::fs::write(path, b"x").expect("seed orphan sweep candidate");
    }

    let now = std::time::SystemTime::now();
    let (quarantined_deleted, stale_deleted) =
        sweep_orphan_update_artifacts(&dir, Some("LeanGet.App-0.1.12-full.nupkg"), now);
    assert_eq!((quarantined_deleted, stale_deleted), (0, 0));
    assert!(
        quarantined.exists(),
        "a fresh quarantine is spared by the age guard"
    );
    assert!(
        foreign_quarantined.exists(),
        "another app's quarantine is never swept"
    );
    assert!(
        fresh_temp.exists(),
        "a fresh '.nupkg.download' temp is spared by the age guard"
    );
    assert!(in_flight_temp.exists(), "the in-flight temp must be spared");
    assert!(keep_pkg.exists(), "a real package is never swept");
    assert!(keep_other.exists(), "unrelated files are never swept");

    // Sweeping at a later 'now' ages the fresh temp past the guard without
    // backdating any file: it is deleted, the named in-flight temp is not.
    let quarantined2 = dir.join("LeanGet.App-0.1.10-full.nupkg.quarantined");
    std::fs::write(&quarantined2, b"x").expect("seed second quarantined leftover");
    let later = now + std::time::Duration::from_secs(2 * 60 * 60);
    let (quarantined_deleted, stale_deleted) =
        sweep_orphan_update_artifacts(&dir, Some("LeanGet.App-0.1.12-full.nupkg"), later);
    assert_eq!((quarantined_deleted, stale_deleted), (2, 1));
    assert!(!fresh_temp.exists(), "a stale unrelated temp must be swept");
    assert!(!quarantined.exists(), "an aged quarantine must be swept");
    assert!(!quarantined2.exists(), "an aged quarantine must be swept");
    assert!(
        foreign_quarantined.exists(),
        "another app's quarantine is never swept, even aged"
    );
    assert!(
        in_flight_temp.exists(),
        "the in-flight temp is spared by name even when stale"
    );
    assert!(keep_pkg.exists() && keep_other.exists());

    // A missing packages dir sweeps nothing and does not fail.
    assert_eq!(
        sweep_orphan_update_artifacts(&dir.join("missing"), None, later),
        (0, 0)
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn preexisting_package_match_is_case_insensitive_and_never_matches_empty_feed() {
    let feed = "A".repeat(64);
    assert!(preexisting_package_matches_feed(&"a".repeat(64), &feed));
    assert!(preexisting_package_matches_feed(&feed, &feed));
    assert!(!preexisting_package_matches_feed(&"b".repeat(64), &feed));
    assert!(!preexisting_package_matches_feed("", ""));
    assert!(!preexisting_package_matches_feed(&"a".repeat(64), ""));
}

#[test]
fn delta_reconstruction_gate_mirrors_the_delta_branch() {
    let feed_sha = "a".repeat(64);
    let other_sha = "b".repeat(64);
    // Full download matching the feed: no manifest check (feed digest binds).
    let full = staged_update(
        "0.1.12",
        "LeanGet.App-0.1.12-full.nupkg",
        &feed_sha,
        100,
        false,
    );
    assert!(!delta_reconstruction_measured(&full, &feed_sha, 100));
    assert!(!delta_reconstruction_measured(&full, &other_sha, 100));
    // Delta update whose fallback full download matches the feed: no check.
    let delta_fallback = staged_update(
        "0.1.12",
        "LeanGet.App-0.1.12-full.nupkg",
        &feed_sha,
        100,
        true,
    );
    assert!(!delta_reconstruction_measured(
        &delta_fallback,
        &feed_sha,
        100
    ));
    // Delta update with reconstructed bytes (digest and/or size differ): check.
    assert!(delta_reconstruction_measured(
        &delta_fallback,
        &other_sha,
        100
    ));
    assert!(delta_reconstruction_measured(
        &delta_fallback,
        &feed_sha,
        101
    ));
}

#[test]
fn manifest_identity_matrix_binds_id_version_and_full_file_name() {
    let file = "LeanGet.App-0.1.12-full.nupkg";
    // Valid: manifest id/version, file name and feed all agree.
    assert!(manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        file,
        "LeanGet.App",
        "0.1.12",
        "leanget.exe",
    ));
    // Case-insensitive id matching on both comparisons.
    assert!(manifest_identity_matches(
        "leanget.app",
        "0.1.12",
        file,
        "LEANGET.APP",
        "0.1.12",
        "leanget.exe",
    ));
    // Manifest id != feed package id.
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        file,
        "Other.App",
        "0.1.12",
        "leanget.exe",
    ));
    // Manifest id == feed id, but neither is LeanGet's pinned pack id.
    assert!(!manifest_identity_matches(
        "Other.App",
        "0.1.12",
        file,
        "Other.App",
        "0.1.12",
        "leanget.exe",
    ));
    // Manifest version != feed version.
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.11",
        file,
        "LeanGet.App",
        "0.1.12",
        "leanget.exe",
    ));
    // Non-strict manifest or feed version never matches.
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1",
        file,
        "LeanGet.App",
        "0.1.12",
        "leanget.exe",
    ));
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        file,
        "LeanGet.App",
        "v0.1.12",
        "leanget.exe",
    ));
    // A delta file name is refused even when id/version agree.
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        "LeanGet.App-0.1.12-delta.nupkg",
        "LeanGet.App",
        "0.1.12",
        "leanget.exe",
    ));
    // File-name version != feed version, and unparsable file names.
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        "LeanGet.App-0.1.11-full.nupkg",
        "LeanGet.App",
        "0.1.12",
        "leanget.exe",
    ));
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        "pkg.nupkg",
        "LeanGet.App",
        "0.1.12",
        "leanget.exe",
    ));
    // Empty manifest id never matches.
    assert!(!manifest_identity_matches(
        "",
        "0.1.12",
        file,
        "LeanGet.App",
        "0.1.12",
        "leanget.exe",
    ));
    // mainExe is pinned to the shipped executable name (case-insensitive).
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        file,
        "LeanGet.App",
        "0.1.12",
        "evil.exe",
    ));
    assert!(!manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        file,
        "LeanGet.App",
        "0.1.12",
        "",
    ));
    assert!(manifest_identity_matches(
        "LeanGet.App",
        "0.1.12",
        file,
        "LeanGet.App",
        "0.1.12",
        "LEANGET.EXE",
    ));
}

#[test]
fn nuspec_fixture_parses_and_binds_to_the_feed_identity() {
    // Shape follows the vendored velopack `read_manifest_from_string` tests.
    // `mainExe` is pinned by `manifest_identity_matches` (real v1.0.0
    // nuspec shape, LG-R21-002).
    let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<package xmlns="http://schemas.microsoft.com/packaging/2010/07/nuspec.xsd">
<metadata>
<id>LeanGet.App</id>
<title>LeanGet.App</title>
<version>0.1.12</version>
<mainExe>leanget.exe</mainExe>
</metadata>
</package>"#;
    let manifest = read_manifest_from_string(xml).expect("well-formed nuspec fixture parses");
    assert_eq!(manifest.id, "LeanGet.App");
    assert!(manifest_identity_matches(
        &manifest.id,
        &manifest.version.to_string(),
        "LeanGet.App-0.1.12-full.nupkg",
        "LeanGet.App",
        "0.1.12",
        &manifest.main_exe,
    ));
    // The same bytes claiming another app must not bind to the feed.
    let forged = xml.replace("LeanGet.App", "Other.App");
    let forged_manifest = read_manifest_from_string(&forged).expect("forged fixture parses");
    assert!(!manifest_identity_matches(
        &forged_manifest.id,
        &forged_manifest.version.to_string(),
        "LeanGet.App-0.1.12-full.nupkg",
        "LeanGet.App",
        "0.1.12",
        &forged_manifest.main_exe,
    ));
}

#[test]
fn staged_digest_requires_the_pending_package_id_to_be_leanget() {
    let record = staged("0.1.8", "LeanGet.App-0.1.8-full.nupkg", "aabb", 42);
    // Exact and case-insensitive pack id match.
    let mut pending = asset("0.1.8", "LeanGet.App-0.1.8-full.nupkg");
    assert_eq!(
        expected_staged_digest(&pending, Some(&record)),
        Some(record.clone())
    );
    pending.PackageId = "leanget.app".to_string();
    assert_eq!(
        expected_staged_digest(&pending, Some(&record)),
        Some(record.clone())
    );
    // Another app's manifest, or no identity at all: no apply, record or not.
    pending.PackageId = "Other.App".to_string();
    assert_eq!(expected_staged_digest(&pending, Some(&record)), None);
    pending.PackageId = String::new();
    assert_eq!(expected_staged_digest(&pending, Some(&record)), None);
}

#[test]
fn clear_restart_intent_resets_both_intent_and_running_flags() {
    note_restart_intent();
    assert!(restart_intent_pending());
    assert!(RESTART_APPLY_RUNNING.load(Ordering::SeqCst));

    clear_restart_intent();
    assert!(!restart_intent_pending());
    assert!(!RESTART_INTENT.load(Ordering::SeqCst));
    assert!(!RESTART_APPLY_RUNNING.load(Ordering::SeqCst));
}

#[test]
fn embedded_floor_refuses_replay_after_stored_file_deletion() {
    let dir = temp_dir("replay_embedded_floor");
    let path = dir.join(FEED_HIGHEST_VERSION_FILE);
    let embedded = parse_version_key("1.2.1");
    let err =
        enforce_feed_monotonic_with_floor(&feed_with_versions(&["1.2.0"]), &path, embedded.clone())
            .expect_err("feed below embedded floor must be refused");
    assert!(err.contains("replay refused"), "{err}");
    enforce_feed_monotonic_with_floor(&feed_with_versions(&["1.2.1"]), &path, embedded)
        .expect("feed at the embedded floor is accepted");
    assert_eq!(
        effective_feed_floor(parse_version_key("9.9.9"), parse_version_key("1.2.1")),
        parse_version_key("9.9.9")
    );
    assert_eq!(
        effective_feed_floor(None, parse_version_key("1.2.1")),
        parse_version_key("1.2.1")
    );
    let _ = std::fs::remove_dir_all(&dir);
}

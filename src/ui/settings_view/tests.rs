use super::*;
use std::cell::RefCell;

#[test]
fn every_card_maps_to_a_sidebar_entry() {
    let cards = [
        ("card-download", "card-download"),
        ("card-speed", "card-download"),
        ("card-concurrency", "card-download"),
        ("card-appearance", "card-appearance"),
        ("card-close", "card-close"),
        ("card-startup", "card-close"),
        ("card-extension", "card-extension"),
        ("card-schedule", "card-schedule"),
        ("card-rules", "card-rules"),
        ("card-updates", "card-updates"),
    ];
    for (card, section) in cards {
        assert_eq!(nav_section_for(card), section, "{card}");
    }
    assert!(NAV_SECTIONS.iter().all(|(_, c)| nav_section_for(c) == *c));
}

#[test]
fn autostart_success_passes_arguments_through() {
    let calls = RefCell::new(Vec::new());
    let result = try_set_autostart(
        Ok(PathBuf::from(r"C:\app\leanget.exe")),
        true,
        false,
        |e, p, m| {
            calls.borrow_mut().push((e, p.to_path_buf(), m));
            Ok::<(), String>(())
        },
    );
    assert_eq!(result, Ok(()));
    assert_eq!(
        calls.into_inner(),
        vec![(true, PathBuf::from(r"C:\app\leanget.exe"), false)]
    );
}

#[test]
fn autostart_registry_failure_is_reported_not_swallowed() {
    let result = try_set_autostart(Ok(PathBuf::from("x.exe")), true, true, |_, _, _| {
        Err("registry error (Win32 code 5)")
    });
    let msg = result.expect_err("failure must surface");
    assert!(msg.contains("registry error (Win32 code 5)"), "{msg}");
}

#[test]
fn autostart_without_exe_path_never_touches_registry() {
    let mut touched = false;
    let result = try_set_autostart(
        Err(std::io::Error::other("no exe")),
        true,
        false,
        |_, _, _| {
            touched = true;
            Ok::<(), String>(())
        },
    );
    assert!(result.is_err());
    assert!(!touched);
}

#[test]
fn browser_setup_stops_when_registration_fails() {
    let mut offer_called = false;
    let mut dir_called = false;
    let outcome = run_browser_setup(
        || Err("missing host exe".to_string()),
        || {
            offer_called = true;
            Ok(true)
        },
        || {
            dir_called = true;
            Some(PathBuf::from("extension"))
        },
    );
    assert_eq!(
        outcome,
        BrowserSetupOutcome::RegisterFailed("missing host exe".to_string())
    );
    assert!(!offer_called);
    assert!(!dir_called);
}

#[test]
fn browser_setup_returns_offered_without_probing_extension_dir() {
    let mut dir_called = false;
    let outcome = run_browser_setup(
        || Ok(()),
        || Ok(true),
        || {
            dir_called = true;
            Some(PathBuf::from("extension"))
        },
    );
    assert_eq!(outcome, BrowserSetupOutcome::Offered);
    assert!(!dir_called);
}

#[test]
fn browser_setup_reports_offer_error() {
    let mut dir_called = false;
    let outcome = run_browser_setup(
        || Ok(()),
        || Err("registry denied".to_string()),
        || {
            dir_called = true;
            Some(PathBuf::from("extension"))
        },
    );
    assert_eq!(
        outcome,
        BrowserSetupOutcome::OfferFailed("registry denied".to_string())
    );
    assert!(!dir_called);
}

#[test]
fn browser_setup_falls_back_to_sideload_or_missing_folder() {
    let dir = PathBuf::from(r"C:\app\extension");
    let sideload = run_browser_setup(|| Ok(()), || Ok(false), || Some(dir.clone()));
    assert_eq!(sideload, BrowserSetupOutcome::Sideload(dir));

    let missing = run_browser_setup(|| Ok(()), || Ok(false), || None);
    assert_eq!(missing, BrowserSetupOutcome::ExtensionFolderMissing);
}

fn sample_reg_status(chrome: bool) -> RegistrationStatus {
    RegistrationStatus {
        manifest_path: PathBuf::from(r"C:\app\leanget-host.json"),
        manifest_exists: chrome,
        host_exe_exists: true,
        chrome_registered: chrome,
        brave_registered: false,
        edge_registered: false,
    }
}

#[test]
fn registration_probe_dedupes_in_flight_and_respects_ttl() {
    let mut probe = RegistrationProbeState::new(Duration::from_secs(2));
    let t0 = Instant::now();

    let gen1 = probe
        .begin_refresh_if_stale(t0)
        .expect("initial probe must start");
    assert_eq!(probe.begin_refresh_if_stale(t0), None);
    assert!(probe.finish_refresh(gen1, sample_reg_status(false), t0));
    assert_eq!(probe.cached(), Some(&sample_reg_status(false)));

    // Within the TTL no new probe should start.
    assert_eq!(
        probe.begin_refresh_if_stale(t0 + Duration::from_millis(1999)),
        None
    );

    // At TTL expiry a refresh starts; an unchanged result needs no repaint.
    let t1 = t0 + Duration::from_secs(2);
    let gen2 = probe
        .begin_refresh_if_stale(t1)
        .expect("stale probe must start");
    assert!(!probe.finish_refresh(gen2, sample_reg_status(false), t1));
}

#[test]
fn registration_probe_record_fresh_drops_stale_in_flight_result() {
    let mut probe = RegistrationProbeState::new(Duration::from_secs(2));
    let t0 = Instant::now();

    let stale_gen = probe
        .begin_refresh_if_stale(t0)
        .expect("background probe starts");
    let fresh = sample_reg_status(true);
    probe.record_fresh(fresh.clone(), t0 + Duration::from_millis(50));

    // The older probe finishing afterwards must neither overwrite `fresh` nor trigger repaint.
    assert!(!probe.finish_refresh(
        stale_gen,
        sample_reg_status(false),
        t0 + Duration::from_millis(100),
    ));
    assert_eq!(probe.cached(), Some(&fresh));
}

#[test]
fn format_custom_connection_budget_handles_none_presets_and_custom_values() {
    assert_eq!(cards::format_custom_connection_budget(None), None);
    assert_eq!(cards::format_custom_connection_budget(Some(0)), None);
    assert_eq!(cards::format_custom_connection_budget(Some(900)), None);
    assert_eq!(cards::format_custom_connection_budget(Some(3_600)), None);
    assert_eq!(cards::format_custom_connection_budget(Some(14_400)), None);

    assert_eq!(
        cards::format_custom_connection_budget(Some(1_800)).as_deref(),
        Some("Custom limit from config.toml: 30m (1800s)")
    );
    assert_eq!(
        cards::format_custom_connection_budget(Some(7_200)).as_deref(),
        Some("Custom limit from config.toml: 2h (7200s)")
    );
    assert_eq!(
        cards::format_custom_connection_budget(Some(75)).as_deref(),
        Some("Custom limit from config.toml: 75s")
    );
}

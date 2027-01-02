use super::*;
use crate::core::model::*;
use crate::core::test_support::*;
use std::fs;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn http_dates_outside_the_calendar_are_rejected_without_overflow() {
    assert_eq!(
        parse_imf_date_unix("Thu, 01 Jan 1970 00:00:00 GMT"),
        Some(0)
    );
    assert!(parse_imf_date_unix("Tue, 31 Dec 9999 23:59:60 GMT").is_some());
    for raw in [
        "Thu, 01 Jan 9223372036854775807 00:00:00 GMT",
        "Thu, 9223372036854775807 Jan 1970 00:00:00 GMT",
        "Thu, 00 Jan 1970 00:00:00 GMT",
        "Thu, 01 Jan 1970 9223372036854775807:00:00 GMT",
        "Thu, 01 Jan 1970 00:60:00 GMT",
        "Thu, 01 Jan 1970 00:00:-1 GMT",
    ] {
        assert_eq!(parse_imf_date_unix(raw), None, "{raw}");
    }
}

#[test]
fn rate_limit_delay_backs_off_and_honors_retry_after() {
    let secs = |n| Some(Duration::from_secs(n));
    assert_eq!(rate_limit_delay(None, 0), Duration::from_secs(5));
    assert_eq!(rate_limit_delay(None, 1), Duration::from_secs(10));
    assert_eq!(rate_limit_delay(None, 3), Duration::from_secs(40));
    assert_eq!(rate_limit_delay(None, 4), Duration::from_secs(60));
    assert_eq!(rate_limit_delay(None, 50), Duration::from_secs(60));
    assert_eq!(rate_limit_delay(secs(90), 0), Duration::from_secs(90));
}

#[test]
fn rate_limited_probe_errors_are_recognized_by_status_prefix() {
    assert!(is_rate_limited_probe_error("HTTP 429 Too Many Requests"));
    assert!(is_rate_limited_probe_error(
        "HTTP 503 Service Unavailable (Cloudflare/anti-bot block)"
    ));
    assert!(!is_rate_limited_probe_error("HTTP 404 Not Found"));
    assert!(!is_rate_limited_probe_error("HTTP 401 Unauthorized"));
    assert!(!is_rate_limited_probe_error("connection reset by peer"));
}

// LG-R13-002: the later probe total wins over the stale HEAD Content-Length.
#[test]
fn probe_merge_prefers_the_fresher_probe_total() {
    let head = ProbeResult {
        final_url: "http://x/f".into(),
        total_bytes: Some(111_000),
        supports_ranges: false,
        etag: Some("\"head\"".into()),
        last_modified: None,
        date: None,
        content_disposition: None,
        content_type: None,
    };
    let probe = ProbeResult {
        final_url: "http://x/f".into(),
        total_bytes: Some(100_000),
        supports_ranges: false,
        etag: Some("\"probe\"".into()),
        last_modified: None,
        date: None,
        content_disposition: None,
        content_type: None,
    };
    let merged = merge_probe_results(head.clone(), probe);
    assert_eq!(merged.total_bytes, Some(100_000));
    // Identity conflict (validator + total disagree): the GET identity
    // wins wholesale, never HEAD's validator with the GET's total.
    assert_eq!(merged.etag.as_deref(), Some("\"probe\""));
    // A probe without a total keeps the HEAD one.
    let merged = merge_probe_results(
        head,
        ProbeResult {
            total_bytes: None,
            ..probe_no_total()
        },
    );
    assert_eq!(merged.total_bytes, Some(111_000));
}

fn probe_no_total() -> ProbeResult {
    ProbeResult {
        final_url: "http://x/f".into(),
        total_bytes: None,
        supports_ranges: false,
        etag: None,
        last_modified: None,
        date: None,
        content_disposition: None,
        content_type: None,
    }
}

#[test]
fn ipv4_policy_matches_registry_entries_and_longest_prefix_exceptions() {
    use IpAddressClass::{Blocked, ExplicitLan, Public};

    let cases = [
        ("0.1.2.3", Blocked),
        ("10.0.0.1", ExplicitLan),
        ("100.64.0.1", Blocked),
        ("127.0.0.1", ExplicitLan),
        ("169.254.1.1", ExplicitLan),
        ("172.16.0.1", ExplicitLan),
        ("192.0.0.1", Blocked),
        ("192.0.0.8", Blocked),
        ("192.0.0.9", Public),
        ("192.0.0.10", Public),
        ("192.0.0.11", Blocked),
        ("192.0.0.170", Blocked),
        ("192.0.2.1", Blocked),
        ("192.31.196.1", Public),
        ("192.52.193.1", Public),
        ("192.88.99.1", Blocked),
        ("192.168.1.1", ExplicitLan),
        ("192.175.48.1", Public),
        ("198.17.255.255", Public),
        ("198.18.0.0", Blocked),
        ("198.19.255.255", Blocked),
        ("198.20.0.0", Public),
        ("198.51.100.1", Blocked),
        ("203.0.113.1", Blocked),
        ("223.255.255.1", Public),
        ("224.0.0.1", Blocked),
        ("239.1.1.1", Blocked),
        ("240.0.0.1", Blocked),
        ("255.255.255.255", Blocked),
        ("8.8.8.8", Public),
    ];
    for (raw, expected) in cases {
        let address = raw.parse().expect("valid IPv4 literal");
        assert_eq!(classify_ip_address(address), expected, "{raw}");
    }
}

#[test]
fn ipv4_prefix_helper_handles_zero_and_invalid_prefixes() {
    let address = std::net::Ipv4Addr::new(192, 0, 2, 1);
    assert!(ipv4_in_prefix(address, std::net::Ipv4Addr::UNSPECIFIED, 0));
    assert!(!ipv4_in_prefix(
        address,
        std::net::Ipv4Addr::new(192, 0, 2, 0),
        33
    ));
}

#[test]
fn ipv6_policy_matches_registry_entries_and_longest_prefix_exceptions() {
    use IpAddressClass::{Blocked, ExplicitLan, Public};

    let cases = [
        ("::", Blocked),
        ("::1", ExplicitLan),
        ("::2", Blocked),
        ("::ffff:10.0.0.1", ExplicitLan),
        ("::ffff:8.8.8.8", Public),
        ("::ffff:0:10.0.0.1", ExplicitLan),
        ("64:ff9b::10.0.0.1", Blocked),
        ("64:ff9b::8.8.8.8", Public),
        ("64:ff9b:1::1", Blocked),
        ("100::1", Blocked),
        ("100:0:0:1::1", Blocked),
        ("2001::1", Blocked),
        ("2001:0::1", Blocked),
        ("2001:1::1", Public),
        ("2001:1::2", Public),
        ("2001:1::3", Public),
        ("2001:2::1", Blocked),
        ("2001:3::1", Public),
        ("2001:4:112::1", Public),
        ("2001:10::1", Blocked),
        ("2001:20::1", Public),
        ("2001:30::1", Public),
        ("2001:db8::1", Blocked),
        ("2002::1", Blocked),
        ("2620:4f:8000::1", Public),
        ("3fff::1", Blocked),
        ("5f00::1", Blocked),
        ("fc00::1", ExplicitLan),
        ("fe80::1", ExplicitLan),
        ("fec0::1", Blocked),
        ("ff02::1", Blocked),
        ("2606:4700:4700::1111", Public),
    ];
    for (raw, expected) in cases {
        let address = raw.parse().expect("valid IPv6 literal");
        assert_eq!(classify_ip_address(address), expected, "{raw}");
    }
}

#[test]
fn ipv4_registry_prefix_edges_are_classified() {
    use IpAddressClass::{Blocked, ExplicitLan, Public};

    let prefixes = [
        ("0.0.0.0", 8, Blocked),
        ("10.0.0.0", 8, ExplicitLan),
        ("100.64.0.0", 10, Blocked),
        ("127.0.0.0", 8, ExplicitLan),
        ("169.254.0.0", 16, ExplicitLan),
        ("172.16.0.0", 12, ExplicitLan),
        ("192.0.0.0", 24, Blocked),
        ("192.0.0.0", 29, Blocked),
        ("192.0.0.8", 32, Blocked),
        ("192.0.0.9", 32, Public),
        ("192.0.0.10", 32, Public),
        ("192.0.0.170", 32, Blocked),
        ("192.0.0.171", 32, Blocked),
        ("192.0.2.0", 24, Blocked),
        ("192.31.196.0", 24, Public),
        ("192.52.193.0", 24, Public),
        ("192.88.99.0", 24, Blocked),
        ("192.88.99.2", 32, Blocked),
        ("192.168.0.0", 16, ExplicitLan),
        ("192.175.48.0", 24, Public),
        ("198.18.0.0", 15, Blocked),
        ("198.51.100.0", 24, Blocked),
        ("203.0.113.0", 24, Blocked),
        ("224.0.0.0", 4, Blocked),
        ("240.0.0.0", 4, Blocked),
        ("255.255.255.255", 32, Blocked),
    ];
    for (raw, prefix, expected) in prefixes {
        let network = raw.parse::<std::net::Ipv4Addr>().expect("network");
        let shift = 32 - prefix;
        let mask = u32::MAX << shift;
        let first = u32::from(network) & mask;
        let last = first | !mask;
        for value in [first, last] {
            let address = std::net::Ipv4Addr::from(value);
            assert_eq!(
                classify_ip_address(std::net::IpAddr::V4(address)),
                expected,
                "{raw}/{prefix} edge {address}"
            );
        }
    }
}

#[test]
fn ipv6_registry_prefix_edges_are_classified() {
    use IpAddressClass::{Blocked, ExplicitLan, Public};

    let prefixes = [
        ("::", 128, Blocked),
        ("::1", 128, ExplicitLan),
        ("::ffff:0:0", 96, Blocked),
        ("64:ff9b:1::", 48, Blocked),
        ("100::", 64, Blocked),
        ("100:0:0:1::", 64, Blocked),
        ("2001::", 23, Blocked),
        ("2001::", 32, Blocked),
        ("2001:1::1", 128, Public),
        ("2001:1::2", 128, Public),
        ("2001:1::3", 128, Public),
        ("2001:2::", 48, Blocked),
        ("2001:3::", 32, Public),
        ("2001:4:112::", 48, Public),
        ("2001:10::", 28, Blocked),
        ("2001:20::", 28, Public),
        ("2001:30::", 28, Public),
        ("2001:db8::", 32, Blocked),
        ("2002::", 16, Blocked),
        ("2620:4f:8000::", 48, Public),
        ("3fff::", 20, Blocked),
        ("5f00::", 16, Blocked),
        ("fc00::", 7, ExplicitLan),
        ("fe80::", 10, ExplicitLan),
        ("fec0::", 10, Blocked),
        ("ff00::", 8, Blocked),
    ];
    for (raw, prefix, expected) in prefixes {
        let network = raw.parse::<std::net::Ipv6Addr>().expect("network");
        let shift = 128 - prefix;
        let mask = u128::MAX << shift;
        let first = u128::from(network) & mask;
        let last = first | !mask;
        for value in [first, last] {
            let address = std::net::Ipv6Addr::from(value);
            assert_eq!(
                classify_ip_address(std::net::IpAddr::V6(address)),
                expected,
                "{raw}/{prefix} edge {address}"
            );
        }
    }
}

#[test]
fn private_host_helper_keeps_local_names_and_rejects_non_public_literals() {
    for host in [
        "localhost",
        "nas.local",
        "nas.home.arpa",
        "10.0.0.1",
        "127.0.0.1",
        "169.254.1.1",
        "fc00::1",
        "fe80::1",
        "100.64.0.1",
        "192.0.2.1",
        "198.18.0.1",
        "2001:2::1",
        "3fff::1",
    ] {
        assert!(
            is_private_or_linklocal_host(host),
            "{host} must be non-public"
        );
    }
    for host in [
        "8.8.8.8",
        "192.0.0.9",
        "192.31.196.1",
        "2001:20::1",
        "example.com",
    ] {
        assert!(
            !is_private_or_linklocal_host(host),
            "{host} must stay public"
        );
    }
}

#[test]
fn single_label_lan_destinations_do_not_weaken_redirect_classification() {
    assert!(!is_explicit_lan_destination(""));
    assert!(is_explicit_lan_destination("nas"));
    assert!(is_explicit_lan_destination("nas.home.arpa"));
    assert!(!is_explicit_lan_destination("local"));
    assert!(!is_explicit_lan_destination("2606:4700:4700::1111"));
    assert!(!is_explicit_lan_destination("[2606:4700:4700::1111]"));
    assert!(!is_explicit_lan_destination("fe00::1"));

    // Single-label names are permitted for explicit initial LAN destinations,
    // but never exempted from the public-to-private redirect guard.
    assert!(!is_private_or_linklocal_host("nas"));
    assert!(!is_private_or_linklocal_host("notlocalhost"));
    let public = Url::parse("https://example.com/start").expect("public origin");
    for target in ["nas", "notlocalhost"] {
        let target_url = Url::parse(&format!("http://{target}/file.bin")).expect("LAN target");
        assert_eq!(
            redirect_private_host_rejection(&public, &target_url).as_deref(),
            Some(target)
        );
    }
}

#[test]
fn retry_after_allows_up_to_two_minutes() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(reqwest::header::RETRY_AFTER, "90".parse().unwrap());
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(90)));
    headers.insert(reqwest::header::RETRY_AFTER, "9999".parse().unwrap());
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(120)));
}

#[test]
fn retry_after_parses_imf_fixdate_and_clamps() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::RETRY_AFTER,
        "Wed, 01 Jan 2098 00:00:00 GMT".parse().unwrap(),
    );
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(120)));
    headers.insert(
        reqwest::header::RETRY_AFTER,
        "Thu, 01 Jan 1970 00:00:00 GMT".parse().unwrap(),
    );
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(1)));
}

#[test]
fn cloudflare_statuses_carry_an_actionable_hint() {
    let mut challenged = reqwest::header::HeaderMap::new();
    challenged.insert("cf-mitigated", "challenge".parse().unwrap());
    let msg = describe_status(StatusCode::FORBIDDEN, &challenged);
    assert!(msg.contains("Cloudflare browser challenge"), "{msg}");

    let mut cloudflare = reqwest::header::HeaderMap::new();
    cloudflare.insert(reqwest::header::SERVER, "cloudflare".parse().unwrap());
    let msg = describe_status(StatusCode::SERVICE_UNAVAILABLE, &cloudflare);
    assert!(msg.contains("anti-bot"), "{msg}");

    let plain = describe_status(StatusCode::NOT_FOUND, &reqwest::header::HeaderMap::new());
    assert_eq!(plain, "HTTP 404 Not Found");
}

#[test]
fn attachment_disposition_matches_the_type_token_not_a_filename() {
    assert!(is_attachment_disposition("attachment"));
    assert!(is_attachment_disposition("ATTACHMENT; filename=\"x.bin\""));
    assert!(!is_attachment_disposition(
        "inline; filename=\"attachment_123\""
    ));
    assert!(!is_attachment_disposition("inline"));
}

#[test]
fn header_value_validation_rejects_crlf_and_controls() {
    assert!(header_value_is_valid("Mozilla/5.0 (Windows) LeanGet"));
    assert!(header_value_is_valid("sid=abc; theme=dark"));
    assert!(!header_value_is_valid("bad\r\nInjected: yes"));
    assert!(!header_value_is_valid("bad\u{7f}value"));
    assert!(!header_value_is_valid("bad\u{0}value"));
}

#[test]
fn origin_policy_helpers_are_strict_and_origin_only_for_cross_origin_referrers() {
    assert!(same_origin(
        "http://example.com/a",
        "http://example.com:80/b"
    ));
    assert!(same_origin(
        "https://example.com/a",
        "https://example.com/b"
    ));
    assert!(!same_origin(
        "http://example.com/a",
        "https://example.com/a"
    ));
    assert!(!same_origin(
        "http://example.com/a",
        "http://example.com:8080/a"
    ));
    assert!(!same_origin("not a url", "http://example.com/a"));

    assert_eq!(
        referer_for_request(
            "https://example.com/page?token=SECRET",
            "https://example.com/file"
        ),
        Some("https://example.com/page?token=SECRET".to_string())
    );
    assert_eq!(
        referer_for_request(
            "https://example.com/page?token=SECRET",
            "https://cdn.example.net/file"
        ),
        Some("https://example.com".to_string())
    );
    // A fragment is never forwarded, even same-origin.
    assert_eq!(
        referer_for_request(
            "https://example.com/page#token=SECRET",
            "https://example.com/file"
        ),
        Some("https://example.com/page".to_string())
    );
}

// A stop-watch transition that does not stop transfers (Running,
// CancelPostProcessing) must not fail an in-flight request.
#[tokio::test]
async fn send_with_cancel_ignores_non_stopping_transitions() {
    use crate::core::engine::StopReason;
    let dir = fresh_dir("send_cancel_transitions");
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| {
        vec![
            Step::Sleep(Duration::from_millis(400)),
            Step::Write(head_ok(0, "")),
        ]
    }))
    .await;
    let engine = engine_for(&dir, |_| {});
    let (tx, rx) = tokio::sync::watch::channel(StopReason::Running);
    let request = engine.transfer_http_client().get(&url);
    let task = {
        let engine = Arc::clone(&engine);
        tokio::spawn(async move { engine.send_with_cancel_redirectless(request, &rx).await })
    };
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = tx.send_replace(StopReason::CancelPostProcessing);
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _ = tx.send_replace(StopReason::Running);
    match task.await.expect("send task") {
        Ok(resp) => assert_eq!(resp.status(), StatusCode::OK),
        Err(_) => panic!("non-stopping transitions must not fail the request"),
    }
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-019: URL userinfo credentials are extracted into a memory-only Authorization
// header value and stripped from the URL that gets persisted.
#[test]
fn strip_url_userinfo_extracts_credentials_and_cleans_the_url() {
    let mut parsed = Url::parse("https://user:p%40ss@127.0.0.1:1/x.bin").expect("parse");
    let header = strip_url_userinfo(&mut parsed);
    assert_eq!(parsed.as_str(), "https://127.0.0.1:1/x.bin");
    assert_eq!(header.as_deref(), Some("Basic dXNlcjpwQHNz"));
    assert!(!parsed.as_str().contains("user"));

    let mut plain = Url::parse("https://127.0.0.1:1/x.bin").expect("parse");
    assert_eq!(strip_url_userinfo(&mut plain), None);
    assert_eq!(plain.as_str(), "https://127.0.0.1:1/x.bin");

    let (clean, auth) = sanitize_stored_url("https://user:pass@example.com/a.zip");
    assert_eq!(clean, "https://example.com/a.zip");
    assert_eq!(auth.as_deref(), Some("Basic dXNlcjpwYXNz"));
    assert_eq!(
        strip_url_userinfo_str("https://user:pass@example.com/page"),
        "https://example.com/page"
    );
}

// Basic-auth decode order: the url parser splits username/password on the first
// unencoded ':' BEFORE either side is percent-decoded, so an encoded separator
// (%3A) inside a component can never become a spurious split, and non-UTF8
// password bytes cannot corrupt the username.
#[test]
fn basic_auth_splits_before_decoding_percent_encoded_separators() {
    let mut parsed = Url::parse("https://user%3Aname:pass@127.0.0.1:1/x.bin").expect("parse");
    assert_eq!(
        strip_url_userinfo(&mut parsed).as_deref(),
        Some("Basic dXNlcjpuYW1lOnBhc3M="),
        "username user%3Aname must decode to user:name, not split there"
    );

    let mut parsed = Url::parse("https://user:p%3Ass@127.0.0.1:1/x.bin").expect("parse");
    assert_eq!(
        strip_url_userinfo(&mut parsed).as_deref(),
        Some("Basic dXNlcjpwOnNz"),
        "password p%3Ass must stay password and decode to p:ss"
    );

    let mut parsed = Url::parse("https://user:p%FFss@127.0.0.1:1/x.bin").expect("parse");
    assert_eq!(
        strip_url_userinfo(&mut parsed).as_deref(),
        // base64("user:p\xffss"): the raw credential byte, not U+FFFD.
        Some("Basic dXNlcjpw/3Nz"),
        "a non-UTF8 password byte reaches the Basic value unchanged"
    );
}

// Fallback redaction for URLs the parser rejects: userinfo is masked (including
// scheme-relative forms) and the fragment is dropped, like the parsed path.
#[test]
fn fallback_redaction_masks_userinfo_and_drops_the_fragment() {
    assert_eq!(
        redact_url_userinfo_fallback("https://user:pass@example.com/a.zip#download"),
        "https://***@example.com/a.zip"
    );
    assert_eq!(
        redact_url_userinfo_fallback("//user:pass@example.com/a.zip#download"),
        "//***@example.com/a.zip"
    );
    assert_eq!(
        redact_url_userinfo_fallback("https://example.com/a.zip#download"),
        "https://example.com/a.zip",
        "no userinfo: only the fragment goes"
    );
    assert_eq!(
        redact_url_userinfo_fallback("https://example.com/pa@th.zip#download"),
        "https://example.com/pa@th.zip",
        "an @ in the path is not userinfo"
    );
    assert_eq!(redact_url_userinfo_fallback("not a url"), "not a url");

    // Scheme-less credentials (referrer ingestion / legacy state scrub) are masked too.
    assert_eq!(
        redact_url_userinfo_fallback("user:pass@host/path#frag"),
        "***@host/path"
    );
    // A literal @ inside the password: mask up to the LAST @ in the authority segment.
    assert_eq!(
        redact_url_userinfo_fallback("https://user:p@ss@host/a.zip"),
        "https://***@host/a.zip"
    );
    // An @ that only appears after '?' or '/' is not userinfo: untouched.
    assert_eq!(
        redact_url_userinfo_fallback("https://host?user@x"),
        "https://host?user@x"
    );
    assert_eq!(
        redact_url_userinfo_fallback("host/pa@th#frag"),
        "host/pa@th"
    );

    // Through the stored-URL path: an out-of-range port makes the parser reject the
    // input, so the fallback must still mask the credentials and drop the fragment.
    let (clean, auth) = sanitize_stored_url("https://user:pass@example.com:99999/a.zip#dl");
    assert_eq!(clean, "https://***@example.com:99999/a.zip");
    assert_eq!(auth, None);
}

#[test]
fn stored_url_canonicalization_strips_fragment_userinfo_and_defaults() {
    // AIO P3-7: one canonical form for ingestion, duplicate lookup and the clipboard chip.
    assert_eq!(
        sanitize_stored_url("https://Example.COM:443/a.zip#download").0,
        "https://example.com/a.zip"
    );
    assert_eq!(
        sanitize_stored_url("https://example.com#download").0,
        "https://example.com/"
    );
    assert_eq!(
        canonical_url("https://user:pw@Example.com:443#download").as_deref(),
        Some("https://example.com/")
    );
    assert_eq!(
        canonical_url("  https://example.com/a.zip  ").as_deref(),
        Some("https://example.com/a.zip")
    );
    assert_eq!(canonical_url("not a url"), None);
    // Legacy/unparseable stored values keep their old passthrough form.
    assert_eq!(sanitize_stored_url("not a url").0, "not a url");
}

// LG-R16-006: the byte-scan fast path returns already-canonical URLs
// byte-identical, and every non-canonical spelling still falls through to
// the full parse (same output as before the fast path existed).
#[test]
fn stored_url_fast_path_keeps_canonical_and_defers_everything_else_to_parse() {
    // Canonical inputs: byte-identical output, no auth header. `@` in the
    // path/query is not userinfo, so it stays on the fast path.
    for raw in [
        "https://example.com/a.zip",
        "http://example.com:8080/a.zip",
        "https://example.com/",
        "https://example.com/pa@th.zip?user@x",
        "https://127.0.0.1:8443/a%20b.zip",
        "https://sub.example.co.uk/deep/file.tar.gz?x=1&y=2",
    ] {
        assert!(is_already_canonical_stored_url(raw), "fast path: {raw}");
        assert_eq!(sanitize_stored_url(raw), (raw.to_string(), None), "{raw}");
    }

    // Uppercase scheme/host, explicit default ports, fragments and userinfo
    // are not canonical: the parse path folds/strips them as before.
    for raw in [
        "HTTPS://example.com/a.zip",
        "https://Example.COM/a.zip",
        "http://example.com:80/a.zip",
        "https://example.com:443/a.zip",
        "https://example.com/a.zip#download",
        "https://user:pass@example.com/a.zip",
    ] {
        assert!(!is_already_canonical_stored_url(raw), "parse path: {raw}");
    }
    assert_eq!(
        sanitize_stored_url("HTTPS://example.com/a.zip").0,
        "https://example.com/a.zip"
    );
    assert_eq!(
        sanitize_stored_url("https://Example.COM/a.zip").0,
        "https://example.com/a.zip"
    );
    assert_eq!(
        sanitize_stored_url("http://example.com:80/a.zip").0,
        "http://example.com/a.zip"
    );
    assert_eq!(
        sanitize_stored_url("https://example.com/a.zip#download").0,
        "https://example.com/a.zip"
    );
    let (clean, auth) = sanitize_stored_url("https://user:pass@example.com/a.zip");
    assert_eq!(clean, "https://example.com/a.zip");
    assert_eq!(auth.as_deref(), Some("Basic dXNlcjpwYXNz"));

    // Parser-normalized spellings the scan must not fast-return: empty path,
    // dot segments, and leading-zero ports.
    assert!(!is_already_canonical_stored_url("https://example.com"));
    assert_eq!(
        sanitize_stored_url("https://example.com").0,
        "https://example.com/"
    );
    assert!(!is_already_canonical_stored_url(
        "https://example.com/a/../b.zip"
    ));
    assert_eq!(
        sanitize_stored_url("https://example.com/a/../b.zip").0,
        "https://example.com/b.zip"
    );
    assert!(!is_already_canonical_stored_url(
        "https://example.com:0443/a.zip"
    ));
    assert_eq!(
        sanitize_stored_url("https://example.com:0443/a.zip").0,
        "https://example.com/a.zip"
    );
}

#[test]
fn resume_requires_a_strong_validator() {
    let base_meta = PartMeta {
        url: "https://example.com/file.bin".to_string(),
        etag: None,
        last_modified: None,
        total_bytes: Some(1024),
        supports_ranges: true,
        segments: Vec::new(),
        integrity: None,
    };
    let probe = ProbeResult {
        final_url: "https://example.com/file.bin".to_string(),
        total_bytes: Some(1024),
        supports_ranges: true,
        etag: None,
        last_modified: None,
        date: None,
        content_disposition: None,
        content_type: None,
    };

    assert!(!validators_match(&base_meta, &probe));
    assert!(!validators_match(
        &PartMeta {
            etag: Some("W/\"v1\"".to_string()),
            ..base_meta.clone()
        },
        &ProbeResult {
            etag: Some("W/\"v1\"".to_string()),
            ..probe.clone()
        },
    ));
    assert!(validators_match(
        &PartMeta {
            etag: Some("\"v1\"".to_string()),
            ..base_meta.clone()
        },
        &ProbeResult {
            etag: Some("\"v1\"".to_string()),
            ..probe.clone()
        },
    ));
    assert!(validators_match(
        &PartMeta {
            etag: Some("W/\"v1\"".to_string()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
            ..base_meta.clone()
        },
        &ProbeResult {
            etag: Some("W/\"v1\"".to_string()),
            last_modified: Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string()),
            ..probe
        },
    ));
}

#[test]
fn lm_only_resume_requires_a_usable_if_range_validator() {
    let lm = "Wed, 01 Jan 2025 00:00:00 GMT";
    let meta = PartMeta {
        url: "https://example.com/file.bin".to_string(),
        etag: None,
        last_modified: Some(lm.to_string()),
        total_bytes: Some(1024),
        supports_ranges: true,
        segments: Vec::new(),
        integrity: None,
    };
    let probe_with_date = |date: &str| ProbeResult {
        final_url: "https://example.com/file.bin".to_string(),
        total_bytes: Some(1024),
        supports_ranges: true,
        etag: None,
        last_modified: Some(lm.to_string()),
        date: Some(date.to_string()),
        content_disposition: None,
        content_type: None,
    };

    // Date == Last-Modified: no strong validator exists, so If-Range cannot be sent and a
    // same-second replacement could be spliced into the old offsets. Resume is refused.
    assert!(!can_resume_meta(&meta, &probe_with_date(lm)));
    // Date at least one second newer: Last-Modified is a usable If-Range validator.
    assert!(can_resume_meta(
        &meta,
        &probe_with_date("Wed, 01 Jan 2025 00:00:05 GMT")
    ));
    // A matching strong ETag authorizes resume regardless of the dates.
    let etag_meta = PartMeta {
        etag: Some("\"v1\"".to_string()),
        ..meta.clone()
    };
    let mut etag_probe = probe_with_date(lm);
    etag_probe.etag = Some("\"v1\"".to_string());
    assert!(can_resume_meta(&etag_meta, &etag_probe));
}

// LG-01: a redirect to another origin must not receive the original origin's cookies or a
// full referrer containing page tokens.
#[tokio::test]
async fn cross_origin_redirect_does_not_forward_cookies_or_full_referrer() {
    let dir = fresh_dir("cookie_origin_cross");
    let body = payload(2048);
    let body_for_handler = body.clone();
    let (target_url, target_log, target_server) = spawn_script_server(Arc::new(move |req| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            vec![Step::Write(head_ok(body_for_handler.len(), ""))]
        } else {
            vec![
                Step::Write(head_ok(body_for_handler.len(), "")),
                Step::Write(body_for_handler.clone()),
            ]
        }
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

    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            // Signed download URL: its query must not reach the redirect target either.
            url: format!("{source_url}?sig=SIGNED"),
            cookies: Some("sid=SECRET".to_string()),
            referrer: Some("https://source.example/page?token=SECRET".to_string()),
            ..Default::default()
        })
        .expect("add");

    let done = wait_within(&mut rx, id, is_final, 10)
        .await
        .expect("redirect download final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read target"), body);

    let get = target_log
        .lock()
        .expect("target log")
        .iter()
        .find(|r| r.method.eq_ignore_ascii_case("GET"))
        .cloned()
        .expect("GET reached redirect target");
    assert_eq!(
        get.header("cookie"),
        None,
        "cookie leaked to redirect target"
    );
    assert_eq!(
        get.header("referer"),
        Some("https://source.example"),
        "cross-origin referrer must be origin-only"
    );
    // Every request at the target, including the redirected probe HEAD, is checked.
    for req in target_log.lock().expect("target log").iter() {
        let referer = req.header("referer").unwrap_or_default();
        assert!(
            !referer.contains("SECRET") && !referer.contains("SIGNED"),
            "{} leaked referrer {referer:?}",
            req.method
        );
        assert_eq!(req.header("cookie"), None, "{} leaked cookie", req.method);
    }

    source_server.abort();
    target_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// Control for LG-01: same-origin downloads still receive cookies and the full referrer.
#[tokio::test]
async fn same_origin_download_still_sends_cookies_and_referrer() {
    let dir = fresh_dir("cookie_origin_same");
    let body = payload(2048);
    let body_for_handler = body.clone();
    let (url, log, server) = spawn_script_server(Arc::new(move |req| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            vec![Step::Write(head_ok(body_for_handler.len(), ""))]
        } else {
            vec![
                Step::Write(head_ok(body_for_handler.len(), "")),
                Step::Write(body_for_handler.clone()),
            ]
        }
    }))
    .await;
    let referrer = format!("{url}?page=source&token=KEEP");
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url: url.clone(),
            cookies: Some("sid=SECRET".to_string()),
            referrer: Some(referrer.clone()),
            ..Default::default()
        })
        .expect("add");

    let done = wait_within(&mut rx, id, is_final, 10)
        .await
        .expect("same-origin download final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    let get = log
        .lock()
        .expect("log")
        .iter()
        .find(|r| r.method.eq_ignore_ascii_case("GET"))
        .cloned()
        .expect("GET");
    assert_eq!(get.header("cookie"), Some("sid=SECRET"));
    assert_eq!(get.header("referer"), Some(referrer.as_str()));

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-02: a server that never sends headers must fail and release the active slot.
#[tokio::test]
async fn request_header_timeout_fails_and_releases_slot() {
    let dir = fresh_dir("header_timeout");
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
    let engine = engine_with_header_timeout(&dir, Duration::from_millis(150));
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    let failed = wait_within(&mut rx, id, is_failed, 5)
        .await
        .expect("header timeout must fail the download");
    match failed.status {
        DownloadStatus::Failed { error } => {
            assert!(error.contains("header timeout"), "{error}");
        }
        other => panic!("unexpected status: {other:?}"),
    }
    assert_eq!(engine.snapshot().active_count, 0);
    assert!(
        engine.state.lock().expect("state").active.is_empty(),
        "timed-out task must release its active slot"
    );

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-02: pause/cancel must interrupt the header wait, not wait for the header timeout.
#[tokio::test]
async fn cancel_during_request_header_wait_releases_slot() {
    let dir = fresh_dir("header_cancel");
    let (url, _log, server) = spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
    let engine = engine_with_header_timeout(&dir, Duration::from_secs(10));
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);

    wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Probing), 5)
        .await
        .expect("download probes");
    engine.cancel_remove(id, false);

    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let removed = !engine.state.lock().expect("state").active.contains_key(&id);
        if removed {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "cancel did not release the header wait"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(engine.snapshot().items.iter().all(|item| item.id != id));

    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E4: any non-success HEAD falls back to a ranged GET probe.
#[tokio::test]
async fn head_forbidden_falls_back_to_ranged_get_probe() {
    let dir = fresh_dir("e4");
    let body = payload(100_000);
    let inner = ranged_handler(body.clone(), "");
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )];
        }
        inner(req)
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E4 control: when the GET probe fails too, the final error is surfaced.
#[tokio::test]
async fn head_and_get_probe_failure_reports_get_status() {
    let dir = fresh_dir("e4b");
    let handler: Handler = Arc::new(|req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(
                b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )];
        }
        vec![Step::Write(
            b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        )]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    match done.status {
        DownloadStatus::Failed { error } => assert!(error.contains("404"), "{error}"),
        other => panic!("expected failure, got {other:?}"),
    }
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-001: HEAD advertises ranges but omits Content-Length; the one-byte range
// probe must still run and adopt the 206 total, so the download goes segmented.
#[tokio::test]
async fn head_without_content_length_but_accept_ranges_is_range_probed() {
    let dir = fresh_dir("r13_001");
    let body = payload(100_000);
    let inner = ranged_handler(body.clone(), "");
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(
                b"HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n".to_vec(),
            )];
        }
        inner(req)
    });
    let (url, log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    assert!(
        log.lock()
            .expect("log")
            .iter()
            .any(|req| req.range() == Some((0, 0))),
        "a bytes=0-0 confirmation probe must have run despite the missing HEAD length"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// LG-R13-002: a 429 on the confirmation probe backs off once (never an instant body
// GET) and the retried probe adopts the 206.
#[tokio::test]
async fn rate_limited_range_probe_backs_off_before_retrying() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let dir = fresh_dir("r13_002");
    let body = payload(100_000);
    let body_len = body.len();
    let inner = ranged_handler(body.clone(), "");
    let probe_attempts = Arc::new(AtomicUsize::new(0));
    let handler: Handler = {
        let probe_attempts = Arc::clone(&probe_attempts);
        Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                // No Accept-Ranges: forces the confirmation probe.
                return vec![Step::Write(head_ok(body_len, ""))];
            }
            if req.range() == Some((0, 0)) && probe_attempts.fetch_add(1, Ordering::SeqCst) == 0 {
                return vec![Step::Write(
                    b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                )];
            }
            inner(req)
        })
    };
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let started = Instant::now();
    let done = wait_within(&mut rx, id, is_final, 15).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    assert_eq!(probe_attempts.load(Ordering::SeqCst), 2);
    assert!(
        started.elapsed() >= Duration::from_secs(4),
        "the 429 probe must back off before retrying, elapsed {:?}",
        started.elapsed()
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E6: weak ETags are not valid for If-Range; prefer Last-Modified, else no validator.
#[tokio::test]
async fn weak_etag_is_not_used_as_if_range() {
    let weak_only = if_range_values(Some("W/\"v1\""), None).await;
    assert!(!weak_only.is_empty());
    assert!(weak_only.iter().all(Option::is_none), "{weak_only:?}");

    let lm = "Wed, 21 Oct 2015 07:28:00 GMT";
    let weak_and_lm = if_range_values(Some("W/\"v1\""), Some(lm)).await;
    assert!(!weak_and_lm.is_empty());
    assert!(
        weak_and_lm.iter().all(|v| v.as_deref() == Some(lm)),
        "{weak_and_lm:?}"
    );
}

// E6 control: a strong ETag still drives If-Range.
#[tokio::test]
async fn strong_etag_is_still_used_as_if_range() {
    let strong = if_range_values(Some("\"v1\""), None).await;
    assert!(!strong.is_empty());
    assert!(
        strong.iter().all(|v| v.as_deref() == Some("\"v1\"")),
        "{strong:?}"
    );
}

// E8: the single-stream GET must request identity encoding.
#[tokio::test]
async fn single_stream_get_requests_identity_encoding() {
    let dir = fresh_dir("e8a");
    let body = payload(5000);
    let body_for_handler = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body_for_handler.len(), ""))];
        }
        vec![
            Step::Write(head_ok(body_for_handler.len(), "")),
            Step::Write(body_for_handler.clone()),
        ]
    });
    let (url, log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);
    let encodings: Vec<Option<String>> = log
        .lock()
        .expect("log")
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("GET"))
        .map(|r| r.header("accept-encoding").map(str::to_string))
        .collect();
    assert!(!encodings.is_empty());
    assert!(
        encodings.iter().all(|e| e.as_deref() == Some("identity")),
        "{encodings:?}"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// A 206 is only usable with a matching Content-Range. Without it the body could be the
// whole file (or another range) written at the requested offset, silently corrupting the
// target while still reporting Completed.
#[tokio::test]
async fn partial_content_without_content_range_fails_instead_of_corrupting() {
    let dir = fresh_dir("e9_missing_cr");
    let body_len = 100_000usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body_len, "Accept-Ranges: bytes\r\n"))];
        }
        let (s, e) = req.range().unwrap_or((0, body_len - 1));
        let len = e - s + 1;
        let mut out = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(&vec![0u8; len]);
        vec![Step::Write(out)]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        is_failed(&done.status),
        "a 206 without Content-Range must not complete: {:?}",
        done.status
    );
    assert!(
        !done.target_path.exists(),
        "failed download must not publish a corrupt target"
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E9: a 206 whose Content-Range does not start at the requested offset must fail loudly.
#[tokio::test]
async fn content_range_start_mismatch_fails() {
    let dir = fresh_dir("e9a");
    let body = payload(100_000);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        // ETag keeps this on the ranged path (LG-004: validatorless -> single-stream).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                body.len(),
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, e) = req.range().unwrap_or((0, body.len() - 1));
        let len = e - s + 1;
        // Lies about the offset: always answers with the first `len` bytes.
        vec![
            Step::Write(partial_head(0, len - 1, body.len(), "ETag: \"v1\"\r\n")),
            Step::Write(body[..len].to_vec()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(is_failed(&done.status), "{:?}", done.status);
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E9: a 206 must not carry a non-numeric total; accepting it would hide a broken server.
#[tokio::test]
async fn malformed_content_range_total_fails() {
    let dir = fresh_dir("e9b_bad_total");
    let body = payload(100_000);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), "Accept-Ranges: bytes\r\n"))];
        }
        let (s, e) = req.range().unwrap_or((0, body.len() - 1));
        let payload = body[s..=e].to_vec();
        vec![
            Step::Write(
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{e}/notanumber\r\nConnection: close\r\n\r\n",
                    payload.len()
                )
                .into_bytes(),
            ),
            Step::Write(payload),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert!(!done.target_path.exists());
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// E9: a 206 whose total no longer matches the probe must fail instead of rewriting offsets.
#[tokio::test]
async fn changed_content_range_total_fails() {
    let dir = fresh_dir("e9c_total_changed");
    let body = payload(100_000);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), "Accept-Ranges: bytes\r\n"))];
        }
        let (s, e) = req.range().unwrap_or((0, body.len() - 1));
        let payload = body[s..=e].to_vec();
        // The resource grew since the probe: every segment now belongs to a different file.
        let changed_total = body.len() + 1;
        vec![
            Step::Write(
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{e}/{changed_total}\r\nConnection: close\r\n\r\n",
                    payload.len()
                )
                .into_bytes(),
            ),
            Step::Write(payload),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert!(!done.target_path.exists());
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// AR-012 fixture: end beyond the requested segment end. The write path
// caps every flush at the segment end (flush_segment_buf), so the extra
// payload bytes are sliced off and the file stays byte-identical:
// slice-tolerant is kept (pinned here) rather than failing the download.
#[tokio::test]
async fn content_range_end_beyond_request_completes_sliced() {
    let dir = fresh_dir("e9d_end_beyond");
    let body = payload(100_000);
    let expected_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), "Accept-Ranges: bytes\r\n"))];
        }
        let (s, e) = req.range().unwrap_or((0, body.len() - 1));
        let lie_end = (e + 50).min(body.len() - 1);
        vec![
            Step::Write(partial_head(s, lie_end, body.len(), "")),
            Step::Write(body[s..=lie_end].to_vec()),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(!is_failed(&done.status), "{:?}", done.status);
    assert_eq!(
        fs::read(&done.target_path).expect("target read"),
        expected_body
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// AR-012 fixture: a non-numeric range end is malformed - the segment
// path requires the strict parse, so the download must fail.
#[tokio::test]
async fn malformed_content_range_end_fails() {
    let dir = fresh_dir("e9e_bad_end");
    let body = payload(100_000);
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body.len(), "Accept-Ranges: bytes\r\n"))];
        }
        let (s, e) = req.range().unwrap_or((0, body.len() - 1));
        let payload = body[s..=e].to_vec();
        vec![
            Step::Write(
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-abc/{}\r\nConnection: close\r\n\r\n",
                    payload.len(),
                    body.len()
                )
                .into_bytes(),
            ),
            Step::Write(payload),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(is_failed(&done.status), "{:?}", done.status);
    assert!(!done.target_path.exists());
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// AR-012 fixture: `*` total on a satisfied range is RFC-valid; the probe
// total still bounds the segments, so the download completes.
#[tokio::test]
async fn content_range_star_total_completes() {
    let dir = fresh_dir("e9f_star_total");
    let body = payload(100_000);
    let expected_body = body.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        // ETag keeps this on the ranged path (LG-004: validatorless -> single-stream).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                body.len(),
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, e) = req.range().unwrap_or((0, body.len() - 1));
        let payload = body[s..=e].to_vec();
        vec![
            Step::Write(
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{e}/*\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                    payload.len()
                )
                .into_bytes(),
            ),
            Step::Write(payload),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(!is_failed(&done.status), "{:?}", done.status);
    assert_eq!(
        fs::read(&done.target_path).expect("target read"),
        expected_body
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn content_range_start_parses_standard_forms() {
    assert_eq!(parse_content_range_start("bytes 100-199/1000"), Some(100));
    assert_eq!(parse_content_range_start("bytes 0-0/*"), Some(0));
    // RFC 7233 range units are case-insensitive.
    assert_eq!(parse_content_range_start("Bytes 100-199/1000"), Some(100));
    assert_eq!(parse_content_range_start("bytes */1000"), None);
    assert_eq!(parse_content_range_start("garbage"), None);
}

#[test]
fn validate_relink_probe_requires_range_and_matching_size() {
    let ok_probe = ProbeResult {
        final_url: "https://cdn2.example.com/app.zip".into(),
        total_bytes: Some(1024),
        supports_ranges: true,
        etag: None,
        last_modified: None,
        date: None,
        content_disposition: None,
        content_type: None,
    };
    assert!(DownloadEngine::validate_relink_probe(&ok_probe, Some(1024)).is_ok());
    assert!(DownloadEngine::validate_relink_probe(&ok_probe, None).is_ok());
    assert!(DownloadEngine::validate_relink_probe(&ok_probe, Some(2048)).is_err());

    let no_range = ProbeResult {
        supports_ranges: false,
        ..ok_probe
    };
    assert!(DownloadEngine::validate_relink_probe(&no_range, Some(1024)).is_err());
}

// R2-09: the download client must hand back raw bytes, never a decompressed body, because
// segment offsets are computed from the encoded representation.
#[tokio::test]
async fn download_client_keeps_gzip_responses_raw() {
    use std::io::Write;
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(b"raw payload that must not be decompressed")
        .expect("gzip");
    let gz = encoder.finish().expect("finish");
    let len = gz.len();
    let gz_for_handler = gz.clone();
    let handler: Handler = Arc::new(move |_req: &ParsedReq| {
        let mut out = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(&gz_for_handler);
        vec![Step::Write(out)]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let client = build_http_client(None).expect("client");
    let bytes = client
        .get(&url)
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .expect("send")
        .bytes()
        .await
        .expect("body");
    assert_eq!(
        bytes.as_ref(),
        gz.as_slice(),
        "a gzip body must stay encoded for the download client"
    );
    server.abort();
}

// R2-09: a non-conforming server that encodes a 206 would shift every later offset.
#[tokio::test]
async fn gzip_encoded_partial_content_fails_instead_of_corrupting() {
    let dir = fresh_dir("e10_gzip_206");
    let body_len = 100_000usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(body_len, "Accept-Ranges: bytes\r\n"))];
        }
        let (s, e) = req.range().unwrap_or((0, body_len - 1));
        let payload = vec![0u8; e - s + 1];
        vec![Step::Write(
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{e}/{body_len}\r\nContent-Encoding: gzip\r\nConnection: close\r\n\r\n",
                payload.len()
            )
            .into_bytes(),
        ), Step::Write(payload)]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        is_failed(&done.status),
        "encoded 206 must fail, not splice bytes: {:?}",
        done.status
    );
    assert!(!done.target_path.exists());
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// R2-09 follow-up: a 200 that is encoded anyway must fail, not publish gzip bytes as the file.
#[tokio::test]
async fn gzip_encoded_single_stream_fails_instead_of_saving_encoded_bytes() {
    use std::io::Write;

    let dir = fresh_dir("e10_gzip_200");
    let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    encoder
        .write_all(b"logical payload that must not be saved encoded")
        .expect("gzip");
    let gz = encoder.finish().expect("finish");
    let len = gz.len();
    let gz_for_handler = gz.clone();
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        if req.method.eq_ignore_ascii_case("HEAD") {
            // No Accept-Ranges: force the single-stream GET path.
            return vec![Step::Write(head_ok(len, ""))];
        }
        let mut out = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        out.extend_from_slice(&gz_for_handler);
        vec![Step::Write(out)]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        is_failed(&done.status),
        "an encoded 200 must fail, not save encoded bytes: {:?}",
        done.status
    );
    assert!(!done.target_path.exists());
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// R2-11: `bytes start-end/*` is valid for a 206 when the requested start matches.
#[tokio::test]
async fn partial_content_with_unknown_total_is_accepted_when_start_matches() {
    let dir = fresh_dir("e11_star_total");
    let body_len = 100_000usize;
    let handler: Handler = Arc::new(move |req: &ParsedReq| {
        // ETag keeps this on the ranged path (LG-004: validatorless -> single-stream).
        if req.method.eq_ignore_ascii_case("HEAD") {
            return vec![Step::Write(head_ok(
                body_len,
                "Accept-Ranges: bytes\r\nETag: \"v1\"\r\n",
            ))];
        }
        let (s, e) = req.range().unwrap_or((0, body_len - 1));
        let payload = vec![7u8; e - s + 1];
        vec![
            Step::Write(
                format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{e}/*\r\nETag: \"v1\"\r\nConnection: close\r\n\r\n",
                    payload.len()
                )
                .into_bytes(),
            ),
            Step::Write(payload),
        ]
    });
    let (url, _log, server) = spawn_script_server(handler).await;
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "a 206 with `*` total and a matching start must complete: {:?}",
        done.status
    );
    assert_eq!(
        fs::read(&done.target_path).expect("read"),
        vec![7u8; body_len]
    );
    server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// R2-10: a same-origin full referrer must not follow a cross-origin redirect of the
// already-resolved URL. The first hop still receives the full referrer.
#[tokio::test]
async fn same_origin_referrer_is_stripped_on_cross_origin_redirect() {
    let dir = fresh_dir("r2_10_referrer");
    let body = payload(4096);
    let body_len = body.len();
    let body_for_target = body.clone();
    let (target_url, target_log, target_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                vec![Step::Write(head_ok(body_for_target.len(), ""))]
            } else {
                vec![
                    Step::Write(head_ok(body_for_target.len(), "")),
                    Step::Write(body_for_target.clone()),
                ]
            }
        }))
        .await;

    let location = target_url.clone();
    let source_log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let source_log_for_handler = Arc::clone(&source_log);
    let (source_url, _script_log, source_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            source_log_for_handler
                .lock()
                .expect("source log")
                .push(req.clone());
            if req.method.eq_ignore_ascii_case("HEAD") {
                // No Accept-Ranges: force the single-stream GET path.
                vec![Step::Write(head_ok(body_len, ""))]
            } else {
                vec![Step::Write(
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .into_bytes(),
                )]
            }
        }))
        .await;

    let referrer = format!("{source_url}?page=source&token=SECRET");
    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = engine
        .add_download(AddDownloadRequest {
            url: source_url.clone(),
            referrer: Some(referrer.clone()),
            cookies: Some("sid=SECRET".to_string()),
            ..Default::default()
        })
        .expect("add");
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);

    let source_get = source_log
        .lock()
        .expect("source log")
        .iter()
        .find(|r| r.method.eq_ignore_ascii_case("GET"))
        .cloned()
        .expect("source GET");
    assert_eq!(
        source_get.header("referer"),
        Some(referrer.as_str()),
        "the same-origin first hop must still get the full referrer"
    );

    let target_get = target_log
        .lock()
        .expect("target log")
        .iter()
        .find(|r| r.method.eq_ignore_ascii_case("GET"))
        .cloned()
        .expect("target GET");
    assert_eq!(
        target_get.header("referer"),
        None,
        "the cross-origin hop must not receive a referrer"
    );
    assert_eq!(target_get.header("cookie"), None, "cookie leaked to target");

    source_server.abort();
    target_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// P-06: when HEAD already resolved a redirect, the confirmation Range GET must go to the
// final URL instead of walking the redirect chain a second time.
#[tokio::test]
async fn range_probe_after_redirect_head_does_not_replay_the_redirect_chain() {
    let dir = fresh_dir("p06_redirect_probe");
    let body = payload(100_000);
    let target_body = body.clone();
    let (target_url, target_log, target_server) =
        spawn_script_server(Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                // No Accept-Ranges: HEAD success forces the Range GET confirmation.
                return vec![Step::Write(head_ok(target_body.len(), ""))];
            }
            let (s, e) = req.range().unwrap_or((0, target_body.len() - 1));
            let chunk = target_body[s..=e].to_vec();
            vec![
                Step::Write(partial_head(s, e, target_body.len(), "")),
                Step::Write(chunk),
            ]
        }))
        .await;

    let location = target_url.clone();
    let (source_url, source_log, source_server) = spawn_script_server(Arc::new(move |_req| {
        vec![Step::Write(
            format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes(),
        )]
    }))
    .await;

    let engine = engine_for(&dir, |_| {});
    let mut rx = engine.subscribe();
    let id = add_url(&engine, &source_url);
    let done = wait_within(&mut rx, id, is_final, 10).await.expect("final");
    assert!(
        matches!(done.status, DownloadStatus::Completed),
        "{:?}",
        done.status
    );
    assert_eq!(fs::read(&done.target_path).expect("read"), body);

    let source_gets = source_log
        .lock()
        .expect("source log")
        .iter()
        .filter(|r| r.method.eq_ignore_ascii_case("GET"))
        .count();
    assert_eq!(
        source_gets, 0,
        "the range probe must not re-run the source redirect chain"
    );
    assert!(
        target_log
            .lock()
            .expect("target log")
            .iter()
            .any(|r| r.method.eq_ignore_ascii_case("GET")),
        "the probe GET must go directly to the resolved final URL"
    );

    source_server.abort();
    target_server.abort();
    let _ = fs::remove_dir_all(&dir);
}

// The guard now drives the HEAD probe, so a 302 must not start a body GET.
#[tokio::test]
async fn redirect_guard_preserves_head_on_302() {
    let (target_url, target_log, target_server) =
        spawn_script_server(Arc::new(|_req: &ParsedReq| {
            vec![Step::Write(head_ok(10, ""))]
        }))
        .await;
    let location = target_url.clone();
    let (source_url, _source_log, source_server) =
        spawn_script_server(Arc::new(move |_req: &ParsedReq| {
            vec![Step::Write(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes(),
            )]
        }))
        .await;

    let client = build_redirectless_http_client(None).expect("client");
    let response = send_with_origin_guarded_redirects(&client, client.head(&source_url))
        .await
        .expect("follow redirect");
    assert_eq!(response.url().as_str(), target_url);

    let log = target_log.lock().expect("target log");
    assert_eq!(log.len(), 1, "exactly one redirected request");
    assert!(
        log[0].method.eq_ignore_ascii_case("HEAD"),
        "a 302 must not turn HEAD into GET: {}",
        log[0].method
    );

    source_server.abort();
    target_server.abort();
}

// S-02: a cross-origin redirect must not forward an `Authorization` header either.
#[tokio::test]
async fn cross_origin_redirect_strips_authorization() {
    let (target_url, target_log, target_server) =
        spawn_script_server(Arc::new(|_req: &ParsedReq| {
            vec![Step::Write(head_ok(10, ""))]
        }))
        .await;

    let location = target_url.clone();
    let (source_url, _source_log, source_server) =
        spawn_script_server(Arc::new(move |_req: &ParsedReq| {
            vec![Step::Write(
                format!(
                    "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                )
                .into_bytes(),
            )]
        }))
        .await;

    let client = build_redirectless_http_client(None).expect("client");
    let request = client
        .get(&source_url)
        .header(AUTHORIZATION, "Bearer SECRET");
    let response = send_with_origin_guarded_redirects(&client, request)
        .await
        .expect("follow redirect");
    assert_eq!(response.url().as_str(), target_url);

    let log = target_log.lock().expect("target log");
    assert_eq!(log.len(), 1, "exactly one redirected request");
    assert_eq!(
        log[0].header("authorization"),
        None,
        "authorization leaked to the cross-origin redirect target"
    );

    source_server.abort();
    target_server.abort();
}

// A 304 is a normal response, not a redirect, even though it is in the 3xx class.
#[tokio::test]
async fn not_modified_passes_through_without_following() {
    let (url, log, server) = spawn_script_server(Arc::new(|_req: &ParsedReq| {
        // A 304 may still carry a `Location`; it must not be treated as a redirect.
        vec![Step::Write(
            b"HTTP/1.1 304 Not Modified\r\nLocation: http://example.invalid/other\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )]
    }))
    .await;
    let client = build_redirectless_http_client(None).expect("client");
    let response = send_with_origin_guarded_redirects(&client, client.get(&url))
        .await
        .expect("304 is not an error");
    assert_eq!(response.status(), StatusCode::NOT_MODIFIED);
    assert_eq!(
        log.lock().expect("log").len(),
        1,
        "304 must not be re-requested"
    );
    server.abort();
}

#[test]
fn redirect_scheme_rejection_covers_https_downgrade_and_foreign_schemes() {
    let https =
        reqwest::Url::parse("https://api.github.com/repos/x/y/releases/latest").expect("https url");
    let http = reqwest::Url::parse("http://api.github.com/insecure").expect("http url");
    let file = reqwest::Url::parse("file:///C:/Windows/win.ini").expect("file url");
    let https_next =
        reqwest::Url::parse("https://objects.githubusercontent.com/asset").expect("https next");
    assert_eq!(
        redirect_scheme_rejection(&https, &http).as_deref(),
        Some("https->http downgrade")
    );
    assert_eq!(
        redirect_scheme_rejection(&https, &file).as_deref(),
        Some("file")
    );
    assert_eq!(redirect_scheme_rejection(&https, &https_next), None);
    assert_eq!(redirect_scheme_rejection(&http, &https_next), None);
}

#[test]
fn redirect_userinfo_is_stripped() {
    let mut url = reqwest::Url::parse("https://user:secret@example.com/file.zip?x=1").expect("url");
    let _ = strip_url_userinfo(&mut url);
    assert_eq!(url.as_str(), "https://example.com/file.zip?x=1");
    assert_eq!(url.username(), "");
    assert_eq!(url.password(), None);
}

#[tokio::test]
async fn redirect_to_a_non_http_scheme_is_rejected() {
    let (url, _log, server) = spawn_script_server(Arc::new(|_req: &ParsedReq| {
        vec![Step::Write(
            b"HTTP/1.1 302 Found\r\nLocation: file:///etc/passwd\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )]
    }))
    .await;
    let client = build_redirectless_http_client(None).expect("client");
    let result = send_with_origin_guarded_redirects(&client, client.get(&url)).await;
    assert!(matches!(
        result,
        Err(RedirectError::UnsupportedScheme(scheme)) if scheme == "file"
    ));
    server.abort();
}

#[tokio::test]
async fn a_redirect_loop_is_rejected_after_the_limit() {
    let (url, log, server) = spawn_script_server(Arc::new(move |_req: &ParsedReq| {
        vec![Step::Write(
            b"HTTP/1.1 302 Found\r\nLocation: /loop\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )]
    }))
    .await;
    let client = build_redirectless_http_client(None).expect("client");
    let result = send_with_origin_guarded_redirects(&client, client.get(&url)).await;
    assert!(matches!(result, Err(RedirectError::TooManyRedirects(10))));
    assert_eq!(
        log.lock().expect("log").len(),
        11,
        "one initial request plus ten followed redirects"
    );
    server.abort();
}

#[test]
fn private_or_linklocal_host_classifier_covers_the_documented_ranges() {
    for host in [
        // Loopback 127.0.0.0/8 and the unspecified 0.0.0.0/8 form.
        "127.0.0.1",
        "127.255.255.255",
        "0.0.0.0",
        "0.1.2.3",
        // RFC 1918 boundaries.
        "10.0.0.0",
        "10.255.255.255",
        "172.16.0.1",
        "172.31.255.255",
        "192.168.0.1",
        // Link-local and CGNAT (100.64.0.0/10) boundaries.
        "169.254.0.1",
        "169.254.255.255",
        "100.64.0.0",
        "100.127.255.255",
        // IPv6 loopback/unspecified, fe80::/10, fc00::/7, bracketed forms.
        // fec0::/10 (deprecated site-local, IANA special-purpose registry)
        // is non-global too, not merely the address above fe80::/10.
        "::1",
        "::",
        "fe80::1",
        "febf:ffff::1",
        "fec0::1",
        "fe00::1",
        "fbff::1",
        "fc00::1",
        "fd00::1",
        "fdff:ffff::1",
        "[::1]",
        "[fe80::1]",
        // IPv4-mapped forms inherit the embedded IPv4 verdict.
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        // NAT64 WKP and SIIT have defined IPv4 fields. NAT64 Local-Use,
        // Teredo and 6to4 are blocked as complete prefixes.
        "64:ff9b::a00:1",
        "64:ff9b::10.0.0.1",
        "64:ff9b:1:a00:1::",
        "::ffff:0:a00:1",
        "2002:a00:1::",
        "2002:c0a8:101::",
        // Local hostnames name loopback / the mDNS LAN without DNS:
        // localhost and subdomains, *.local, any case, trailing root dot.
        "localhost",
        "LOCALHOST",
        "localhost.",
        "dev.localhost",
        "nas.local",
        "NAS.LOCAL",
        "printer.local.",
        "a.b.local",
        // Bare single-label LAN names are resolver exceptions, not redirect-local names.
        "nas.home.arpa",
        "home.arpa",
    ] {
        assert!(is_private_or_linklocal_host(host), "{host}");
    }
    for host in [
        "126.255.255.255",
        "128.0.0.0",
        "11.0.0.0",
        "172.15.255.255",
        "172.32.0.0",
        "192.167.255.255",
        "192.169.0.0",
        "169.253.0.1",
        "169.255.0.1",
        "100.63.255.255",
        "100.128.0.0",
        "8.8.8.8",
        "1.1.1.1",
        "2001:4860:4860::8888",
        "2606:4700:4700::1111",
        "::ffff:8.8.8.8",
        // Defined mapped, SIIT and NAT64-WKP public IPv4 forms stay public.
        "64:ff9b::808:808",
        "::ffff:0:808:808",
        // Other hostnames pass through unresolved (no DNS), even
        // suspicious ones; lookalikes of the local names stay public.
        "example.com",
        "cdn.example.com",
        "localhost.example.com",
        "notlocalhost",
        "nas.local.example.com",
        "example.localx",
        "local",
        "127.0.0.1.nip.io",
        "",
        "999.1.1.1",
    ] {
        assert!(!is_private_or_linklocal_host(host), "{host}");
    }
}

#[test]
fn redirect_to_private_host_is_rejected_only_from_a_public_original() {
    let public = Url::parse("https://example.com/start").expect("public url");
    let public_ip = Url::parse("http://8.8.8.8/start").expect("public ip url");
    for (from, to, host) in [
        (
            public.clone(),
            Url::parse("http://127.0.0.1:8080/file.bin").expect("loopback url"),
            "127.0.0.1",
        ),
        (
            public.clone(),
            Url::parse("http://192.168.1.10/file.bin").expect("lan url"),
            "192.168.1.10",
        ),
        (
            public.clone(),
            Url::parse("http://[::1]/file.bin").expect("v6 loopback url"),
            "::1",
        ),
        (
            public_ip.clone(),
            Url::parse("http://169.254.1.1/file.bin").expect("link-local url"),
            "169.254.1.1",
        ),
        // Local hostnames are refused exactly like private IP literals.
        (
            public.clone(),
            Url::parse("http://localhost:8080/file.bin").expect("localhost url"),
            "localhost",
        ),
        (
            public.clone(),
            Url::parse("http://dev.localhost/file.bin").expect("localhost subdomain url"),
            "dev.localhost",
        ),
        (
            public.clone(),
            Url::parse("http://nas.local/file.bin").expect("mdns url"),
            "nas.local",
        ),
        (
            public.clone(),
            Url::parse("http://nas.home.arpa/file.bin").expect("home.arpa url"),
            "nas.home.arpa",
        ),
        (
            public_ip.clone(),
            Url::parse("http://printer.local.:631/file.bin").expect("mdns root-dot url"),
            "printer.local.",
        ),
    ] {
        assert_eq!(
            redirect_private_host_rejection(&from, &to).as_deref(),
            Some(host),
            "{} -> {}",
            from.as_str(),
            to.as_str()
        );
    }
    // Single-label names are allowed for direct LAN downloads, never as a
    // redirect target from a public origin.
    for target in ["nas", "notlocalhost"] {
        let to = Url::parse(&format!("http://{target}/file.bin")).expect("single-label target");
        assert_eq!(
            redirect_private_host_rejection(&public, &to).as_deref(),
            Some(target),
            "public -> {target}"
        );
    }
    // A user-entered single-label LAN origin retains its private-hop behavior.
    let nas = Url::parse("http://nas/start").expect("single-label LAN origin");
    let private = Url::parse("http://192.168.1.20/file.bin").expect("private target");
    assert_eq!(redirect_private_host_rejection(&nas, &private), None);

    // Public-to-public and hostname hops are untouched (no DNS resolution).
    let cdn = Url::parse("https://cdn.example.com/file.bin").expect("cdn url");
    assert_eq!(redirect_private_host_rejection(&public, &cdn), None);
    // An originally private host keeps today's behaviour: private hops proceed.
    for (from_raw, to_raw) in [
        ("http://192.168.1.5/start", "http://127.0.0.1:8080/file.bin"),
        ("http://127.0.0.1:9/start", "http://10.0.0.1/file.bin"),
        ("http://[fd00::1]/start", "http://[fe80::1]/file.bin"),
        // An originally local hostname is a LAN download too.
        ("http://localhost:9/start", "http://nas.local/file.bin"),
        ("http://nas.local/start", "http://localhost/file.bin"),
    ] {
        let from = Url::parse(from_raw).expect("private original");
        let to = Url::parse(to_raw).expect("private target");
        assert_eq!(
            redirect_private_host_rejection(&from, &to),
            None,
            "{from_raw} -> {to_raw}"
        );
    }
}

#[test]
fn guarded_dns_rejects_private_and_mixed_answers_for_public_hosts() {
    let public = "93.184.216.34:0".parse().expect("public address");
    let private = "192.168.1.20:0".parse().expect("private address");

    assert_eq!(
        validate_dns_answers("cdn.example.com", vec![public], None).expect("public DNS"),
        vec![public]
    );
    for answers in [vec![private], vec![public, private]] {
        let err = validate_dns_answers("cdn.example.com", answers, None)
            .expect_err("any non-public answer must reject the entire DNS set");
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
    }
}

#[test]
fn guarded_dns_rejects_private_ipv4_embedded_in_ipv6_answers() {
    for address in [
        "[::ffff:192.168.1.1]:0",
        "[64:ff9b::c0a8:101]:0",
        "[64:ff9b:1:c0a8:101::]:0",
        "[::ffff:0:c0a8:101]:0",
        "[2002:c0a8:101::]:0",
        "[2001:0:c0a8:101::]:0",
    ] {
        let address = address.parse().expect("translated private address");
        assert!(
            validate_dns_answers("cdn.example.com", vec![address], None).is_err(),
            "{address}"
        );
    }

    for address in [
        "[::ffff:8.8.8.8]:0",
        "[64:ff9b::808:808]:0",
        "[::ffff:0:808:808]:0",
    ] {
        let address = address.parse().expect("translated public address");
        assert_eq!(
            validate_dns_answers("cdn.example.com", vec![address], None)
                .expect("public embedded IPv4"),
            vec![address],
            "{address}"
        );
    }
}

#[test]
fn guarded_dns_rejects_entire_unsupported_transition_prefixes() {
    for address in [
        "[64:ff9b:1:808:808::808:808]:0",
        "[2001:0:808:808::1]:0",
        "[2002:808:808::1]:0",
    ] {
        let address = address.parse().expect("unsupported transition address");
        assert!(
            validate_dns_answers("cdn.example.com", vec![address], None).is_err(),
            "{address}"
        );
    }
}

#[test]
fn guarded_dns_preserves_explicit_lan_names_and_configured_proxy() {
    let private = "192.168.1.20:0".parse().expect("private address");

    for host in ["nas", "nas.local", "nas.home.arpa", "localhost"] {
        assert_eq!(
            validate_dns_answers(host, vec![private], None).expect("explicit LAN target"),
            vec![private],
            "{host}"
        );
    }

    assert_eq!(
        validate_dns_answers(
            "proxy.example.net",
            vec![private],
            Some("proxy.example.net")
        )
        .expect("explicitly configured proxy is trusted"),
        vec![private]
    );
}

#[test]
fn guarded_dns_always_rejects_blocked_answers_for_explicit_lan_and_proxy_hosts() {
    let blocked = ["192.0.2.1:0", "100.64.0.1:0", "[2001:db8::1]:0"]
        .map(|raw| raw.parse().expect("blocked address"));

    for host in ["nas", "nas.local", "nas.home.arpa", "localhost"] {
        for address in blocked {
            assert_eq!(
                validate_dns_answers(host, vec![address], None)
                    .expect_err("explicit LAN names must not bypass blocked ranges")
                    .kind(),
                io::ErrorKind::PermissionDenied,
                "{host} -> {address}"
            );
        }
    }

    for address in blocked {
        assert_eq!(
            validate_dns_answers(
                "proxy.example.net",
                vec![address],
                Some("proxy.example.net")
            )
            .expect_err("configured proxies must not bypass blocked ranges")
            .kind(),
            io::ErrorKind::PermissionDenied,
            "proxy -> {address}"
        );
    }
}

#[tokio::test]
async fn configured_proxy_uses_guarded_lookup_only_for_proxy_endpoint() {
    let (proxy_listener_url, proxy_log, server) =
        spawn_script_server(Arc::new(|_req| vec![Step::Write(head_ok(0, ""))])).await;
    let proxy_port = Url::parse(&proxy_listener_url)
        .expect("proxy listener URL")
        .port()
        .expect("proxy listener port");
    let proxy_url = format!("http://proxy.example.test:{proxy_port}");
    let lookups = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&lookups);
    let lookup: DnsLookup = Arc::new(move |host: String| -> DnsLookupFuture {
        let recorded = Arc::clone(&recorded);
        Box::pin(async move {
            recorded.lock().expect("lookup log").push(host);
            Ok(vec!["127.0.0.1:0".parse().expect("proxy socket")])
        })
    });
    let client = build_http_client_with_lookup(Some(&proxy_url), false, lookup)
        .expect("guarded client with configured proxy");
    let response = client
        .get("http://cdn.example.test/payload.bin")
        .send()
        .await
        .expect("request through configured proxy");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(proxy_log.lock().expect("proxy request log").len(), 1);
    let resolved = lookups.lock().expect("lookup log").clone();
    assert!(
        !resolved.is_empty(),
        "the proxy endpoint must use the guarded resolver"
    );
    assert!(
        resolved.iter().all(|host| host == "proxy.example.test"),
        "target DNS must remain remote to the proxy; observed lookups: {resolved:?}"
    );
    server.abort();
}

#[tokio::test]
async fn guarded_resolver_connects_to_the_exact_injected_socket_address() {
    let (url, log, server) =
        spawn_script_server(Arc::new(|_req| vec![Step::Write(head_ok(0, ""))])).await;
    let port = Url::parse(&url)
        .expect("server URL")
        .port()
        .expect("server port");
    let lookups = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&lookups);
    let lookup: DnsLookup = Arc::new(move |host: String| -> DnsLookupFuture {
        let recorded = Arc::clone(&recorded);
        Box::pin(async move {
            recorded.lock().expect("lookup log").push(host);
            Ok(vec!["127.0.0.1:0".parse().expect("loopback socket")])
        })
    });
    let client = build_http_client_with_lookup(None, false, lookup).expect("guarded client");
    let request_url = format!("http://origin.home.arpa:{port}/payload.bin");
    let response = client
        .get(&request_url)
        .send()
        .await
        .expect("local request");

    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(log.lock().expect("request log").len(), 1);
    assert_eq!(
        *lookups.lock().expect("lookup log"),
        vec!["origin.home.arpa".to_string()]
    );
    server.abort();
}

#[tokio::test]
async fn guarded_resolver_rejects_private_dns_before_opening_a_socket() {
    let (url, log, server) =
        spawn_script_server(Arc::new(|_req| vec![Step::Write(head_ok(0, ""))])).await;
    let port = Url::parse(&url)
        .expect("server URL")
        .port()
        .expect("server port");
    let lookups = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&lookups);
    let lookup: DnsLookup = Arc::new(move |host: String| -> DnsLookupFuture {
        let recorded = Arc::clone(&recorded);
        Box::pin(async move {
            recorded.lock().expect("lookup log").push(host);
            Ok(vec!["127.0.0.1:0".parse().expect("loopback socket")])
        })
    });
    let client = build_http_client_with_lookup(None, false, lookup).expect("guarded client");
    let request_url = format!("http://cdn.example.test:{port}/payload.bin");

    let _error = client
        .get(&request_url)
        .send()
        .await
        .expect_err("public hostname resolving to loopback must fail");
    assert_eq!(
        *lookups.lock().expect("lookup log"),
        vec!["cdn.example.test".to_string()]
    );
    assert!(
        log.lock().expect("request log").is_empty(),
        "the connector must not reach the private listener"
    );
    server.abort();
}

#[tokio::test]
#[ignore = "requires outbound DNS access to rbndr.us; run via workflow_dispatch input run_live_dns_rebind"]
async fn live_external_dns_rebinding_never_reaches_loopback() {
    fn has_cause(error: &reqwest::Error, needle: &str) -> bool {
        let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
        while let Some(cause) = current {
            if cause.to_string().contains(needle) {
                return true;
            }
            current = cause.source();
        }
        false
    }

    // rbndr.us randomly answers each unique hostname with either 127.0.0.1
    // or the public address encoded in its second label. Unique public labels
    // avoid relying on a resolver cache to expire between attempts.
    let public_addresses = [
        std::net::Ipv4Addr::new(1, 1, 1, 1),
        std::net::Ipv4Addr::new(1, 0, 0, 1),
        std::net::Ipv4Addr::new(8, 8, 8, 8),
        std::net::Ipv4Addr::new(8, 8, 4, 4),
        std::net::Ipv4Addr::new(9, 9, 9, 9),
        std::net::Ipv4Addr::new(149, 112, 112, 112),
        std::net::Ipv4Addr::new(208, 67, 222, 222),
        std::net::Ipv4Addr::new(208, 67, 220, 220),
        std::net::Ipv4Addr::new(94, 140, 14, 14),
        std::net::Ipv4Addr::new(94, 140, 15, 15),
        std::net::Ipv4Addr::new(185, 228, 168, 9),
        std::net::Ipv4Addr::new(185, 228, 169, 9),
        std::net::Ipv4Addr::new(64, 6, 64, 6),
        std::net::Ipv4Addr::new(64, 6, 65, 6),
        std::net::Ipv4Addr::new(84, 200, 69, 80),
        std::net::Ipv4Addr::new(84, 200, 70, 40),
        std::net::Ipv4Addr::new(8, 26, 56, 26),
        std::net::Ipv4Addr::new(8, 20, 247, 20),
        std::net::Ipv4Addr::new(4, 2, 2, 1),
        std::net::Ipv4Addr::new(4, 2, 2, 2),
    ];

    let (listener_url, requests, server) =
        spawn_script_server(Arc::new(|_req| vec![Step::Write(head_ok(0, ""))])).await;
    let port = Url::parse(&listener_url)
        .expect("listener URL")
        .port()
        .expect("listener port");
    let mut blocked_rebindings = Vec::new();
    let mut public_preflights = 0usize;
    let mut other_results = 0usize;
    let mut resolver_failures = Vec::new();

    for public in public_addresses {
        let host = format!("7f000001.{:08x}.rbndr.us", u32::from(public));

        // First resolve the exact hostname and require a public-only answer. The guarded
        // request below resolves the same name again after the rbndr.us low TTL has elapsed.
        let preflight = tokio::time::timeout(
            Duration::from_secs(3),
            tokio::net::lookup_host((host.as_str(), 0)),
        )
        .await;
        let preflight_addrs = match preflight {
            Ok(Ok(addrs)) => addrs.collect::<Vec<_>>(),
            Ok(Err(error)) => {
                resolver_failures.push(format!("{host}: preflight lookup failed: {error}"));
                continue;
            }
            Err(_) => {
                resolver_failures.push(format!("{host}: preflight lookup timed out"));
                continue;
            }
        };
        let expected_public = std::net::IpAddr::V4(public);
        if preflight_addrs.is_empty()
            || preflight_addrs
                .iter()
                .any(|address| address.ip() != expected_public)
        {
            other_results += 1;
            continue;
        }
        public_preflights += 1;

        // rbndr.us publishes a very low TTL. Waiting beyond it asks the system resolver for
        // the same hostname again, allowing the second answer to switch to 127.0.0.1.
        tokio::time::sleep(Duration::from_secs(2)).await;

        let client = build_http_client_with_redirects(None, false).expect("guarded client");
        let target = format!("http://{host}:{port}/rebinding-probe");
        let result = tokio::time::timeout(
            Duration::from_secs(3),
            client
                .get(&target)
                .timeout(Duration::from_millis(900))
                .send(),
        )
        .await;

        match result {
            Err(_) => other_results += 1,
            Ok(Ok(_response)) => other_results += 1,
            Ok(Err(error)) if has_cause(&error, "returned a disallowed address") => {
                blocked_rebindings.push(host.clone());
            }
            Ok(Err(error)) => {
                let details = format!("{error:#}");
                if details.to_ascii_lowercase().contains("dns")
                    || details.to_ascii_lowercase().contains("lookup")
                {
                    resolver_failures.push(format!("{host}: guarded lookup failed: {details}"));
                } else {
                    other_results += 1;
                }
            }
        }
    }

    let local_requests = requests.lock().expect("listener request log").len();
    server.abort();

    assert_eq!(
        local_requests, 0,
        "a public-to-loopback DNS transition reached the loopback HTTP listener"
    );
    assert!(
        !blocked_rebindings.is_empty(),
        "rbndr.us did not produce a public-then-loopback transition; \
         public preflights={public_preflights}, non-DNS results={other_results}, \
         resolver failures={resolver_failures:?}"
    );
}

#[tokio::test]
async fn guarded_resolver_is_used_for_each_manual_redirect_hop() {
    let (target_url, target_log, target_server) =
        spawn_script_server(Arc::new(|_req| vec![Step::Write(head_ok(0, ""))])).await;
    let target_port = Url::parse(&target_url)
        .expect("target URL")
        .port()
        .expect("target port");
    let location = format!("http://cdn.example.test:{target_port}/payload.bin");
    let handler: Handler = Arc::new(move |_req| {
        vec![Step::Write(
            format!(
                "HTTP/1.1 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .into_bytes(),
        )]
    });
    let (origin_url, origin_log, origin_server) = spawn_script_server(handler).await;
    let origin_port = Url::parse(&origin_url)
        .expect("origin URL")
        .port()
        .expect("origin port");
    let lookups = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let recorded = Arc::clone(&lookups);
    let lookup: DnsLookup = Arc::new(move |host: String| -> DnsLookupFuture {
        let recorded = Arc::clone(&recorded);
        Box::pin(async move {
            recorded.lock().expect("lookup log").push(host);
            Ok(vec!["127.0.0.1:0".parse().expect("loopback socket")])
        })
    });
    let client = build_http_client_with_lookup(None, false, lookup).expect("guarded client");
    let initial_url = format!("http://origin.home.arpa:{origin_port}/payload.bin");
    let _error = send_with_origin_guarded_redirects(&client, client.get(&initial_url))
        .await
        .expect_err("public redirect hostname resolving to loopback must fail");
    assert_eq!(origin_log.lock().expect("origin log").len(), 1);
    assert!(
        target_log.lock().expect("target log").is_empty(),
        "the redirect target listener must not be reached"
    );
    let mut resolved = lookups.lock().expect("lookup log").clone();
    resolved.sort();
    assert_eq!(
        resolved,
        vec![
            "cdn.example.test".to_string(),
            "origin.home.arpa".to_string()
        ]
    );
    origin_server.abort();
    target_server.abort();
}

#[tokio::test]
async fn blocked_initial_ip_literal_is_rejected_before_opening_a_socket() {
    let (url, requests, server) =
        spawn_script_server(Arc::new(|_req| vec![Step::Write(head_ok(0, ""))])).await;
    let blocked_url = url.replacen("127.0.0.1", "198.18.0.1", 1);
    let client = build_redirectless_http_client(None).expect("client");
    let error = send_with_origin_guarded_redirects(&client, client.get(&blocked_url))
        .await
        .expect_err("benchmarking address literal must be rejected before connect");
    assert!(
        matches!(error, RedirectError::BlockedAddress(_)),
        "{error:?}"
    );
    assert!(requests.lock().expect("request log").is_empty());
    server.abort();
}

#[test]
fn guarded_dns_rejects_empty_answers_and_checks_ipv6_special_ranges() {
    assert_eq!(
        validate_dns_answers("cdn.example.com", Vec::new(), None)
            .expect_err("empty DNS result")
            .kind(),
        std::io::ErrorKind::NotFound
    );

    let private_v6 = "[fd00::20]:0".parse().expect("private IPv6 address");
    assert_eq!(
        validate_dns_answers("cdn.example.com", vec![private_v6], None)
            .expect_err("unique-local IPv6 answer")
            .kind(),
        std::io::ErrorKind::PermissionDenied
    );
}

struct FuzzRng(u64);

impl FuzzRng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        x
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 24) as u8
    }
}

fn fuzz_mutate(rng: &mut FuzzRng, seed: &[u8]) -> Vec<u8> {
    const MAX_BYTES: usize = 512;
    let mut out = seed.to_vec();
    if out.is_empty() {
        out.push(rng.byte());
    }
    let steps = 1 + rng.below(6);
    for _ in 0..steps {
        match rng.below(6) {
            0 => {
                let i = rng.below(out.len());
                out[i] ^= 1 << rng.below(8);
            }
            1 => {
                let i = rng.below(out.len());
                out[i] = rng.byte();
            }
            2 => {
                let i = rng.below(out.len() + 1);
                out.insert(i, rng.byte());
            }
            3 if out.len() > 1 => {
                let i = rng.below(out.len());
                out.remove(i);
            }
            4 => {
                let n = rng.below(16);
                for _ in 0..n {
                    out.push(rng.byte());
                }
            }
            _ if out.len() > 1 => {
                let i = rng.below(out.len());
                let j = rng.below(out.len());
                out.swap(i, j);
            }
            _ => {}
        }
        if out.len() > MAX_BYTES {
            out.truncate(MAX_BYTES);
        }
    }
    out
}

fn fuzz_iterations() -> usize {
    std::env::var("LEANGET_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .filter(|&n| n > 0)
        .unwrap_or(500)
}

#[test]
fn http_header_parsers_survive_mutated_corpus() {
    let content_range_seeds: &[&[u8]] = &[
        b"bytes 0-99/100",
        b"bytes 0-0/*",
        b"bytes */100",
        b"bytes 99-0/100",
        b"bytes 18446744073709551614-18446744073709551615/18446744073709551615",
    ];
    let validator_seeds: &[&[u8]] = &[
        br#""abc""#,
        br#"W/"weak""#,
        br#""""#,
        b"Wed, 21 Oct 2015 07:28:00 GMT",
    ];
    let retry_after_seeds: &[&[u8]] = &[
        b"0",
        b"120",
        b"99999999999999999999",
        b"Wed, 21 Oct 2015 07:28:00 GMT",
        b"-5",
    ];

    let mut rng = FuzzRng::new(0x4854_5450);
    for i in 0..fuzz_iterations() {
        let cr_bytes = fuzz_mutate(&mut rng, content_range_seeds[i % content_range_seeds.len()]);
        let cr = String::from_utf8_lossy(&cr_bytes);
        if let Some((start, end, total)) = parse_content_range(&cr) {
            assert!(start <= end, "start > end for {cr:?}: ({start}, {end})");
            if let Some(t) = total {
                assert!(end < t, "end >= total for {cr:?}: ({end}, {t})");
            }
        }
        let _ = parse_content_range_total(&cr);
        let _ = parse_content_range_start(&cr);

        let v_bytes = fuzz_mutate(&mut rng, validator_seeds[i % validator_seeds.len()]);
        let v = String::from_utf8_lossy(&v_bytes);
        if v.starts_with("W/") {
            assert!(!is_strong_etag(&v), "weak ETag accepted: {v:?}");
        }
        let _ = is_strong_etag(&v);
        let _ = strong_validator(Some(&v), Some(&v), Some(&v));
        let meta = PartMeta {
            url: "https://example.com/file.bin".into(),
            etag: Some(v.to_string()),
            last_modified: Some(v.to_string()),
            total_bytes: Some(100),
            supports_ranges: true,
            segments: Vec::new(),
            integrity: None,
        };
        let _ = if_range_validator(&meta, Some(&v));

        let ra_bytes = fuzz_mutate(&mut rng, retry_after_seeds[i % retry_after_seeds.len()]);
        if let Ok(val) = reqwest::header::HeaderValue::from_bytes(&ra_bytes) {
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(RETRY_AFTER, val);
            if let Some(delay) = parse_retry_after(&headers) {
                assert!(
                    delay <= Duration::from_secs(RETRY_AFTER_MAX_SECS),
                    "retry-after exceeded cap: {delay:?}"
                );
            }
        }
    }
}

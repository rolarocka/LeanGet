use reqwest::Client;
use reqwest::header::USER_AGENT;
use serde::Deserialize;

use crate::core::log_redact::redact_log_text;

const LATEST_RELEASE_API: &str = "https://api.github.com/repos/rolarocka/LeanGet/releases/latest";

/// Canonical release page used whenever a feed-supplied URL fails the pin check (LG-039).
const CANONICAL_RELEASES_URL: &str = "https://github.com/rolarocka/LeanGet/releases/latest";

/// Pins a feed-supplied release URL to this project's own release pages (LG-039): only
/// `https://github.com/rolarocka/LeanGet/releases/...` is offered for opening; anything else
/// (foreign host, plain http, another repository) is replaced by the canonical latest page,
/// so a forged feed cannot send the user to a phishing "release" page.
fn pinned_release_url(raw: &str) -> String {
    let trimmed = raw.trim();
    // LG-010: require the default HTTPS port and no userinfo, and return the
    // parser's canonical form (the raw input can carry characters the URL
    // parser strips, e.g. tab/CR/LF, which must not ride along).
    if let Ok(parsed) = url::Url::parse(trimmed)
        && parsed.scheme() == "https"
        && parsed.host_str() == Some("github.com")
        && parsed.port().is_none()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.path().starts_with("/rolarocka/LeanGet/releases/")
    {
        return parsed.as_str().to_string();
    }
    CANONICAL_RELEASES_URL.to_string()
}

/// Maximum accepted size for release/update JSON metadata (both feeds are a few KiB).
pub(crate) const MAX_FEED_JSON_BYTES: u64 = 1024 * 1024;

/// Hint for a non-success status from the release host. A 401/403/404 usually means the release
/// assets are not public (GitHub answers 404 for a private repository without a token).
pub(crate) fn status_hint(status: reqwest::StatusCode) -> &'static str {
    if matches!(status.as_u16(), 401 | 403 | 404) {
        " (release assets must be public)"
    } else {
        ""
    }
}

/// True when `incoming` more bytes would push a body past `cap`.
pub(crate) fn body_over_cap(current: u64, incoming: u64, cap: u64) -> bool {
    current.saturating_add(incoming) > cap
}

/// Reads a response body without ever buffering more than `cap` bytes. A declared over-long
/// `Content-Length` is rejected before the body, and a lying/chunked server is cut off mid-stream.
pub(crate) async fn read_body_capped(
    response: reqwest::Response,
    cap: u64,
    context: &str,
) -> Result<Vec<u8>, String> {
    if let Some(declared) = response.content_length()
        && declared > cap
    {
        return Err(format!(
            "{context} response is too large ({declared} bytes; limit {cap})"
        ));
    }
    let mut response = response;
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| {
        format!(
            "Failed to read {context} response: {}",
            redact_log_text(&e.to_string())
        )
    })? {
        if body_over_cap(body.len() as u64, chunk.len() as u64, cap) {
            return Err(format!("{context} response exceeds the {cap}-byte limit"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub latest_tag: String,
    pub html_url: String,
    pub is_newer: bool,
}

#[derive(Debug, Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
}

/// A parsed version: (major, minor, patch, prerelease); strict triplet only.
fn parse_semver_triplet(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed).trim();
    let (major, minor, patch) = crate::core::app_update::parse_version_tuple(trimmed)?;
    let without_build = trimmed.split('+').next()?;
    let prerelease = without_build
        .split_once('-')
        .map(|(_, pre)| pre.to_string());
    Some((major, minor, patch, prerelease))
}
/// Semver precedence: core first; a release outranks each of its
/// prereleases; prerelease identifiers compare numerically when both are
/// numeric, numeric identifiers rank below alphanumeric ones, and a longer
/// identifier list outranks a shorter prefix-equal one (semver §11).
fn compare_semver(
    a: &(u64, u64, u64, Option<String>),
    b: &(u64, u64, u64, Option<String>),
) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let core = (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2));
    if core != Ordering::Equal {
        return core;
    }
    match (&a.3, &b.3) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(left), Some(right)) => {
            let mut left_parts = left.split('.');
            let mut right_parts = right.split('.');
            loop {
                match (left_parts.next(), right_parts.next()) {
                    (None, None) => return Ordering::Equal,
                    (None, Some(_)) => return Ordering::Less,
                    (Some(_), None) => return Ordering::Greater,
                    (Some(l), Some(r)) => {
                        let ordering = match (l.parse::<u64>(), r.parse::<u64>()) {
                            (Ok(l_num), Ok(r_num)) => l_num.cmp(&r_num),
                            (Ok(_), Err(_)) => Ordering::Less,
                            (Err(_), Ok(_)) => Ordering::Greater,
                            _ => l.cmp(r),
                        };
                        if ordering != Ordering::Equal {
                            return ordering;
                        }
                    }
                }
            }
        }
    }
}

/// result at 64 characters so a hostile tag cannot blow out the chip layout
/// or spoof the displayed version via directional overrides.
pub(crate) fn sanitized_tag_for_display(raw: &str) -> String {
    raw.chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(
                    c,
                    '\u{061C}'
                        | '\u{200B}'..='\u{200F}'
                        | '\u{202A}'..='\u{202E}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{FEFF}'
                )
        })
        .take(64)
        .collect()
}

/// Returns true if `latest_tag` parses to a strictly higher version than `current`.
pub fn is_newer_version(current: &str, latest_tag: &str) -> bool {
    match (
        parse_semver_triplet(current),
        parse_semver_triplet(latest_tag),
    ) {
        (Some(cur), Some(lat)) => compare_semver(&lat, &cur) == std::cmp::Ordering::Greater,
        _ => false,
    }
}

/// Opt-in manual check against GitHub Releases using the caller's HTTP client (proxy-aware).
/// The caller passes the engine's redirectless transfer client; redirects are
/// followed through the origin-guarded manual loop so an https -> http
/// downgrade or a non-http scheme is rejected (LG-008).
pub async fn check_latest_release(
    client: &Client,
    current_version: &str,
) -> Result<UpdateInfo, String> {
    check_latest_release_at(client, LATEST_RELEASE_API, current_version).await
}

async fn check_latest_release_at(
    client: &Client,
    api_url: &str,
    current_version: &str,
) -> Result<UpdateInfo, String> {
    let ua = format!("LeanGet/{current_version}");
    // The guarded-redirect loop does not carry the builder timeout onto
    // later hops, so send + body read share one explicit budget (LG-008):
    // prompt headers followed by a stalled body cannot hang unbounded.
    let expected_origin = url::Url::parse(api_url).map(|u| u.origin()).ok();
    let body = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let resp = crate::core::http::send_with_origin_guarded_redirects(
            client,
            client.get(api_url).header(USER_AGENT, ua),
        )
        .await
        .map_err(|e| format!("Update check failed: {}", redact_log_text(&e.to_string())))?;
        // LG-R20-006: the guarded-redirect loop follows same-scheme hops to
        // ANY origin; release metadata is only trustworthy from the origin
        // that was asked. A redirect chain ending on a foreign origin
        // (different scheme/host/port) is rejected before the body is read,
        // so a hostile redirector cannot feed a forged "latest release".
        let actual_origin = resp.url().origin();
        if expected_origin.as_ref() != Some(&actual_origin) {
            crate::io::diag::note(&format!(
                "update check: release metadata redirected to a different origin (expected {}, got {})",
                expected_origin
                    .as_ref()
                    .map(|o| o.ascii_serialization())
                    .unwrap_or_else(|| "<invalid api url>".to_string()),
                actual_origin.ascii_serialization()
            ));
            return Err(
                "Update check failed: release metadata redirected to a different origin"
                    .to_string(),
            );
        }
        if !resp.status().is_success() {
            return Err(format!(
                "GitHub returned HTTP {}{}",
                resp.status(),
                status_hint(resp.status())
            ));
        }
        read_body_capped(resp, MAX_FEED_JSON_BYTES, "release").await
    })
    .await
    .map_err(|_| "Update check failed: timed out after 10 seconds".to_string())??;
    let release: GitHubRelease =
        serde_json::from_slice(&body).map_err(|e| format!("Invalid release metadata: {e}"))?;

    let is_newer = is_newer_version(current_version, &release.tag_name);
    Ok(UpdateInfo {
        latest_tag: release.tag_name,
        html_url: pinned_release_url(&release.html_url),
        is_newer,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn update_check_rejects_unsupported_redirect_scheme_and_follows_https_redirects() {
        use crate::core::http::build_redirectless_http_client;
        use crate::core::test_support::{Handler, ParsedReq, Step, head_ok, spawn_script_server};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // Unsupported scheme on the redirect chain is rejected (LG-008).
        let (url, _log, server) = spawn_script_server(Arc::new(|_req: &ParsedReq| {
            vec![Step::Write(
                b"HTTP/1.1 302 Found\r\nLocation: file:///etc/passwd\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
            )]
        }) as Handler)
            .await;
        let client = build_redirectless_http_client(None).expect("client");
        let err = check_latest_release_at(&client, &url, "0.1.0")
            .await
            .expect_err("a file-scheme redirect must be rejected on the update path");
        assert!(
            err.contains("unsupported URL scheme"),
            "unexpected error: {err}"
        );
        server.abort();

        // A normal http(s) redirect is still followed to the release JSON.
        let hits = Arc::new(AtomicUsize::new(0));
        let hits2 = Arc::clone(&hits);
        let body: Vec<u8> =
            br#"{"tag_name":"v9.9.9","html_url":"https://github.com/rolarocka/LeanGet/releases/tag/v9.9.9"}"#
                .to_vec();
        let (url, _log, server) = spawn_script_server(Arc::new(move |_req: &ParsedReq| {
            if hits2.fetch_add(1, Ordering::SeqCst) == 0 {
                vec![Step::Write(
                    b"HTTP/1.1 302 Found\r\nLocation: /final\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                        .to_vec(),
                )]
            } else {
                vec![Step::Write(head_ok(body.len(), "")), Step::Write(body.clone())]
            }
        }) as Handler)
            .await;
        let info = check_latest_release_at(&client, &url, "0.1.0")
            .await
            .expect("redirected release JSON must be accepted");
        assert_eq!(info.latest_tag, "v9.9.9");
        assert!(info.is_newer);
        server.abort();
    }

    #[test]
    fn semver_comparison_handles_v_prefix_and_prereleases() {
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.0", "0.1.1"));
        assert!(is_newer_version("0.1.9", "v1.0.0"));
        assert!(!is_newer_version("0.2.0", "v0.2.0"));
        assert!(!is_newer_version("0.2.0", "v0.1.9"));
        assert!(!is_newer_version("0.2.0", "invalid"));
        // LG-035: a malformed minor/patch must fail the parse instead of
        // silently mapping to 0 (which could invent a newer version), and a
        // prerelease of the same core version is not newer than the release.
        assert!(!is_newer_version("0.5.2", "v1.abc.9"));
        assert!(!is_newer_version("0.5.2", "v1.2.x"));
        assert!(!is_newer_version("1.0.0", "v1.0.0-beta"));
        assert!(is_newer_version("1.0.0-beta", "v1.0.0"));
        assert!(is_newer_version("1.0.0-alpha", "v1.0.0-beta"));
    }

    #[test]
    fn strict_triplet_rejects_missing_and_extra_parts() {
        // Non-strict tags must never prompt, however large the leading
        // number looks under the old lenient default-to-zero parse.
        for tag in [
            "v1",
            "v1.2",
            "1.2",
            "1",
            "",
            "v",
            "1.2.3.4",
            "v1.2.3.4",
            "9.9.9.9",
            "vv9.9.9",
            "v9.9.x",
            "v9..9",
            "v9.9.9-",
            "v9.9.9-beta..1",
        ] {
            assert!(
                !is_newer_version("0.1.0", tag),
                "{tag:?} is not a strict MAJOR.MINOR.PATCH and must not prompt"
            );
        }
        // A full strict triplet with a single v/V prefix still prompts.
        assert!(is_newer_version("0.1.0", "v0.2.0"));
        assert!(is_newer_version("0.1.0", "V0.2.0"));
        assert!(is_newer_version("0.1.0", "0.2.0"));
        // A non-strict *current* version never prompts either.
        assert!(!is_newer_version("0.1", "v9.9.9"));
        assert!(!is_newer_version("v0.1.0.1", "v9.9.9"));
    }

    #[test]
    fn prerelease_suffix_follows_valid_release_version_semantics() {
        // `app_update::valid_release_version` accepts a validated suffix and
        // `parse_version_tuple` strips it for the compare: `v0.6.0-beta`
        // compares as triplet (0, 6, 0).
        assert!(is_newer_version("0.5.1", "v0.6.0-beta"));
        assert!(is_newer_version("0.5.1", "v0.6.0-beta.1+build5"));
        assert!(!is_newer_version("0.6.0", "v0.6.0-beta"));
        assert!(!is_newer_version("0.6.1", "v0.6.0-beta"));
        // Malformed suffixes are rejected by the same validator.
        for tag in ["v0.6.0-", "v0.6.0-beta..1", "v0.6.0-beta/../x"] {
            assert!(
                !is_newer_version("0.5.1", tag),
                "{tag:?} has an invalid suffix and must not prompt"
            );
        }
    }

    #[test]
    fn sanitized_tag_strips_bidi_and_controls_and_caps_at_64_chars() {
        assert_eq!(
            sanitized_tag_for_display("v0.6.0-beta.1+build5"),
            "v0.6.0-beta.1+build5"
        );
        // Directional-override / zero-width spoofing chars are removed.
        assert_eq!(
            sanitized_tag_for_display("v1\u{202E}2\u{200B}3\u{2066}\u{061C}\u{FEFF}"),
            "v123"
        );
        // C0/C1 controls are removed, not rendered.
        assert_eq!(
            sanitized_tag_for_display("v1\u{0}\u{1F}\u{7F}\u{85}2"),
            "v12"
        );
        // Length cap counts characters (multibyte-safe), applied after stripping.
        let long = format!("{}\u{202E}{}", "a".repeat(80), "é".repeat(80));
        let cleaned = sanitized_tag_for_display(&long);
        assert_eq!(cleaned.chars().count(), 64);
        assert_eq!(cleaned, "a".repeat(64));
    }

    #[tokio::test]
    async fn not_newer_feed_tag_is_not_newer_so_current_version_is_displayed() {
        // Display contract (LG-R16-004): the portable UpToDate branch in
        // `settings_view` shows the binary's own version
        // (`env!("CARGO_PKG_VERSION")`), never the feed tag. The gate for
        // that branch is `is_newer` from this feed parse: an older feed tag
        // must report not-newer (while its raw tag stays available only for
        // the Release prompt, where it is sanitized before display).
        use crate::core::http::build_redirectless_http_client;
        use crate::core::test_support::{Handler, ParsedReq, Step, head_ok, spawn_script_server};
        use std::sync::Arc;

        let body: Vec<u8> =
            br#"{"tag_name":"v0.0.1","html_url":"https://github.com/rolarocka/LeanGet/releases/tag/v0.0.1"}"#
                .to_vec();
        let (url, _log, server) = spawn_script_server(Arc::new(move |_req: &ParsedReq| {
            vec![
                Step::Write(head_ok(body.len(), "")),
                Step::Write(body.clone()),
            ]
        }) as Handler)
        .await;
        let client = build_redirectless_http_client(None).expect("client");
        let info = check_latest_release_at(&client, &url, "0.1.0")
            .await
            .expect("older release JSON must be accepted");
        server.abort();
        assert_eq!(info.latest_tag, "v0.0.1");
        assert!(
            !info.is_newer,
            "older feed tag must take the UpToDate branch"
        );
        // The binary's own version is a strict triplet and is what that
        // branch displays; it is never the (here older) feed tag.
        assert!(parse_semver_triplet(env!("CARGO_PKG_VERSION")).is_some());
        assert_ne!(info.latest_tag, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn release_urls_are_pinned_to_this_repository() {
        // Genuine tag pages pass through unchanged (query/fragment included).
        assert_eq!(
            pinned_release_url("https://github.com/rolarocka/LeanGet/releases/tag/v0.2.0"),
            "https://github.com/rolarocka/LeanGet/releases/tag/v0.2.0"
        );
        assert_eq!(
            pinned_release_url("https://github.com/rolarocka/LeanGet/releases/tag/v0.2.0#assets"),
            "https://github.com/rolarocka/LeanGet/releases/tag/v0.2.0#assets"
        );
        // The parsed (canonicalized) form is returned, so characters the URL
        // parser strips (tab CR LF) cannot ride along in the offered URL.
        assert_eq!(
            pinned_release_url("https://github.com/rolarocka/LeanGet/releases/tag/v0.2.0\t"),
            "https://github.com/rolarocka/LeanGet/releases/tag/v0.2.0"
        );
        // Everything else falls back to the canonical page.
        for foreign in [
            "https://evil.example/rolarocka/LeanGet/releases/tag/v9.9.9",
            "http://github.com/rolarocka/LeanGet/releases/tag/v0.2.0",
            "https://github.com/someoneelse/LeanGet/releases/tag/v0.2.0",
            "https://github.com/rolarocka/other/releases/tag/v0.2.0",
            "https://github.com@evil.example/rolarocka/LeanGet/releases/tag/v0.2.0",
            // LG-010: userinfo and non-default ports are not the pinned page.
            "https://user:pass@github.com/rolarocka/LeanGet/releases/tag/v0.2.0",
            "https://user@github.com/rolarocka/LeanGet/releases/tag/v0.2.0",
            "https://github.com:4443/rolarocka/LeanGet/releases/tag/v0.2.0",
            "not a url",
            "",
        ] {
            assert_eq!(
                pinned_release_url(foreign),
                CANONICAL_RELEASES_URL,
                "{foreign:?} must not be offered"
            );
        }
    }

    #[test]
    fn private_or_missing_release_assets_get_a_hint() {
        assert_eq!(
            status_hint(reqwest::StatusCode::NOT_FOUND),
            " (release assets must be public)"
        );
        assert_eq!(status_hint(reqwest::StatusCode::INTERNAL_SERVER_ERROR), "");
    }

    // LG-R20-006: a redirect chain that ends on a different origin (here a
    // second loopback port) is rejected before the body is read — even when
    // the foreign origin serves perfectly valid strict v9.9.9 JSON, no
    // UpdateInfo (and therefore no prompt) may come out of it. The existing
    // same-origin redirect test above covers the still-accepted path.
    #[tokio::test]
    async fn update_check_rejects_redirect_to_a_different_origin() {
        use crate::core::http::build_redirectless_http_client;
        use crate::core::test_support::{Handler, ParsedReq, Step, head_ok, spawn_script_server};
        use std::sync::Arc;

        let body: Vec<u8> =
            br#"{"tag_name":"v9.9.9","html_url":"https://github.com/rolarocka/LeanGet/releases/tag/v9.9.9"}"#
                .to_vec();
        let foreign_body = body.clone();
        let (foreign_url, _log2, foreign_server) =
            spawn_script_server(Arc::new(move |_req: &ParsedReq| {
                vec![
                    Step::Write(head_ok(foreign_body.len(), "")),
                    Step::Write(foreign_body.clone()),
                ]
            }) as Handler)
            .await;

        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: {foreign_url}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        )
        .into_bytes();
        let (url, _log, server) = spawn_script_server(Arc::new(move |_req: &ParsedReq| {
            vec![Step::Write(redirect.clone())]
        }) as Handler)
        .await;

        let client = build_redirectless_http_client(None).expect("client");
        let err = check_latest_release_at(&client, &url, "0.1.0")
            .await
            .expect_err("cross-origin redirect must be rejected despite valid v9.9.9 JSON");
        assert!(err.contains("different origin"), "unexpected error: {err}");
        server.abort();
        foreign_server.abort();
    }

    #[test]
    fn response_size_caps_reject_at_the_boundary_and_beyond() {
        assert!(!body_over_cap(0, MAX_FEED_JSON_BYTES, MAX_FEED_JSON_BYTES));
        assert!(body_over_cap(1, MAX_FEED_JSON_BYTES, MAX_FEED_JSON_BYTES));
        assert!(body_over_cap(u64::MAX, 1, MAX_FEED_JSON_BYTES));
    }
}

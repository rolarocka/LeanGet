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

/// A parsed version: `(major, minor, patch, prerelease)`. Missing minor or
/// patch components default to `0`, but a present-but-malformed component
/// (or a fourth component) fails the whole parse (LG-035) instead of
/// silently mapping to `0`, which could invent a newer version.
fn parse_semver_triplet(raw: &str) -> Option<(u64, u64, u64, Option<String>)> {
    let trimmed = raw.trim();
    let trimmed = trimmed.strip_prefix(['v', 'V']).unwrap_or(trimmed).trim();
    let without_build = trimmed.split('+').next()?;
    let (core, prerelease) = match without_build.split_once('-') {
        Some((core, pre)) => {
            if pre.is_empty() {
                return None;
            }
            (core, Some(pre.to_string()))
        }
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u64>().ok()?;
    let minor = match parts.next() {
        Some(part) => part.parse::<u64>().ok()?,
        None => 0,
    };
    let patch = match parts.next() {
        Some(part) => part.parse::<u64>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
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
    let body = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let resp = crate::core::http::send_with_origin_guarded_redirects(
            client,
            client.get(api_url).header(USER_AGENT, ua),
        )
        .await
        .map_err(|e| format!("Update check failed: {}", redact_log_text(&e.to_string())))?;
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

    #[test]
    fn response_size_caps_reject_at_the_boundary_and_beyond() {
        assert!(!body_over_cap(0, MAX_FEED_JSON_BYTES, MAX_FEED_JSON_BYTES));
        assert!(body_over_cap(1, MAX_FEED_JSON_BYTES, MAX_FEED_JSON_BYTES));
        assert!(body_over_cap(u64::MAX, 1, MAX_FEED_JSON_BYTES));
    }
}

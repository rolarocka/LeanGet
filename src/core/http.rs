//! HTTP probing, request building and response-header helpers.

use std::path::Path;
use std::time::Duration;

use reqwest::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE,
    CONTENT_TYPE, COOKIE, DATE, ETAG, LAST_MODIFIED, RANGE, REFERER, RETRY_AFTER, USER_AGENT,
};
use reqwest::{Client, Proxy, Response, StatusCode};
use tokio::sync::watch;
use url::Url;

use crate::core::engine::*;
use crate::core::filename::resolve_filename;
use crate::core::model::{DownloadItem, PartMeta};
use crate::core::ranged::TaskAbort;

pub(in crate::core) const MULTI_SEGMENT_MIN_BYTES: u64 = 64 * 1024;

pub(in crate::core) fn build_http_client(proxy_url: Option<&str>) -> Result<Client, EngineError> {
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // Body-read stalls are enforced per chunk via `self.read_idle_timeout` rather than
        // `reqwest::ClientBuilder::read_timeout`, which would also abort slow-first-byte
        // response headers.
        .tcp_nodelay(true)
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::limited(10))
        // reqwest would otherwise set `Referer: <previous hop URL>` on every redirect, leaking a
        // download URL with signed query tokens to the redirect target.
        .referer(false);
    if let Some(raw) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        let proxy = Proxy::all(raw).map_err(EngineError::ClientInit)?;
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(EngineError::ClientInit)
}

#[derive(Debug, Clone)]
pub(in crate::core) struct ProbeResult {
    pub(in crate::core) final_url: String,
    pub(in crate::core) total_bytes: Option<u64>,
    pub(in crate::core) supports_ranges: bool,
    pub(in crate::core) etag: Option<String>,
    pub(in crate::core) last_modified: Option<String>,
    pub(in crate::core) date: Option<String>,
    pub(in crate::core) content_disposition: Option<String>,
    pub(in crate::core) content_type: Option<String>,
}

pub(in crate::core) fn is_html_interstitial(content_type: Option<&str>, filename: &str) -> bool {
    let Some(ct) = content_type else {
        return false;
    };
    let mime = ct.split(';').next().unwrap_or("").trim();
    if !mime.eq_ignore_ascii_case("text/html")
        && !mime.eq_ignore_ascii_case("application/xhtml+xml")
    {
        return false;
    }
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    !ext.eq_ignore_ascii_case("html")
        && !ext.eq_ignore_ascii_case("htm")
        && !ext.eq_ignore_ascii_case("xhtml")
}

pub(in crate::core) fn is_strong_etag(etag: &str) -> bool {
    let bytes = etag.as_bytes();
    bytes.len() >= 2 && bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"'
}

/// Parses an IMF-fixdate / RFC 1123 timestamp (`Thu, 01 Jan 1970 00:00:00 GMT`) into a monotonic
/// comparable second count (`YYYYMMDDHHMMSS`-like packed integer is insufficient across months;
/// use days-since-epoch).
pub(in crate::core) fn parse_imf_date_unix(raw: &str) -> Option<i64> {
    let (_, rest) = raw.trim().split_once(',')?;
    let parts: Vec<&str> = rest.split_whitespace().collect();
    if parts.len() < 5 {
        return None;
    }
    let day: i64 = parts[0].parse().ok()?;
    let month: i64 = match parts[1] {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    };
    let year: i64 = parts[2].parse().ok()?;
    let hms: Vec<&str> = parts[3].split(':').collect();
    if hms.len() != 3 {
        return None;
    }
    let hour: i64 = hms[0].parse().ok()?;
    let min: i64 = hms[1].parse().ok()?;
    let sec: i64 = hms[2].parse().ok()?;

    // Howard Hinnant's civil-from-days inverse for UTC unix seconds.
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hour * 3600 + min * 60 + sec)
}

/// Weak ETags (`W/`) are not valid in `If-Range`; fall back to a strong `Last-Modified`
/// validator when available (`Date` at least 1 second newer, or `Date` absent).
pub(in crate::core) fn if_range_validator(meta: &PartMeta, response_date: Option<&str>) -> Option<String> {
    if let Some(etag) = meta.etag.as_deref()
        && is_strong_etag(etag)
    {
        return Some(etag.to_string());
    }
    let lm = meta.last_modified.as_deref()?;
    if let (Some(lm_ts), Some(date_ts)) = (
        parse_imf_date_unix(lm),
        response_date.and_then(parse_imf_date_unix),
    ) && date_ts.saturating_sub(lm_ts) < 1
    {
        return None;
    }
    Some(lm.to_string())
}

pub(in crate::core) fn validators_match(meta: &PartMeta, probe: &ProbeResult) -> bool {
    // Only a validator that can actually be used for If-Range may authorize a resume. A weak
    // ETag is not a strong validator; if there is no strong ETag we fall back to Last-Modified.
    if meta.etag.as_deref().is_some_and(is_strong_etag) {
        return matches!(
            (&meta.etag, &probe.etag),
            (Some(a), Some(b)) if a == b && is_strong_etag(b)
        );
    }
    if let (Some(a), Some(b)) = (&meta.last_modified, &probe.last_modified) {
        return a == b;
    }
    false
}

/// True when both URLs share scheme, host and effective port. Used to keep browser cookies
/// scoped to the origin for which the extension collected them.
pub(in crate::core) fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    a.origin() == b.origin()
}

/// Keeps the full referrer for same-origin requests. For cross-origin redirects only the origin
/// is forwarded, so a page URL containing tokens is not leaked to another host.
pub(in crate::core) fn referer_for_request(referrer: &str, request_url: &str) -> Option<String> {
    let mut parsed = Url::parse(referrer).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    if same_origin(parsed.as_str(), request_url) {
        Some(parsed.to_string())
    } else {
        Some(parsed.origin().ascii_serialization())
    }
}

/// Origin of an http(s) referrer (`https://host[:port]`), without path, query or credentials.
pub(in crate::core) fn origin_only_referer(referrer: &str) -> Option<String> {
    let parsed = Url::parse(referrer).ok()?;
    matches!(parsed.scheme(), "http" | "https").then(|| parsed.origin().ascii_serialization())
}

pub(in crate::core) fn header_str(headers: &reqwest::header::HeaderMap, name: reqwest::header::HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub(in crate::core) fn parse_content_range_total(value: &str) -> Option<u64> {
    let (_, total_str) = value.rsplit_once('/')?;
    if total_str.trim() == "*" {
        return None;
    }
    total_str.trim().parse::<u64>().ok()
}

/// Returns the first byte offset of a `Content-Range: bytes <start>-<end>/<total>` value.
pub(in crate::core) fn parse_content_range_start(value: &str) -> Option<u64> {
    let rest = value.trim().strip_prefix("bytes")?.trim_start();
    let (range, _) = rest.split_once('/')?;
    let (start, _) = range.split_once('-')?;
    start.trim().parse::<u64>().ok()
}

pub(in crate::core) fn is_retryable_status(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

/// Adds an actionable hint to anti-bot status codes (Cloudflare challenge/block) instead of
/// surfacing a bare `HTTP 403`, which users cannot act on.
pub(in crate::core) fn describe_status(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> String {
    let base = format!("HTTP {status}");
    let challenge = headers
        .get("cf-mitigated")
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.eq_ignore_ascii_case("challenge"));
    if challenge {
        return format!("{base} (Cloudflare browser challenge — download it in the browser)");
    }
    let cloudflare = headers
        .get(reqwest::header::SERVER)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.to_ascii_lowercase().contains("cloudflare"));
    if cloudflare && matches!(status.as_u16(), 403 | 429 | 503) {
        return format!("{base} (Cloudflare/anti-bot block — download it in the browser)");
    }
    base
}

pub(in crate::core) fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(RETRY_AFTER)?.to_str().ok()?.trim();
    let secs = raw.parse::<u64>().ok()?;
    Some(Duration::from_secs(secs.clamp(1, RETRY_AFTER_MAX_SECS)))
}

/// Upper bound for a server-supplied `Retry-After` that we are willing to honor.
pub(in crate::core) const RETRY_AFTER_MAX_SECS: u64 = 120;

/// Wait before retrying a rate-limited (`429`/`503`) request. Honors `Retry-After` when present,
/// otherwise backs off exponentially (5, 10, 20, 40, then 60 s) so a short server-side rate
/// limit does not exhaust the retry budget within a few seconds.
pub(in crate::core) fn rate_limit_delay(
    retry_after: Option<Duration>,
    consecutive_failures: u32,
) -> Duration {
    retry_after.unwrap_or_else(|| {
        let exp = consecutive_failures.min(4);
        Duration::from_secs((5u64 << exp).min(60))
    })
}

impl DownloadEngine {
    /// Sends a request while enforcing the header timeout and reacting to pause/removal. The
    /// body read timeout is applied later, per chunk, so slow but progressing downloads survive.
    pub(in crate::core) async fn send_with_cancel(
        &self,
        request: reqwest::RequestBuilder,
        cancel_rx: &watch::Receiver<StopReason>,
    ) -> Result<Response, TaskAbort> {
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running => {}
        }

        let mut cancel = cancel_rx.clone();
        tokio::select! {
            biased;
            _ = cancel.changed() => match *cancel.borrow() {
                StopReason::Pause => Err(TaskAbort::Paused),
                StopReason::CancelRemove => Err(TaskAbort::Removed),
                StopReason::Running => Err(TaskAbort::Failed(
                    "download stop state changed unexpectedly".to_string(),
                )),
            },
            result = tokio::time::timeout(self.header_timeout, request.send()) => {
                match result {
                    Ok(Ok(response)) => Ok(response),
                    Ok(Err(err)) => Err(TaskAbort::Failed(err.to_string())),
                    Err(_) => Err(TaskAbort::Failed(format!(
                        "request header timeout after {}s",
                        self.header_timeout.as_secs()
                    ))),
                }
            }
        }
    }

    pub(in crate::core) async fn probe_url(
        &self,
        item: &DownloadItem,
        cancel_rx: &watch::Receiver<StopReason>,
    ) -> Result<ProbeResult, TaskAbort> {
        let client = self.http_client();
        let head_req = self
            .attach_headers(client.head(&item.url), item, &item.url, false)
            .header(ACCEPT_ENCODING, "identity");
        let head_resp = self.send_with_cancel(head_req, cancel_rx).await?;

        if head_resp.status().is_success() {
            let final_url = head_resp.url().to_string();
            let headers = head_resp.headers();
            let cd = header_str(headers, CONTENT_DISPOSITION);
            let ct = header_str(headers, CONTENT_TYPE);
            let effective_name = resolve_filename(cd.as_deref(), &final_url, Some(&item.filename));
            let has_attachment = cd
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains("attachment"));
            if !has_attachment && is_html_interstitial(ct.as_deref(), &effective_name) {
                return Err(TaskAbort::Failed(
                    "Server returned a web page instead of a file (login or confirmation may be required)"
                        .to_string(),
                ));
            }
            let total_bytes = headers
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let supports_ranges = headers
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("bytes"))
                && total_bytes.is_some_and(|n| n >= MULTI_SEGMENT_MIN_BYTES);

            return Ok(ProbeResult {
                final_url,
                total_bytes,
                supports_ranges,
                etag: header_str(headers, ETAG),
                last_modified: header_str(headers, LAST_MODIFIED),
                date: header_str(headers, DATE),
                content_disposition: cd,
                content_type: ct,
            });
        }

        // Fallback to GET with Range: bytes=0-0 when HEAD is rejected for any reason (many
        // servers answer HEAD with 403/404/400 while serving GET); a failing GET reports its own
        // status as the final error.
        {
            let get_req = self
                .build_get_request(item)
                .header(RANGE, "bytes=0-0")
                .header(ACCEPT_ENCODING, "identity");
            let get_resp = self.send_with_cancel(get_req, cancel_rx).await?;
            let final_url = get_resp.url().to_string();
            let status = get_resp.status();
            let headers = get_resp.headers();
            if status == StatusCode::RANGE_NOT_SATISFIABLE {
                let total_from_range = headers
                    .get(CONTENT_RANGE)
                    .and_then(|v| v.to_str().ok())
                    .and_then(parse_content_range_total);
                if total_from_range == Some(0) {
                    return Ok(ProbeResult {
                        final_url,
                        total_bytes: Some(0),
                        supports_ranges: false,
                        etag: header_str(headers, ETAG),
                        last_modified: header_str(headers, LAST_MODIFIED),
                        date: header_str(headers, DATE),
                        content_disposition: header_str(headers, CONTENT_DISPOSITION),
                        content_type: header_str(headers, CONTENT_TYPE),
                    });
                }
                return Err(TaskAbort::Failed(describe_status(status, headers)));
            }
            if !status.is_success() {
                if matches!(
                    status,
                    StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
                ) {
                    self.record_host_throttle(&final_url, 1);
                }
                return Err(TaskAbort::Failed(describe_status(status, headers)));
            }
            let cd = header_str(headers, CONTENT_DISPOSITION);
            let ct = header_str(headers, CONTENT_TYPE);
            let effective_name = resolve_filename(cd.as_deref(), &final_url, Some(&item.filename));
            let has_attachment = cd
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains("attachment"));
            if !has_attachment && is_html_interstitial(ct.as_deref(), &effective_name) {
                return Err(TaskAbort::Failed(
                    "Server returned a web page instead of a file (login or confirmation may be required)"
                        .to_string(),
                ));
            }
            let total_from_range = headers
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total);
            let total_bytes = total_from_range.or_else(|| {
                if status == StatusCode::OK {
                    headers
                        .get(CONTENT_LENGTH)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| s.parse::<u64>().ok())
                } else {
                    None
                }
            });
            let supports_ranges = status == StatusCode::PARTIAL_CONTENT
                && total_bytes.is_some_and(|n| n >= MULTI_SEGMENT_MIN_BYTES);

            Ok(ProbeResult {
                final_url,
                total_bytes,
                supports_ranges,
                etag: header_str(headers, ETAG),
                last_modified: header_str(headers, LAST_MODIFIED),
                date: header_str(headers, DATE),
                content_disposition: cd,
                content_type: ct,
            })
        }
    }

    /// Probe GET to the original URL. Like the probe HEAD it may still be redirected, so the
    /// referrer is origin-only (see [`Self::attach_headers`]).
    pub(in crate::core) fn build_get_request(&self, item: &DownloadItem) -> reqwest::RequestBuilder {
        let client = self.http_client();
        self.attach_headers(client.get(&item.url), item, &item.url, false)
    }

    /// GET to the resolved `probe.final_url`, where the redirect chain was already followed.
    pub(in crate::core) fn build_get_request_url(&self, url: &str, item: &DownloadItem) -> reqwest::RequestBuilder {
        let client = self.http_client();
        self.attach_headers(client.get(url), item, url, true)
    }

    /// `full_referrer` allows the full page URL for a same-origin request. Requests that may still
    /// be redirected pass `false`: reqwest forwards the header unchanged to every hop, so a page
    /// URL with tokens would otherwise reach the redirect target.
    pub(in crate::core) fn attach_headers(
        &self,
        mut req: reqwest::RequestBuilder,
        item: &DownloadItem,
        request_url: &str,
        full_referrer: bool,
    ) -> reqwest::RequestBuilder {
        if let Some(ref ua) = item.user_agent {
            req = req.header(USER_AGENT, ua);
        }
        if let Some(referer) = item.referrer.as_deref().and_then(|value| {
            if full_referrer {
                referer_for_request(value, request_url)
            } else {
                origin_only_referer(value)
            }
        }) {
            req = req.header(REFERER, referer);
        }
        // The browser collected these cookies for the original download URL. A redirect to a
        // different origin must not receive them.
        if same_origin(&item.url, request_url)
            && let Some(ref cookies) = item.cookies
        {
            req = req.header(COOKIE, cookies);
        }
        req
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::test_support::*;
    use std::fs;
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use crate::core::model::*;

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
    fn retry_after_allows_up_to_two_minutes() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::RETRY_AFTER, "90".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(90)));
        headers.insert(reqwest::header::RETRY_AFTER, "9999".parse().unwrap());
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(120)));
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
    fn origin_policy_helpers_are_strict_and_origin_only_for_cross_origin_referrers() {
        assert!(same_origin("http://example.com/a", "http://example.com:80/b"));
        assert!(same_origin("https://example.com/a", "https://example.com/b"));
        assert!(!same_origin("http://example.com/a", "https://example.com/a"));
        assert!(!same_origin("http://example.com/a", "http://example.com:8080/a"));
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
            &PartMeta { etag: Some("W/\"v1\"".to_string()), ..base_meta.clone() },
            &ProbeResult { etag: Some("W/\"v1\"".to_string()), ..probe.clone() },
        ));
        assert!(validators_match(
            &PartMeta { etag: Some("\"v1\"".to_string()), ..base_meta.clone() },
            &ProbeResult { etag: Some("\"v1\"".to_string()), ..probe.clone() },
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
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
        assert_eq!(fs::read(&done.target_path).expect("read target"), body);

        let get = target_log
            .lock()
            .expect("target log")
            .iter()
            .find(|r| r.method.eq_ignore_ascii_case("GET"))
            .cloned()
            .expect("GET reached redirect target");
        assert_eq!(get.header("cookie"), None, "cookie leaked to redirect target");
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
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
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
        let (url, _log, server) =
            spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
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
        let (url, _log, server) =
            spawn_script_server(Arc::new(|_req| vec![Step::Hang])).await;
        let engine = engine_with_header_timeout(&dir, Duration::from_secs(10));
        let mut rx = engine.subscribe();
        let id = add_url(&engine, &url);

        wait_within(&mut rx, id, |s| matches!(s, DownloadStatus::Probing), 5)
            .await
            .expect("download probes");
        engine.cancel_remove(id, false);

        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let removed = !engine
                .state
                .lock()
                .expect("state")
                .active
                .contains_key(&id);
            if removed {
                break;
            }
            assert!(Instant::now() < deadline, "cancel did not release the header wait");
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
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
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
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_vec(),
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

    // E6: weak ETags are not valid for If-Range; prefer Last-Modified, else no validator.
    #[tokio::test]
    async fn weak_etag_is_not_used_as_if_range() {
        let weak_only = if_range_values(Some("W/\"v1\""), None).await;
        assert!(!weak_only.is_empty());
        assert!(weak_only.iter().all(Option::is_none), "{weak_only:?}");

        let lm = "Wed, 21 Oct 2015 07:28:00 GMT";
        let weak_and_lm = if_range_values(Some("W/\"v1\""), Some(lm)).await;
        assert!(!weak_and_lm.is_empty());
        assert!(weak_and_lm.iter().all(|v| v.as_deref() == Some(lm)), "{weak_and_lm:?}");
    }

    // E6 control: a strong ETag still drives If-Range.
    #[tokio::test]
    async fn strong_etag_is_still_used_as_if_range() {
        let strong = if_range_values(Some("\"v1\""), None).await;
        assert!(!strong.is_empty());
        assert!(strong.iter().all(|v| v.as_deref() == Some("\"v1\"")), "{strong:?}");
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
        assert!(matches!(done.status, DownloadStatus::Completed), "{:?}", done.status);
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

    // E9: a 206 whose Content-Range does not start at the requested offset must fail loudly.
    #[tokio::test]
    async fn content_range_start_mismatch_fails() {
        let dir = fresh_dir("e9a");
        let body = payload(100_000);
        let handler: Handler = Arc::new(move |req: &ParsedReq| {
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body.len(), "Accept-Ranges: bytes\r\n"))];
            }
            let (s, e) = req.range().unwrap_or((0, body.len() - 1));
            let len = e - s + 1;
            // Lies about the offset: always answers with the first `len` bytes.
            vec![
                Step::Write(partial_head(0, len - 1, body.len(), "")),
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

    #[test]
    fn content_range_start_parses_standard_forms() {
        assert_eq!(parse_content_range_start("bytes 100-199/1000"), Some(100));
        assert_eq!(parse_content_range_start("bytes 0-0/*"), Some(0));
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
}

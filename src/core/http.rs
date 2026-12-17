//! HTTP probing, request building and response-header helpers.

use std::path::Path;
use std::time::Duration;

use reqwest::header::{
    ACCEPT_ENCODING, ACCEPT_RANGES, AUTHORIZATION, CONTENT_DISPOSITION, CONTENT_LENGTH,
    CONTENT_RANGE, CONTENT_TYPE, COOKIE, DATE, ETAG, LAST_MODIFIED, LOCATION, RANGE, REFERER,
    RETRY_AFTER, USER_AGENT,
};
use reqwest::{Client, Proxy, Response, StatusCode};
use tokio::sync::watch;
use url::Url;

use crate::core::engine::*;
use crate::core::filename::resolve_filename;
use crate::core::model::{DownloadItem, PartMeta};
use crate::core::ranged::TaskAbort;

pub(in crate::core) const MULTI_SEGMENT_MIN_BYTES: u64 = 64 * 1024;

#[cfg(test)]
pub(in crate::core) fn build_http_client(proxy_url: Option<&str>) -> Result<Client, EngineError> {
    build_http_client_with_redirects(proxy_url, true)
}

/// Client for transfers that rebuild each redirect hop themselves, so `Referer` can be dropped
/// when an already-resolved URL redirects to another origin.
pub(in crate::core) fn build_redirectless_http_client(
    proxy_url: Option<&str>,
) -> Result<Client, EngineError> {
    build_http_client_with_redirects(proxy_url, false)
}

fn build_http_client_with_redirects(
    proxy_url: Option<&str>,
    follow_redirects: bool,
) -> Result<Client, EngineError> {
    let redirect_policy = if follow_redirects {
        reqwest::redirect::Policy::limited(10)
    } else {
        reqwest::redirect::Policy::none()
    };
    // Validate and normalize here as well: `set_proxy` receives raw UI text before
    // `Config::normalize` runs, and reqwest would otherwise accept an unsupported scheme and
    // fail later on every transfer.
    let proxy_url = match proxy_url {
        Some(raw) => crate::config::normalize_proxy_url(raw).map_err(EngineError::ProxyInvalid)?,
        None => None,
    };
    let mut builder = Client::builder()
        .connect_timeout(Duration::from_secs(15))
        // Body-read stalls are enforced per chunk via `self.read_idle_timeout` rather than
        // `reqwest::ClientBuilder::read_timeout`, which would also abort slow-first-byte
        // response headers.
        .tcp_nodelay(true)
        .pool_max_idle_per_host(16)
        .pool_idle_timeout(Duration::from_secs(60))
        .redirect(redirect_policy)
        // LeanGet always requests identity bytes, including for `Range` segments. Returning a
        // decompressed body here would shift every byte offset and corrupt resumed downloads.
        .no_gzip()
        // reqwest would otherwise set `Referer: <previous hop URL>` on every redirect, leaking a
        // download URL with signed query tokens to the redirect target.
        .referer(false)
        // P-05: without explicit windows HTTP/2 flow control stays at the 64 KiB default,
        // capping high-BDP CDN traffic (GitHub/Cloudflare); an adaptive window scales with
        // the connection's bandwidth-delay product, the explicit sizes are the starting point.
        .http2_adaptive_window(true)
        .http2_initial_stream_window_size(2u32 * 1024 * 1024)
        .http2_initial_connection_window_size(8u32 * 1024 * 1024);
    if let Some(raw) = proxy_url.as_deref() {
        let proxy = Proxy::all(raw).map_err(EngineError::ClientInit)?;
        builder = builder.proxy(proxy);
    }
    builder.build().map_err(EngineError::ClientInit)
}

/// Error from the manual redirect loop. Kept separate from `reqwest::Error` so callers can tell a
/// protocol/security rejection from a transport failure.
#[derive(Debug, thiserror::Error)]
pub(in crate::core) enum RedirectError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("redirect to unsupported URL scheme '{0}'")]
    UnsupportedScheme(String),
    #[error("too many redirects (limit {0})")]
    TooManyRedirects(usize),
}

/// Manually follows redirects for a client built with [`build_redirectless_http_client`].
/// `Referer`, `Cookie` and `Authorization` are dropped as soon as a hop changes origin, so a full
/// same-origin referrer or credentials cannot follow a cross-origin redirect of the already-resolved
/// download URL.
/// Scheme rejection for one redirect hop: foreign schemes are unsupported,
/// and an https -> http hop is a downgrade (the signed query token would
/// leak and the response could be tampered with in transit). Returns the
/// `UnsupportedScheme` payload, or `None` when the hop may proceed (LG-008).
fn redirect_scheme_rejection(from: &reqwest::Url, to: &reqwest::Url) -> Option<String> {
    if !matches!(to.scheme(), "http" | "https") {
        return Some(to.scheme().to_string());
    }
    if from.scheme() == "https" && to.scheme() == "http" {
        return Some("https->http downgrade".to_string());
    }
    None
}

pub(in crate::core) async fn send_with_origin_guarded_redirects(
    client: &Client,
    request: reqwest::RequestBuilder,
) -> Result<Response, RedirectError> {
    const MAX_REDIRECTS: usize = 10;
    let mut current = request.build()?;
    let mut hops = 0usize;
    loop {
        let url = current.url().clone();
        let method = current.method().clone();
        let mut headers = current.headers().clone();
        let response = client.execute(current).await?;
        let status = response.status();
        // Only the statuses that actually mean "follow this Location" are followed. A 304 (or
        // 300/305/306) is a normal response that must reach the probe/transfer unchanged.
        if !matches!(
            status,
            StatusCode::MOVED_PERMANENTLY
                | StatusCode::FOUND
                | StatusCode::SEE_OTHER
                | StatusCode::TEMPORARY_REDIRECT
                | StatusCode::PERMANENT_REDIRECT
        ) {
            return Ok(response);
        }
        let Some(location) = response
            .headers()
            .get(LOCATION)
            .and_then(|value| value.to_str().ok())
        else {
            return Ok(response);
        };
        let Ok(mut next_url) = url.join(location) else {
            return Ok(response);
        };
        // Credentials in a Location header must neither reach the next
        // request nor survive into `final_url`/state: strip them like at
        // ingestion (the returned Authorization value is dropped).
        let _ = strip_url_userinfo(&mut next_url);
        if let Some(rejected) = redirect_scheme_rejection(&url, &next_url) {
            return Err(RedirectError::UnsupportedScheme(rejected));
        }
        if hops >= MAX_REDIRECTS {
            return Err(RedirectError::TooManyRedirects(MAX_REDIRECTS));
        }
        hops += 1;
        if next_url.origin() != url.origin() {
            headers.remove(REFERER);
            headers.remove(COOKIE);
            headers.remove(AUTHORIZATION);
        }
        // RFC 9110: 301/302 only rewrite POST to GET; 303 rewrites anything but HEAD. A HEAD
        // must never turn into a GET, or probing a redirect would start a full body transfer.
        let next_method = match status {
            StatusCode::SEE_OTHER => {
                if method == reqwest::Method::HEAD {
                    method
                } else {
                    reqwest::Method::GET
                }
            }
            StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND => {
                if method == reqwest::Method::POST {
                    reqwest::Method::GET
                } else {
                    method
                }
            }
            // 307/308 preserve the method. LeanGet only issues GET/HEAD here, so there is no
            // request body to forward.
            _ => method,
        };
        current = client
            .request(next_method, next_url)
            .headers(headers)
            .build()?;
    }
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

pub(in crate::core) const WEB_PAGE_INSTEAD_OF_FILE: &str =
    "Server returned a web page instead of a file (login or confirmation may be required)";

/// True only when the `Content-Disposition` type token is `attachment` (case-insensitive).
/// A filename that merely contains the word (`inline; filename="attachment_123"`) must not
/// exempt an HTML interstitial from the web-page check.
pub(in crate::core) fn is_attachment_disposition(value: &str) -> bool {
    value
        .split(';')
        .next()
        .map(str::trim)
        .is_some_and(|token| token.eq_ignore_ascii_case("attachment"))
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
    // Server input: bounding the fields also keeps the arithmetic below from overflowing.
    if !(1..=31).contains(&day)
        || !(1601..=9999).contains(&year)
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }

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
pub(in crate::core) fn if_range_validator(
    meta: &PartMeta,
    response_date: Option<&str>,
) -> Option<String> {
    strong_validator(
        meta.etag.as_deref(),
        meta.last_modified.as_deref(),
        response_date,
    )
}

/// The `If-Range` value for one representation: a strong `ETag`, else a strong `Last-Modified`.
pub(in crate::core) fn strong_validator(
    etag: Option<&str>,
    last_modified: Option<&str>,
    response_date: Option<&str>,
) -> Option<String> {
    if let Some(etag) = etag
        && is_strong_etag(etag)
    {
        return Some(etag.to_string());
    }
    let lm = last_modified?;
    // Only an IMF-fixdate Last-Modified is a usable validator: an
    // unparseable value would otherwise be sent as If-Range verbatim and
    // could string-match a same-size replacement.
    let lm_ts = parse_imf_date_unix(lm)?;
    if let Some(date_ts) = response_date.and_then(parse_imf_date_unix)
        && date_ts.saturating_sub(lm_ts) < 1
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

/// True when resuming from `meta` is safe against the probed representation: the validators
/// match AND an actual `If-Range` validator can be sent. A Last-Modified-only match whose
/// probe `Date` is not at least one second newer yields no strong validator; without
/// `If-Range` the server could splice a same-size replacement into the old offsets.
pub(in crate::core) fn can_resume_meta(meta: &PartMeta, probe: &ProbeResult) -> bool {
    validators_match(meta, probe) && if_range_validator(meta, probe.date.as_deref()).is_some()
}

/// True when both URLs share scheme, host and effective port. Used to keep browser cookies
/// scoped to the origin for which the extension collected them.
pub(in crate::core) fn same_origin(a: &str, b: &str) -> bool {
    let (Ok(a), Ok(b)) = (Url::parse(a), Url::parse(b)) else {
        return false;
    };
    a.origin() == b.origin()
}

/// True when `value` can go into a request header line unchanged. CRLF or other control
/// characters from a pipe client (or a hand-edited state file) must never reach reqwest's
/// header builder, mirroring the validation the RemoteZIP path already does.
pub(in crate::core) fn header_value_is_valid(value: &str) -> bool {
    reqwest::header::HeaderValue::from_str(value).is_ok()
}

/// Percent-decodes one URL component (username/password) back to its raw bytes as text.
fn percent_decode_component(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            out.push(byte);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Standard-alphabet base64 with padding (for the single `Authorization: Basic` value).
fn base64_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b = [
            chunk[0],
            *chunk.get(1).unwrap_or(&0),
            *chunk.get(2).unwrap_or(&0),
        ];
        let n = u32::from(b[0]) << 16 | u32::from(b[1]) << 8 | u32::from(b[2]);
        out.push(ALPHABET[(n >> 18) as usize & 63] as char);
        out.push(ALPHABET[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            ALPHABET[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            ALPHABET[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Strips any `user:pass@` userinfo from `parsed` in place (LG-019) and returns the matching
/// `Authorization: Basic ...` header value to keep in memory only, or `None` when the URL
/// carried no credentials. The cleaned URL is safe to persist; the header value is not.
pub(in crate::core) fn strip_url_userinfo(parsed: &mut Url) -> Option<String> {
    let username = parsed.username().to_string();
    let password = parsed.password().map(str::to_string);
    let _ = parsed.set_username("");
    let _ = parsed.set_password(None);
    if username.is_empty() && password.is_none() {
        return None;
    }
    let credentials = format!(
        "{}:{}",
        percent_decode_component(&username),
        percent_decode_component(password.as_deref().unwrap_or(""))
    );
    Some(format!("Basic {}", base64_encode(credentials.as_bytes())))
}

/// Splits a stored URL into its persistable, comparable form plus the memory-only
/// Authorization header value. The form drops userinfo (LG-019) and the `#fragment` that is
/// never sent on the wire; the `url` crate already lower-cases scheme/host, removes a default
/// port and turns an empty path into `/`. Ingestion, duplicate lookup and the clipboard chip all
/// compare through this one canonicalization (AIO P3-7). Unparseable input is returned unchanged
/// with no header.
pub(crate) fn sanitize_stored_url(raw: &str) -> (String, Option<String>) {
    match Url::parse(raw) {
        Ok(mut parsed) => {
            let auth = strip_url_userinfo(&mut parsed);
            parsed.set_fragment(None);
            (parsed.to_string(), auth)
        }
        Err(_) => (redact_url_userinfo_fallback(raw), None),
    }
}

/// Fallback for URLs the parser rejects: still mask any `user[:pass]@` authority
/// so credentials cannot reach persisted state through the raw passthrough.
fn redact_url_userinfo_fallback(raw: &str) -> String {
    if let Some(scheme_end) = raw.find("://") {
        let authority_start = scheme_end + 3;
        if let Some(at_rel) = raw[authority_start..].find('@') {
            let at = authority_start + at_rel;
            if !raw[authority_start..at].contains('/') {
                let mut out = String::with_capacity(raw.len());
                out.push_str(&raw[..authority_start]);
                out.push_str("***");
                out.push_str(&raw[at..]);
                return out;
            }
        }
    }
    raw.to_string()
}

/// Canonical comparable form of a download URL, or `None` when it does not parse. Shares the
/// exact normalization of [`sanitize_stored_url`], so a UI-side lookup cannot disagree with the
/// stored URL about fragments, default ports or an empty path.
pub(crate) fn canonical_url(raw: &str) -> Option<String> {
    let mut parsed = Url::parse(raw.trim()).ok()?;
    let _ = strip_url_userinfo(&mut parsed);
    parsed.set_fragment(None);
    Some(parsed.to_string())
}

/// Persistable form of a referrer URL: userinfo removed (its credentials must never be
/// replayed as this download's own) and the fragment dropped, which a referrer header never
/// carries anyway.
pub(in crate::core) fn strip_url_userinfo_str(raw: &str) -> String {
    sanitize_stored_url(raw).0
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

pub(in crate::core) fn header_str(
    headers: &reqwest::header::HeaderMap,
    name: reqwest::header::HeaderName,
) -> Option<String> {
    headers
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Canonical parser for a satisfied `Content-Range: bytes <start>-<end>/<total|*>` value
/// (case-insensitive unit, RFC 7233). Returns `(start, end, total)` with `total == None` for
/// `*`, or `None` when the header is malformed or inconsistent (`start > end` or
/// `end >= total`). The unsatisfied form `bytes */<total>` (sent with `416`) is not a
/// satisfied range and yields `None` here; see [`parse_content_range_total`].
pub(in crate::core) fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let trimmed = value.trim();
    let unit = trimmed.get(..5)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let rest = trimmed[5..].trim_start();
    let (span, total_str) = rest.split_once('/')?;
    let (start_str, end_str) = span.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let end = end_str.trim().parse::<u64>().ok()?;
    let total = match total_str.trim() {
        "*" => None,
        value => Some(value.parse::<u64>().ok()?),
    };
    if start <= end && total.is_none_or(|t| end < t) {
        Some((start, end, total))
    } else {
        None
    }
}

/// Total from a `Content-Range` value, preserving the historical permissive contract its
/// callers rely on: the unsatisfied form `bytes */<total>` (the `416` probe for an empty or
/// unsatisfiable range) yields its total, and no unit/range validation is applied. Satisfied
/// ranges delegate to [`parse_content_range`].
pub(in crate::core) fn parse_content_range_total(value: &str) -> Option<u64> {
    match parse_content_range(value) {
        Some((_, _, total)) => total,
        None => {
            let (_, total_str) = value.rsplit_once('/')?;
            if total_str.trim() == "*" {
                return None;
            }
            total_str.trim().parse::<u64>().ok()
        }
    }
}

/// Returns the first byte offset of a `Content-Range: bytes <start>-<end>/<total>` value.
/// The range unit is case-insensitive per RFC 7233. Satisfied ranges delegate to
/// [`parse_content_range`]; the historical lax parse (unit and start only, with the
/// end/total re-validated by the caller) is kept as a fallback so existing callers keep
/// their exact outcome for malformed end/total values.
pub(in crate::core) fn parse_content_range_start(value: &str) -> Option<u64> {
    if let Some((start, _, _)) = parse_content_range(value) {
        return Some(start);
    }
    let trimmed = value.trim();
    let unit = trimmed.get(..5)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let rest = trimmed[5..].trim_start();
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
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs.clamp(1, RETRY_AFTER_MAX_SECS)));
    }
    // HTTP-date form (IMF-fixdate): honor the server-directed delay, clamped like the seconds form.
    let target = parse_imf_date_unix(raw)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some(Duration::from_secs(
        (target - now).clamp(1, RETRY_AFTER_MAX_SECS as i64) as u64,
    ))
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
    /// Sends a request while enforcing the header timeout and reacting to pause/removal. Redirects
    /// are followed manually so the full same-origin referrer and cookies are stripped before a
    /// cross-origin hop. The body read timeout is applied later, per chunk, so slow but
    /// progressing downloads survive.
    pub(in crate::core) async fn send_with_cancel_redirectless(
        &self,
        request: reqwest::RequestBuilder,
        cancel_rx: &watch::Receiver<StopReason>,
    ) -> Result<Response, TaskAbort> {
        match *cancel_rx.borrow() {
            StopReason::Pause => return Err(TaskAbort::Paused),
            StopReason::CancelRemove => return Err(TaskAbort::Removed),
            StopReason::Running | StopReason::CancelPostProcessing => {}
        }

        let client = self.transfer_http_client();
        let mut cancel = cancel_rx.clone();
        tokio::select! {
            biased;
            _ = cancel.changed() => match *cancel.borrow() {
                StopReason::Pause => Err(TaskAbort::Paused),
                StopReason::CancelRemove => Err(TaskAbort::Removed),
                StopReason::Running | StopReason::CancelPostProcessing => {
                    Err(TaskAbort::Failed(
                        "download stop state changed unexpectedly".to_string(),
                    ))
                }
            },
            result = tokio::time::timeout(
                self.header_timeout,
                send_with_origin_guarded_redirects(&client, request),
            ) => {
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
        let client = self.transfer_http_client();
        let head_req = self
            .attach_headers(client.head(&item.url), item, &item.url, false)
            .header(ACCEPT_ENCODING, "identity");
        // The probe carries the original origin's cookies, so its redirect chain must apply the
        // same cross-origin credential guard as the transfer paths.
        let head_resp = self
            .send_with_cancel_redirectless(head_req, cancel_rx)
            .await?;

        if head_resp.status().is_success() {
            let final_url = head_resp.url().to_string();
            let headers = head_resp.headers();
            let cd = header_str(headers, CONTENT_DISPOSITION);
            let ct = header_str(headers, CONTENT_TYPE);
            let effective_name = resolve_filename(cd.as_deref(), &final_url, Some(&item.filename));
            let has_attachment = cd.as_deref().is_some_and(is_attachment_disposition);
            if !has_attachment && is_html_interstitial(ct.as_deref(), &effective_name) {
                return Err(TaskAbort::Failed(WEB_PAGE_INSTEAD_OF_FILE.to_string()));
            }
            let total_bytes = headers
                .get(CONTENT_LENGTH)
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<u64>().ok());
            let advertises_ranges = headers
                .get(ACCEPT_RANGES)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.eq_ignore_ascii_case("bytes"));
            let head_probe = ProbeResult {
                final_url,
                total_bytes,
                supports_ranges: advertises_ranges
                    && total_bytes.is_some_and(|n| n >= MULTI_SEGMENT_MIN_BYTES),
                etag: header_str(headers, ETAG),
                last_modified: header_str(headers, LAST_MODIFIED),
                date: header_str(headers, DATE),
                content_disposition: cd,
                content_type: ct,
            };
            // RB-22: many servers honour Range requests but omit `Accept-Ranges` on HEAD.
            // Confirm with a one-byte Range GET before falling back to single-stream; the 206
            // Content-Range total is also fresher than the HEAD Content-Length (RB-20).
            if !advertises_ranges
                && head_probe
                    .total_bytes
                    .is_some_and(|n| n >= MULTI_SEGMENT_MIN_BYTES)
            {
                match self
                    .range_probe(item, Some(&head_probe.final_url), cancel_rx)
                    .await
                {
                    Ok(probe) if probe.supports_ranges => return Ok(probe),
                    Ok(probe) => {
                        return Ok(ProbeResult {
                            final_url: probe.final_url,
                            total_bytes: head_probe.total_bytes.or(probe.total_bytes),
                            supports_ranges: false,
                            etag: head_probe.etag.or(probe.etag),
                            last_modified: head_probe.last_modified.or(probe.last_modified),
                            date: head_probe.date.or(probe.date),
                            content_disposition: probe
                                .content_disposition
                                .or(head_probe.content_disposition),
                            content_type: probe.content_type.or(head_probe.content_type),
                        });
                    }
                    // HEAD already succeeded; a failed confirmation keeps the HEAD result.
                    Err(TaskAbort::Failed(_)) => {}
                    Err(abort) => return Err(abort),
                }
            }
            return Ok(head_probe);
        }

        self.range_probe(item, None, cancel_rx).await
    }

    /// GET with `Range: bytes=0-0` to learn range support and the total size when HEAD is
    /// rejected or does not advertise ranges (RB-22). A failing GET reports its own status.
    /// `resolved_url` is the HEAD response's final URL when HEAD already followed redirects, so
    /// the confirmation GET does not walk the same redirect chain a second time (P-06).
    async fn range_probe(
        &self,
        item: &DownloadItem,
        resolved_url: Option<&str>,
        cancel_rx: &watch::Receiver<StopReason>,
    ) -> Result<ProbeResult, TaskAbort> {
        let get_req = match resolved_url {
            Some(url) => self.build_get_request_url(url, item),
            None => self.build_get_request(item),
        }
        .header(RANGE, "bytes=0-0")
        .header(ACCEPT_ENCODING, "identity");
        let get_resp = self
            .send_with_cancel_redirectless(get_req, cancel_rx)
            .await?;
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
        let has_attachment = cd.as_deref().is_some_and(is_attachment_disposition);
        if !has_attachment && is_html_interstitial(ct.as_deref(), &effective_name) {
            return Err(TaskAbort::Failed(WEB_PAGE_INSTEAD_OF_FILE.to_string()));
        }
        // A Content-Range on a 200 is not authoritative for the total
        // (the lax parse would accept any `x/<n>`); only 206/416
        // responses carry a meaningful range total.
        let total_from_range = if status == StatusCode::OK {
            None
        } else {
            headers
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total)
        };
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

    /// Probe GET to the original URL. Like the probe HEAD it may still be redirected, so the
    /// referrer is origin-only (see [`Self::attach_headers`]).
    pub(in crate::core) fn build_get_request(
        &self,
        item: &DownloadItem,
    ) -> reqwest::RequestBuilder {
        let client = self.transfer_http_client();
        self.attach_headers(client.get(&item.url), item, &item.url, false)
    }

    /// GET to the resolved `probe.final_url`, where the redirect chain was already followed.
    pub(in crate::core) fn build_get_request_url(
        &self,
        url: &str,
        item: &DownloadItem,
    ) -> reqwest::RequestBuilder {
        let client = self.transfer_http_client();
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
        if let Some(ref ua) = item.user_agent
            && header_value_is_valid(ua)
        {
            req = req.header(USER_AGENT, ua);
        }
        if let Some(referer) = item.referrer.as_deref().and_then(|value| {
            if full_referrer {
                referer_for_request(value, request_url)
            } else {
                origin_only_referer(value)
            }
        }) && header_value_is_valid(&referer)
        {
            req = req.header(REFERER, referer);
        }
        // The browser collected these cookies for the original download URL. A redirect to a
        // different origin must not receive them.
        if same_origin(&item.url, request_url)
            && let Some(ref cookies) = item.cookies
            && header_value_is_valid(cookies)
        {
            req = req.header(COOKIE, cookies);
        }
        // URL userinfo credentials (LG-019) travel as this memory-only Authorization header,
        // scoped to the original origin like the cookies; the manual redirect follower drops
        // it on a cross-origin hop.
        if same_origin(&item.url, request_url)
            && let Some(ref auth) = item.url_auth_header
            && header_value_is_valid(auth)
        {
            req = req.header(AUTHORIZATION, auth);
        }
        req
    }
}

#[cfg(test)]
mod tests {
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
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body.len(), "Accept-Ranges: bytes\r\n"))];
            }
            let (s, e) = req.range().unwrap_or((0, body.len() - 1));
            let payload = body[s..=e].to_vec();
            vec![
                Step::Write(
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{e}/*\r\nConnection: close\r\n\r\n",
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
            if req.method.eq_ignore_ascii_case("HEAD") {
                return vec![Step::Write(head_ok(body_len, "Accept-Ranges: bytes\r\n"))];
            }
            let (s, e) = req.range().unwrap_or((0, body_len - 1));
            let payload = vec![7u8; e - s + 1];
            vec![
                Step::Write(
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {s}-{e}/*\r\nConnection: close\r\n\r\n",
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
        let body_len = body.len();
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
        let https = reqwest::Url::parse("https://api.github.com/repos/x/y/releases/latest")
            .expect("https url");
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
        let mut url =
            reqwest::Url::parse("https://user:secret@example.com/file.zip?x=1").expect("url");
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
}

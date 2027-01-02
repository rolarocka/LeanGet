//! HTTP probing, request building and response-header helpers.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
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

type DnsLookupFuture = Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>;
type DnsLookup = Arc<dyn Fn(String) -> DnsLookupFuture + Send + Sync>;

fn system_dns_lookup() -> DnsLookup {
    Arc::new(|host| {
        Box::pin(async move { Ok(tokio::net::lookup_host((host.as_str(), 0)).await?.collect()) })
    })
}

fn build_http_client_with_redirects(
    proxy_url: Option<&str>,
    follow_redirects: bool,
) -> Result<Client, EngineError> {
    build_http_client_with_lookup(proxy_url, follow_redirects, system_dns_lookup())
}

fn build_http_client_with_lookup(
    proxy_url: Option<&str>,
    follow_redirects: bool,
    lookup: DnsLookup,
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
    let trusted_proxy_host = proxy_url
        .as_deref()
        .and_then(|raw| Url::parse(raw).ok())
        .and_then(|url| url.host_str().map(normalize_dns_name));
    let mut builder = Client::builder()
        // The resolver validates each DNS answer and returns that exact address set to
        // reqwest's connector. There is no second lookup between policy and TCP connect.
        .dns_resolver(Arc::new(GuardedResolver {
            trusted_proxy_host,
            lookup,
        }))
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
        let proxy = Proxy::all(raw).map_err(|e| {
            EngineError::ClientInit(crate::core::log_redact::redact_log_text(&e.to_string()))
        })?;
        builder = builder.proxy(proxy);
    } else {
        // LG-R15-001: no configured proxy means direct connections only. Without this,
        // reqwest's default `auto_sys_proxy` would silently honour ambient `HTTP_PROXY` /
        // `HTTPS_PROXY` environment variables, routing downloads (signed URLs included)
        // through a proxy the user never configured in LeanGet.
        builder = builder.no_proxy();
    }
    builder.build().map_err(|e| {
        EngineError::ClientInit(crate::core::log_redact::redact_log_text(&e.to_string()))
    })
}

/// Error from the manual redirect loop. Kept separate from `reqwest::Error` so callers can tell a
/// protocol/security rejection from a transport failure.
#[derive(Debug, thiserror::Error)]
pub(in crate::core) enum RedirectError {
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("redirect to unsupported URL scheme '{0}'")]
    UnsupportedScheme(String),
    #[error("redirect from a public host to a non-public or blocked host '{0}'")]
    RedirectToPrivateHost(String),
    #[error("destination IP address '{0}' is in a blocked special-purpose range")]
    BlockedAddress(String),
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
/// Private/link-local redirect targets are rejected separately by
/// [`redirect_private_host_rejection`]. For DNS hostnames, `GuardedResolver`
/// rejects any non-public answer and returns only the validated address set to the connector.
fn redirect_scheme_rejection(from: &reqwest::Url, to: &reqwest::Url) -> Option<String> {
    if !matches!(to.scheme(), "http" | "https") {
        return Some(to.scheme().to_string());
    }
    if from.scheme() == "https" && to.scheme() == "http" {
        return Some("https->http downgrade".to_string());
    }
    None
}

/// Normalizes DNS names for policy comparisons. URL parsing has already handled IDNA.
fn normalize_dns_name(host: &str) -> String {
    host.trim().trim_end_matches('.').to_ascii_lowercase()
}

/// Names that intentionally identify a local network rather than a public DNS namespace.
/// Private answers for these explicit destinations remain usable for NAS/devices and mDNS.
fn is_explicit_local_hostname(host: &str) -> bool {
    let name = normalize_dns_name(host);
    name == "localhost"
        || name.ends_with(".localhost")
        || name.ends_with(".local")
        || name == "home.arpa"
        || name.ends_with(".home.arpa")
}

/// Single-label DNS names are an explicit LAN-destination convention for initial requests.
/// They are deliberately not treated as local in redirect classification, where that would
/// let a public origin redirect to an arbitrary single-label name and bypass the LAN guard.
fn is_explicit_lan_destination(host: &str) -> bool {
    let name = normalize_dns_name(host);
    let unbracketed = name
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(&name);
    (!name.is_empty()
        && !name.contains('.')
        && name != "local"
        && unbracketed.parse::<std::net::IpAddr>().is_err())
        || is_explicit_local_hostname(&name)
}

/// Validate every DNS answer before handing the same addresses to reqwest's connector.
/// Rejecting the whole set avoids address-family fallback from a public answer to a private one.
fn validate_dns_answers(
    host: &str,
    addrs: Vec<SocketAddr>,
    trusted_proxy_host: Option<&str>,
) -> io::Result<Vec<SocketAddr>> {
    if addrs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "DNS returned no addresses",
        ));
    }
    let normalized = normalize_dns_name(host);
    let is_trusted_proxy =
        trusted_proxy_host.is_some_and(|trusted| normalized == normalize_dns_name(trusted));
    let allow_explicit_lan = is_trusted_proxy || is_explicit_lan_destination(&normalized);
    if addrs
        .iter()
        .any(|addr| match classify_ip_address(addr.ip()) {
            IpAddressClass::Blocked => true,
            IpAddressClass::ExplicitLan => !allow_explicit_lan,
            IpAddressClass::Public => false,
        })
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("DNS for '{normalized}' returned a disallowed address"),
        ));
    }
    Ok(addrs)
}

/// DNS resolver used by all direct LeanGet HTTP clients. The validated addresses are also
/// the addresses reqwest actually connects to, preserving the URL hostname for Host/TLS checks.
struct GuardedResolver {
    /// An explicitly configured proxy is a user-selected trust boundary. Its own endpoint may
    /// be on the LAN; remote target resolution is performed by that proxy and cannot be pinned here.
    trusted_proxy_host: Option<String>,
    lookup: DnsLookup,
}

impl Resolve for GuardedResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_owned();
        let trusted_proxy_host = self.trusted_proxy_host.clone();
        let lookup = Arc::clone(&self.lookup);
        Box::pin(async move {
            let resolved = lookup(host.clone()).await?;
            let addrs = validate_dns_answers(&host, resolved, trusted_proxy_host.as_deref())?;
            Ok(Box::new(addrs.into_iter()) as Addrs)
        })
    }
}

/// Address classification separates intentional local destinations from special-purpose
/// ranges that must never be contacted, even when supplied as an IP literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum IpAddressClass {
    Public,
    ExplicitLan,
    Blocked,
}

fn ipv4_in_prefix(address: std::net::Ipv4Addr, network: std::net::Ipv4Addr, prefix: u32) -> bool {
    match prefix {
        0 => true,
        1..=32 => {
            let shift = 32 - prefix;
            (u32::from(address) >> shift) == (u32::from(network) >> shift)
        }
        _ => false,
    }
}

fn ipv6_in_prefix(address: std::net::Ipv6Addr, network: [u16; 8], prefix: u32) -> bool {
    let address = address.segments();
    let full_segments = (prefix / 16) as usize;
    let remaining_bits = prefix % 16;
    address[..full_segments] == network[..full_segments]
        && (remaining_bits == 0
            || (address[full_segments] >> (16 - remaining_bits))
                == (network[full_segments] >> (16 - remaining_bits)))
}

fn classify_ipv4_address(address: std::net::Ipv4Addr) -> IpAddressClass {
    use IpAddressClass::{Blocked, ExplicitLan, Public};

    let in_prefix = |network, prefix| ipv4_in_prefix(address, network, prefix);
    let net = std::net::Ipv4Addr::new;

    // Explicit user-entered LAN destinations remain supported.
    if in_prefix(net(10, 0, 0, 0), 8)
        || in_prefix(net(172, 16, 0, 0), 12)
        || in_prefix(net(192, 168, 0, 0), 16)
        || in_prefix(net(127, 0, 0, 0), 8)
        || in_prefix(net(169, 254, 0, 0), 16)
    {
        return ExplicitLan;
    }

    // Longest-prefix exceptions inside 192.0.0.0/24 and other registered
    // special-purpose blocks that IANA marks globally reachable.
    if address == net(192, 0, 0, 9)
        || address == net(192, 0, 0, 10)
        || in_prefix(net(192, 31, 196, 0), 24)
        || in_prefix(net(192, 52, 193, 0), 24)
        || in_prefix(net(192, 175, 48, 0), 24)
    {
        return Public;
    }

    if in_prefix(net(0, 0, 0, 0), 8)
        || in_prefix(net(100, 64, 0, 0), 10)
        || in_prefix(net(192, 0, 0, 0), 24)
        || in_prefix(net(192, 0, 2, 0), 24)
        || in_prefix(net(192, 88, 99, 0), 24)
        || in_prefix(net(198, 18, 0, 0), 15)
        || in_prefix(net(198, 51, 100, 0), 24)
        || in_prefix(net(203, 0, 113, 0), 24)
        || in_prefix(net(224, 0, 0, 0), 4)
        || in_prefix(net(240, 0, 0, 0), 4)
    {
        return Blocked;
    }

    Public
}

fn ipv4_from_segments(high: u16, low: u16) -> std::net::Ipv4Addr {
    std::net::Ipv4Addr::new((high >> 8) as u8, high as u8, (low >> 8) as u8, low as u8)
}

fn classify_ipv6_address(address: std::net::Ipv6Addr) -> IpAddressClass {
    use IpAddressClass::{Blocked, ExplicitLan, Public};

    let in_prefix = |network, prefix| ipv6_in_prefix(address, network, prefix);

    if address.is_loopback()
        || in_prefix([0xfc00, 0, 0, 0, 0, 0, 0, 0], 7)
        || in_prefix([0xfe80, 0, 0, 0, 0, 0, 0, 0], 10)
    {
        return ExplicitLan;
    }
    if address.is_unspecified() {
        return Blocked;
    }

    let segments = address.segments();

    // IPv4-mapped ::ffff:0:0/96 and IPv4-translated ::ffff:0:0:0/96
    // have fixed, standardized 32-bit IPv4 fields.
    if segments[..5] == [0, 0, 0, 0, 0] && segments[5] == 0xffff {
        return classify_ipv4_address(ipv4_from_segments(segments[6], segments[7]));
    }
    if segments[..4] == [0, 0, 0, 0] && segments[4] == 0xffff && segments[5] == 0 {
        return classify_ipv4_address(ipv4_from_segments(segments[6], segments[7]));
    }

    // RFC 6052's Well-Known Prefix is /96, so its final 32 bits are the
    // IPv4 address. Do not infer operator-specific NAT64 prefixes.
    if in_prefix([0x0064, 0xff9b, 0, 0, 0, 0, 0, 0], 96) {
        let octets = address.octets();
        let embedded = std::net::Ipv4Addr::new(octets[12], octets[13], octets[14], octets[15]);
        // RFC 6052 forbids using the Well-Known Prefix for non-global IPv4
        // destinations, so private/loopback/link-local embeddings are blocked
        // even when a user supplies the IPv6 literal directly.
        return match classify_ipv4_address(embedded) {
            IpAddressClass::Public => Public,
            IpAddressClass::ExplicitLan | IpAddressClass::Blocked => Blocked,
        };
    }

    // RFC 8215 Local-Use, Teredo, and 6to4 have no safe generic destination
    // interpretation for this client. Block their complete prefixes.
    if in_prefix([0x0064, 0xff9b, 1, 0, 0, 0, 0, 0], 48)
        || in_prefix([0x2001, 0, 0, 0, 0, 0, 0, 0], 32)
        || in_prefix([0x2002, 0, 0, 0, 0, 0, 0, 0], 16)
    {
        return Blocked;
    }

    // Deprecated IPv4-compatible ::/96 addresses are not valid public
    // destinations. The mapped and translated forms above were handled first.
    if segments[..6] == [0, 0, 0, 0, 0, 0] {
        return Blocked;
    }

    // More-specific globally reachable assignments override 2001::/23.
    if address == std::net::Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 1)
        || address == std::net::Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 2)
        || address == std::net::Ipv6Addr::new(0x2001, 1, 0, 0, 0, 0, 0, 3)
        || in_prefix([0x2001, 3, 0, 0, 0, 0, 0, 0], 32)
        || in_prefix([0x2001, 4, 0x112, 0, 0, 0, 0, 0], 48)
        || in_prefix([0x2001, 0x20, 0, 0, 0, 0, 0, 0], 28)
        || in_prefix([0x2001, 0x30, 0, 0, 0, 0, 0, 0], 28)
        || in_prefix([0x2620, 0x4f, 0x8000, 0, 0, 0, 0, 0], 48)
    {
        return Public;
    }

    if in_prefix([0x2001, 0, 0, 0, 0, 0, 0, 0], 23)
        || in_prefix([0x2001, 2, 0, 0, 0, 0, 0, 0], 48)
        || in_prefix([0x2001, 0x10, 0, 0, 0, 0, 0, 0], 28)
        || in_prefix([0x2001, 0x0db8, 0, 0, 0, 0, 0, 0], 32)
        || in_prefix([0x3fff, 0, 0, 0, 0, 0, 0, 0], 20)
        || in_prefix([0x5f00, 0, 0, 0, 0, 0, 0, 0], 16)
        || in_prefix([0x0100, 0, 0, 0, 0, 0, 0, 0], 64)
        || in_prefix([0x0100, 0, 0, 1, 0, 0, 0, 0], 64)
        || in_prefix([0xfec0, 0, 0, 0, 0, 0, 0, 0], 10)
        || in_prefix([0xff00, 0, 0, 0, 0, 0, 0, 0], 8)
    {
        return Blocked;
    }

    // Global unicast space is 2000::/3. Anything else not handled above is
    // non-global and is denied rather than assumed safe by omission.
    if in_prefix([0x2000, 0, 0, 0, 0, 0, 0, 0], 3) {
        Public
    } else {
        Blocked
    }
}

fn classify_ip_address(address: std::net::IpAddr) -> IpAddressClass {
    match address {
        std::net::IpAddr::V4(ipv4) => classify_ipv4_address(ipv4),
        std::net::IpAddr::V6(ipv6) => classify_ipv6_address(ipv6),
    }
}

fn is_blocked_ip_literal(host: &str) -> bool {
    let inner = host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host);
    inner
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| classify_ip_address(address) == IpAddressClass::Blocked)
}

/// True for local or otherwise non-public IP destinations, plus explicit local DNS
/// namespaces. Public DNS answers are evaluated individually by GuardedResolver.
pub(in crate::core) fn is_private_or_linklocal_host(host: &str) -> bool {
    if is_explicit_local_hostname(host) {
        return true;
    }
    let inner = host
        .trim()
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(host.trim());
    inner
        .parse::<std::net::IpAddr>()
        .is_ok_and(|address| classify_ip_address(address) != IpAddressClass::Public)
}

/// Rejection for one redirect hop to a private/link-local host (IP literal,
/// `localhost`, or `*.local`) when the ORIGINAL request host was public. The
/// extension-side RB-35 check runs once on the initial URL, so without this a
/// public URL could redirect LeanGet's native fetcher
/// onto the LAN/loopback. An originally private host keeps today's behaviour (direct
/// LAN downloads, and hops between private targets, stay possible). Returns the target
/// host, or `None` when the hop may proceed.
fn redirect_private_host_rejection(original: &Url, to: &Url) -> Option<String> {
    let original_host = original.host_str()?;
    // Explicit single-label destinations are permitted for a user-entered initial
    // LAN URL, but must not be reachable by redirecting from a public origin.
    if is_private_or_linklocal_host(original_host) || is_explicit_lan_destination(original_host) {
        return None;
    }
    let host = to.host_str()?;
    // Single-label names are LAN destinations in this context, even though the
    // generic hostname classifier leaves lookalike names unresolved.
    (is_private_or_linklocal_host(host) || is_explicit_lan_destination(host)).then(|| {
        host.strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host)
            .to_string()
    })
}

pub(in crate::core) async fn send_with_origin_guarded_redirects(
    client: &Client,
    request: reqwest::RequestBuilder,
) -> Result<Response, RedirectError> {
    const MAX_REDIRECTS: usize = 10;
    let mut current = request.build()?;
    // The private-target check below is anchored at the ORIGINAL host for the whole
    // chain, not at each hop's predecessor.
    let original_url = current.url().clone();
    let mut hops = 0usize;
    loop {
        let url = current.url().clone();
        if let Some(host) = url.host_str()
            && is_blocked_ip_literal(host)
        {
            return Err(RedirectError::BlockedAddress(host.to_string()));
        }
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
        if let Some(host) = redirect_private_host_rejection(&original_url, &next_url) {
            return Err(RedirectError::RedirectToPrivateHost(host));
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

/// True when a 206 response carries a validator of the same kind as the
/// `If-Range` validator we sent, but with a different value: the file
/// changed under us and splicing its bytes into the old `.part` (or cached
/// remote ZIP) would corrupt it. A missing response validator is checked
/// separately by [`response_validator_missing`]; an ETag validator is only
/// compared against `ETag`, a date validator only against `Last-Modified`.
pub(in crate::core) fn response_validator_mismatch(
    sent_validator: Option<&str>,
    response_etag: Option<&str>,
    response_last_modified: Option<&str>,
) -> bool {
    let Some(sent) = sent_validator.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    let is_etag = sent.starts_with('"') || sent.starts_with("W/\"");
    let response = if is_etag {
        response_etag
    } else {
        response_last_modified
    };
    response
        .map(str::trim)
        .is_some_and(|value| !value.is_empty() && value != sent)
}

/// RB-24: true when a 206 does not repeat the same-kind validator we sent in `If-Range`.
/// Once any bytes are already on disk (or a remote ZIP index is cached), a missing
/// response validator cannot prove the server kept the representation, so the range
/// must not be accepted.
pub(in crate::core) fn response_validator_missing(
    sent_validator: Option<&str>,
    response_etag: Option<&str>,
    response_last_modified: Option<&str>,
) -> bool {
    let Some(sent) = sent_validator.map(str::trim).filter(|v| !v.is_empty()) else {
        return false;
    };
    let is_etag = sent.starts_with('"') || sent.starts_with("W/\"");
    let response = if is_etag {
        response_etag
    } else {
        response_last_modified
    };
    response.is_none_or(|value| value.trim().is_empty())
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

/// Percent-decodes one URL component (username/password) back to its raw
/// bytes. Bytes, not text: a non-UTF-8 credential byte (`%FF`) must reach
/// the Basic value unchanged instead of as a lossy U+FFFD replacement.
fn percent_decode_component(input: &str) -> Vec<u8> {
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
    out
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
    let mut credentials = percent_decode_component(&username);
    credentials.push(b':');
    credentials.extend(percent_decode_component(password.as_deref().unwrap_or("")));
    Some(format!("Basic {}", base64_encode(&credentials)))
}

/// Splits a stored URL into its persistable, comparable form plus the memory-only
/// Authorization header value. The form drops userinfo (LG-019) and the `#fragment` that is
/// never sent on the wire; the `url` crate already lower-cases scheme/host, removes a default
/// port and turns an empty path into `/`. Ingestion, duplicate lookup and the clipboard chip all
/// compare through this one canonicalization (AIO P3-7). Unparseable input is returned unchanged
/// with no header.
pub(crate) fn sanitize_stored_url(raw: &str) -> (String, Option<String>) {
    // LG-R16-006: already-canonical input serializes to itself under
    // `Url::parse` (no userinfo to strip, no fragment to drop), so return it
    // byte-identical without paying for a parse. Anything doubtful falls
    // through to the full parse below.
    if is_already_canonical_stored_url(raw) {
        return (raw.to_string(), None);
    }
    match Url::parse(raw) {
        Ok(mut parsed) => {
            let auth = strip_url_userinfo(&mut parsed);
            parsed.set_fragment(None);
            (parsed.to_string(), auth)
        }
        Err(_) => (redact_url_userinfo_fallback(raw), None),
    }
}

/// Byte-scan proof (LG-R16-006) that `Url::parse(raw)` followed by userinfo
/// stripping, fragment removal and serialization would reproduce `raw`
/// exactly. Conservative: only plain `http://`/`https://` URLs (lowercase
/// scheme and host, no userinfo/`@` in the authority segment, no explicit
/// default port, non-empty `/`-rooted path with no dot segments) over plain
/// ASCII with no characters the URL parser would percent-encode, strip or
/// treat specially qualify. Any doubt — IPv6 literals, non-ASCII/IDNA hosts,
/// leading-zero or oversized ports, `%2e` dot segments, backslashes, empty
/// path (the parser serializes it as `/`), trailing `?`, … — returns `false`
/// and the caller takes the full parse path. An `@` in the path or query is
/// fine: userinfo lives only in the authority segment.
fn is_already_canonical_stored_url(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    if bytes.is_empty() || bytes.contains(&b'#') {
        return false;
    }
    // Control/space/non-ASCII bytes are stripped, encoded or IDNA-folded by
    // the parser; `" < > ` ^ { | } \` are percent-encoded or delimiters in
    // special-scheme URLs. None can appear in a byte-identical serialization.
    if bytes.iter().any(|&b| {
        b <= 0x20
            || b == 0x7f
            || b >= 0x80
            || matches!(
                b,
                b'"' | b'\'' | b'<' | b'>' | b'`' | b'^' | b'{' | b'}' | b'|' | b'\\'
            )
    }) {
        return false;
    }
    let (scheme, rest) = if let Some(rest) = raw.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = raw.strip_prefix("http://") {
        ("http", rest)
    } else {
        return false;
    };
    // Authority segment: up to the first `/` or `?` after `scheme://`.
    let authority_end = rest.find(['/', '?']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') || authority.contains(['[', ']', '%', '_']) {
        return false;
    }
    // The parser serializes an empty path as `/`, so the fast path requires
    // an explicit `/`-rooted path (also excludes `?query`-only forms).
    if authority_end >= rest.len() || !rest[authority_end..].starts_with('/') {
        return false;
    }
    let (host, port) = match authority.split_once(':') {
        None => (authority, None),
        Some((host, port_raw)) => {
            if port_raw.is_empty()
                || port_raw.contains(':')
                || !port_raw.bytes().all(|b| b.is_ascii_digit())
                // Leading zeros serialize without them (and may collapse
                // onto the scheme default below).
                || (port_raw.len() > 1 && port_raw.starts_with('0'))
            {
                return false;
            }
            let Ok(port) = port_raw.parse::<u32>() else {
                return false;
            };
            if port > 65_535
                || (scheme == "http" && port == 80)
                || (scheme == "https" && port == 443)
            {
                return false;
            }
            (host, Some(port))
        }
    };
    let _ = port;
    if host.is_empty()
        || host.starts_with('.')
        || host.ends_with('.')
        || host.contains("..")
        // Hyphen-edged labels are left to IDNA handling in the parser.
        || host
            .split('.')
            .any(|label| label.starts_with('-') || label.ends_with('-'))
        || !host
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
    {
        return false;
    }
    // IPv4-shaped hosts must already be in canonical dotted-quad form (no
    // leading zeros, octets ≤ 255); anything else is folded by the parser.
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        let mut octets = host.split('.');
        for _ in 0..4 {
            let Some(octet) = octets.next() else {
                return false;
            };
            let Ok(value) = octet.parse::<u32>() else {
                return false;
            };
            if octet.is_empty() || (octet.len() > 1 && octet.starts_with('0')) || value > 255 {
                return false;
            }
        }
        if octets.next().is_some() {
            return false;
        }
    }
    // Hosts the parser may read as (hex/octal/decimal) IPv4 numbers — a digit
    // at the start of the host or of its last label — go through the parser,
    // which folds them to canonical dotted-quad form (or rejects them).
    if !host.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        && (host.as_bytes()[0].is_ascii_digit()
            || host
                .rsplit('.')
                .next()
                .is_some_and(|label| label.as_bytes()[0].is_ascii_digit()))
    {
        return false;
    }
    // Dot segments (including `%2e` spellings) are normalized away by the parser.
    let after_authority = &rest[authority_end..];
    let path_end = after_authority.find('?').unwrap_or(after_authority.len());
    let path = &after_authority[..path_end];
    if path.contains("/.") || path.contains("%2e") || path.contains("%2E") {
        return false;
    }
    // An empty query is left to the parser rather than guessed at.
    if raw.ends_with('?') {
        return false;
    }
    true
}

/// Fallback for URLs the parser rejects: still mask any `user[:pass]@` authority
/// so credentials cannot reach persisted state through the raw passthrough, and drop
/// the `#fragment` like the parsed path does. Handles scheme-relative (`//user@host`)
/// and scheme-less (`user@host/path`) forms as well: the leading segment (up to the
/// first `/` or `?` after the scheme/`//` prefix, or the string start) is treated as
/// the authority, and everything before its LAST `@` is masked — a password containing
/// a literal `@` must not leak its remainder.
fn redact_url_userinfo_fallback(raw: &str) -> String {
    let without_fragment = raw.split('#').next().unwrap_or(raw);
    let authority_start = if let Some(scheme_end) = without_fragment.find("://") {
        scheme_end + 3
    } else if without_fragment.starts_with("//") {
        2
    } else {
        0
    };
    let authority = &without_fragment[authority_start..];
    let segment_end = authority.find(['/', '?']).unwrap_or(authority.len());
    let segment = &authority[..segment_end];
    if let Some(at_rel) = segment.rfind('@') {
        let at = authority_start + at_rel;
        let mut out = String::with_capacity(without_fragment.len());
        out.push_str(&without_fragment[..authority_start]);
        out.push_str("***");
        out.push_str(&without_fragment[at..]);
        return out;
    }
    without_fragment.to_string()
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
    // A fragment is never sent on the wire by a browser; forwarding it in
    // Referer would leak whatever token the page URL carried there.
    parsed.set_fragment(None);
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

/// True when a probe failure message reports an HTTP 429/503 throttle. `describe_status`
/// prefixes every status message with `HTTP <code>`, so the prefix check is stable within
/// this module; transport errors never carry it (LG-R13-002).
fn is_rate_limited_probe_error(msg: &str) -> bool {
    msg.starts_with("HTTP 429") || msg.starts_with("HTTP 503")
}

/// Merges a HEAD result with a non-segmented range-probe result (LG-R13-002). The probe ran
/// after HEAD, so a total it carries (GET `Content-Length` on a 200, `Content-Range` total
/// on a 206) is fresher than the HEAD `Content-Length` and wins; validators keep preferring
/// HEAD, which carried the original response's identity.
fn merge_probe_results(head: ProbeResult, probe: ProbeResult) -> ProbeResult {
    // Identity conflict: HEAD and the confirmation GET described different
    // representations (validator or total disagree where both are known).
    // Mixing HEAD's validator with the GET's total would build segments /
    // resume gates for a file that never existed; the GET is fresher and
    // is the body source, so its identity wins wholesale.
    let validator_conflict = matches!(
        (&head.etag, &probe.etag),
        (Some(head_etag), Some(probe_etag)) if head_etag != probe_etag
    ) || matches!(
        (&head.last_modified, &probe.last_modified),
        (Some(head_lm), Some(probe_lm)) if head_lm != probe_lm
    );
    let total_conflict = matches!(
        (head.total_bytes, probe.total_bytes),
        (Some(head_total), Some(probe_total)) if head_total != probe_total
    );
    if validator_conflict || total_conflict {
        return ProbeResult {
            supports_ranges: false,
            ..probe
        };
    }
    ProbeResult {
        final_url: probe.final_url,
        total_bytes: probe.total_bytes.or(head.total_bytes),
        supports_ranges: false,
        etag: head.etag.or(probe.etag),
        last_modified: head.last_modified.or(probe.last_modified),
        date: head.date.or(probe.date),
        content_disposition: probe.content_disposition.or(head.content_disposition),
        content_type: probe.content_type.or(head.content_type),
    }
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
        // Only Pause/CancelRemove stop a transfer. A transition to Running
        // or CancelPostProcessing (or a dropped sender) must not fail a
        // legitimately in-flight request, so those wakeups re-enter the
        // select instead of resolving it. The request future is pinned
        // outside the loop so re-entering never restarts it.
        let request = send_with_origin_guarded_redirects(&client, request);
        tokio::pin!(request);
        let deadline = tokio::time::Instant::now() + self.header_timeout;
        let mut cancel_alive = true;
        loop {
            tokio::select! {
                biased;
                changed = cancel.changed(), if cancel_alive => {
                    if changed.is_err() {
                        cancel_alive = false;
                        continue;
                    }
                    match *cancel.borrow() {
                        StopReason::Pause => return Err(TaskAbort::Paused),
                        StopReason::CancelRemove => return Err(TaskAbort::Removed),
                        StopReason::Running | StopReason::CancelPostProcessing => continue,
                    }
                },
                result = tokio::time::timeout_at(deadline, &mut request) => {
                    return match result {
                        Ok(Ok(response)) => Ok(response),
                        Ok(Err(err)) => Err(TaskAbort::Failed(err.to_string())),
                        Err(_) => Err(TaskAbort::Failed(format!(
                            "request header timeout after {}s",
                            self.header_timeout.as_secs()
                        ))),
                    };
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
            let effective_name =
                resolve_filename(cd.as_deref(), Some(head_resp.url()), Some(&item.filename));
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
            // LG-R13-001: also probe when HEAD advertises ranges but carries no usable size
            // (missing Content-Length, or below the segment threshold) — such servers were
            // previously settled as `supports_ranges = false` without ever being asked.
            let total_unknown_or_segmentable = head_probe.total_bytes.is_none()
                || advertises_ranges
                || head_probe
                    .total_bytes
                    .is_some_and(|n| n >= MULTI_SEGMENT_MIN_BYTES);
            if !head_probe.supports_ranges && total_unknown_or_segmentable {
                match self
                    .range_probe(item, Some(&head_probe.final_url), cancel_rx)
                    .await
                {
                    Ok(probe) if probe.supports_ranges => return Ok(probe),
                    Ok(probe) => return Ok(merge_probe_results(head_probe, probe)),
                    Err(TaskAbort::Failed(msg)) if is_rate_limited_probe_error(&msg) => {
                        // LG-R13-002: a 429/503 on the confirmation probe must not fall
                        // through to an instant body GET against a throttling host. Wait
                        // one `rate_limit_delay` backoff (cancellable, mirroring the
                        // single-stream retry in `task.rs`) and probe once more; only a
                        // second failure keeps the HEAD result.
                        self.record_host_throttle(&head_probe.final_url, 1);
                        let mut cancel = cancel_rx.clone();
                        // Running/CancelPostProcessing transitions (or a
                        // dropped sender) do not stop the wait; only
                        // Pause/CancelRemove do.
                        let deadline = tokio::time::Instant::now() + rate_limit_delay(None, 0);
                        let mut cancel_alive = true;
                        loop {
                            tokio::select! {
                                biased;
                                changed = cancel.changed(), if cancel_alive => {
                                    if changed.is_err() {
                                        cancel_alive = false;
                                        continue;
                                    }
                                    match *cancel.borrow() {
                                        StopReason::Pause => {
                                            return Err(TaskAbort::Paused);
                                        }
                                        StopReason::CancelRemove => {
                                            return Err(TaskAbort::Removed);
                                        }
                                        StopReason::Running
                                        | StopReason::CancelPostProcessing => continue,
                                    }
                                },
                                _ = tokio::time::sleep_until(deadline) => break,
                            }
                        }
                        match self
                            .range_probe(item, Some(&head_probe.final_url), cancel_rx)
                            .await
                        {
                            Ok(probe) if probe.supports_ranges => return Ok(probe),
                            Ok(probe) => return Ok(merge_probe_results(head_probe, probe)),
                            // HEAD already succeeded; a failed confirmation keeps it.
                            Err(TaskAbort::Failed(_)) => {}
                            Err(abort) => return Err(abort),
                        }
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
        let effective_name =
            resolve_filename(cd.as_deref(), Some(get_resp.url()), Some(&item.filename));
        let has_attachment = cd.as_deref().is_some_and(is_attachment_disposition);
        if !has_attachment && is_html_interstitial(ct.as_deref(), &effective_name) {
            return Err(TaskAbort::Failed(WEB_PAGE_INSTEAD_OF_FILE.to_string()));
        }
        // A Content-Range on a 200 is not authoritative for the total
        // (the lax parse would accept any `x/<n>`); only 206/416
        // responses carry a meaningful range total.
        // A 206 answer to `Range: bytes=0-0` must actually start at 0:
        // a range starting elsewhere proves nothing about this
        // representation's start and must not bless ranged resume.
        let range_start_ok = status != StatusCode::PARTIAL_CONTENT
            || headers
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .is_some_and(|(start, end, _)| start == 0 && end == 0);
        let total_from_range = if status == StatusCode::OK || !range_start_ok {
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
            && range_start_ok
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
mod tests;

// Download interception decision shared by the MV3 service worker and the Node unit test.
// Keeping this pure lets the worker decide before pausing a Chrome download: pausing and
// resuming a non-resumable or single-use-token download breaks it even when LeanGet ignores it.
(function (root) {
  "use strict";

  function normalizeHost(rawUrl) {
    try {
      return new URL(rawUrl).hostname
        .replace(/\.+$/, "")
        .replace(/^www\./i, "")
        .toLowerCase();
    } catch {
      return "";
    }
  }

  // `settings === null` means the worker has not loaded settings yet (cold start). In that case
  // the download is paused defensively and the caller re-checks after loading them.
  function isPrivateIPv4(host) {
    const parts = host.split(".");
    if (parts.length !== 4) return false;
    const nums = parts.map((p) => (/^\d{1,3}$/.test(p) ? Number(p) : NaN));
    if (nums.some((n) => Number.isNaN(n) || n < 0 || n > 255)) return false;
    const [a, b] = nums;
    return (
      a === 0 ||
      a === 10 ||
      a === 127 ||
      (a === 100 && b >= 64 && b <= 127) ||
      (a === 169 && b === 254) ||
      (a === 172 && b >= 16 && b <= 31) ||
      (a === 192 && b === 168)
    );
  }

  function isPrivateIPv6(host) {
    const h = host.toLowerCase();
    if (h === "::" || h === "::1") return true;
    if (h.startsWith("::ffff:")) {
      const mapped = h.slice(7);
      if (mapped.includes(".")) return isPrivateIPv4(mapped);
      const groups = mapped.split(":");
      if (groups.length === 2 && groups.every((g) => /^[0-9a-f]{1,4}$/.test(g))) {
        const hi = parseInt(groups[0], 16);
        const lo = parseInt(groups[1], 16);
        return isPrivateIPv4(
          `${hi >> 8}.${hi & 255}.${lo >> 8}.${lo & 255}`
        );
      }
    }
    const first = h.split(":")[0];
    // Unique-local fc00::/7 (first hextet fc00-fdff) and link-local fe80::/10
    // (fe80-febf). Compare the parsed hextet value, not a nibble pattern: a regex
    // accepting 1-3 nibbles over-matched abbreviated groups such as `fc0::`/`fe8::`,
    // whose values (0x0fc0/0x0fe8) lie outside both ranges (LG-048).
    if (/^[0-9a-f]{1,4}$/.test(first)) {
      const value = parseInt(first, 16);
      if (value >= 0xfc00 && value <= 0xfdff) return true;
      if (value >= 0xfe80 && value <= 0xfebf) return true;
    }
    return false;
  }

  // True for loopback, RFC 1918 / link-local / CGNAT IPv4, IPv6 local prefixes, and
  // single-label/.local intranet hostnames. Used to keep public pages from routing
  // browser downloads to LAN/loopback targets through the native helper (RB-35).
  function isLocalOrPrivateHost(rawUrl) {
    let url;
    try {
      url = new URL(rawUrl);
    } catch {
      return false;
    }
    if (url.protocol !== "http:" && url.protocol !== "https:") return false;
    let host = url.hostname.toLowerCase().replace(/\.+$/, "");
    if (host.startsWith("[") && host.endsWith("]")) host = host.slice(1, -1);
    if (!host) return false;
    if (host === "localhost" || host.endsWith(".localhost")) return true;
    if (host === "::" || host === "::1") return true;
    if (host.includes(":")) return isPrivateIPv6(host);
    if (/^[\d.]+$/.test(host)) return isPrivateIPv4(host);
    if (host.endsWith(".local")) return true;
    if (!host.includes(".")) return true;
    return false;
  }

  function sameUrl(a, b) {
    if (!a || !b) return false;
    try {
      const left = new URL(a);
      const right = new URL(b);
      left.hash = "";
      right.hash = "";
      return left.toString() === right.toString();
    } catch {
      return a === b;
    }
  }

  // Alt+Click bypass is bound to the tab and the exact link that was
  // clicked: a download in another tab, or a different URL in the same
  // tab, inside the window is still intercepted.
  function altBypassApplies({ altBypass, tabId, targetUrl, downloadUrl, now }) {
    if (!altBypass || typeof now !== "number" || now >= altBypass.until) return false;
    if (typeof tabId !== "number" || tabId < 0 || altBypass.tabId !== tabId) return false;
    return sameUrl(altBypass.url, targetUrl) || sameUrl(altBypass.url, downloadUrl);
  }

  // LG-R18-008: single minSizeMB parser shared by the popup (input validation) and
  // the worker (stored-value fallback) so the two never drift apart again. The popup
  // default and the worker default are both DEFAULT_MIN_SIZE_MB (1 MB); an invalid
  // stored value falls back to it, never to silent 0 (which intercepts everything).
  // MAX_MIN_SIZE_MB (10 GiB) is the sane cap: a threshold above it would make every
  // known-size download "below-min-size" forever, so over-cap input is rejected
  // (keeping the previous valid value) instead of being stored.
  const DEFAULT_MIN_SIZE_MB = 1;
  const MAX_MIN_SIZE_MB = 10240;

  // Returns the parsed MB number (0..=MAX, fractions allowed), or `null` when the
  // value is not a finite, non-negative number within the cap. Accepts numbers and
  // numeric strings (the popup input reads as a string); everything else — null,
  // undefined, booleans, objects, "", "abc", NaN, ±Infinity (incl. 1e999), negatives,
  // over-cap — is invalid. 0 is valid and means "intercept at any known size".
  function parseMinSizeMB(value) {
    if (typeof value !== "number" && typeof value !== "string") return null;
    if (typeof value === "string" && value.trim() === "") return null;
    const n = Number(value);
    if (!Number.isFinite(n) || n < 0 || n > MAX_MIN_SIZE_MB) return null;
    return n;
  }

  // Why a download is NOT intercepted, or `null` when it is. `shouldIntercept` is exactly
  // `denyReason(...) === null`; the code lets the worker surface the two user-actionable
  // denials (site paused, RB-35 private target) without inventing reasons for the silent
  // ones (global off, below min size, Alt bypass). Order matters and matches the old chain.
  function denyReason({ settings, targetUrl, downloadUrl, referrer, totalBytes, now, altBypass, tabId }) {
    if (altBypassApplies({ altBypass, tabId, targetUrl, downloadUrl, now })) {
      return "alt-bypass";
    }
    if (settings === null || settings === undefined) {
      return null;
    }
    if (!settings.enabled) {
      return "global-off";
    }
    const disabledSites = Array.isArray(settings.disabledSites) ? settings.disabledSites : [];
    const referrerHost = normalizeHost(referrer || "");
    const targetHost = normalizeHost(targetUrl || "");
    if (
      (referrerHost && disabledSites.includes(referrerHost)) ||
      (targetHost && disabledSites.includes(targetHost))
    ) {
      return "site-paused";
    }
    // RB-35: a public page (or a download with no usable initiator) must not route a
    // loopback/LAN request through the native helper, which bypasses Chrome's own Private
    // Network Access policy. Leave those downloads to Chrome; explicit context-menu downloads
    // and same-zone (private -> private) downloads stay intercepted.
    if (isLocalOrPrivateHost(targetUrl || "") && !isLocalOrPrivateHost(referrer || "")) {
      return "private-target";
    }
    // LG-R18-008: an invalid stored minSizeMB falls back to the shared default
    // (1 MB), not to 0 — same rule the popup and worker settings loads apply.
    const minBytes = (parseMinSizeMB(settings.minSizeMB) ?? DEFAULT_MIN_SIZE_MB) * 1024 * 1024;
    // Unknown size (-1 in Chromium, or 0 in tests/fallbacks) is intercepted; only known-small downloads are skipped.
    if (typeof totalBytes === "number" && totalBytes > 0 && totalBytes < minBytes) {
      return "below-min-size";
    }
    return null;
  }

  function shouldIntercept(args) {
    return denyReason(args) === null;
  }

  // Human text for the only two denials the popup surfaces ("Last download not taken: …").
  // Every other code stays silent ("") so global-off/min-size denials never nag.
  const DENY_REASON_TEXT = {
    "site-paused": "this site is paused",
    "private-target": "local/private target from a public page",
  };

  function denyReasonText(code) {
    return DENY_REASON_TEXT[code] || "";
  }

  // Same-site relation between the initiating page (referrer) and the download target
  // (LG-011). No public-suffix list is available to the extension, so this is a simple
  // approximation: same host, or one host a subdomain of the other. Limitation: sibling
  // subdomains (cdn.example.com vs www.example.com) read as cross-site here even though
  // they share a registrable domain — that fails closed (Strict/Lax cookies are dropped)
  // rather than leaking a cookie cross-site. IP literals match only on exact equality.
  // Scheme and port are ignored (host relation only).
  function isSameSite(referrerUrl, targetUrl) {
    const siteHost = (rawUrl) => {
      try {
        return new URL(rawUrl)
          .hostname.replace(/\.+$/, "")
          .replace(/^\[/, "")
          .replace(/\]$/, "")
          .toLowerCase();
      } catch {
        return "";
      }
    };
    const left = siteHost(referrerUrl);
    const right = siteHost(targetUrl);
    if (!left || !right) return false;
    if (left === right) return true;
    if (/^[\d.]+$/.test(left) || /^[\d.]+$/.test(right) || left.includes(":") || right.includes(":")) {
      return false;
    }
    return left.endsWith(`.${right}`) || right.endsWith(`.${left}`);
  }

  // Cookies Chrome would send for a download of `targetUrl` initiated from `referrerUrl`
  // (LG-011): Secure cookies never go over plaintext http, and cross-site drops
  // SameSite=Strict/Lax — including `unspecified`/missing, which Chrome treats as
  // Lax-by-default. SameSite=None (`no_restriction` in the cookies API) is the cross-site
  // mode, but only with Secure, as Chrome requires. Same-site keeps every cookie
  // (subject to the http/Secure rule). An unknown referrer counts as cross-site.
  function filterSendableCookies(cookies, targetUrl, referrerUrl) {
    if (!Array.isArray(cookies)) return [];
    let protocol;
    try {
      protocol = new URL(targetUrl).protocol;
    } catch {
      return [];
    }
    const sameSite = isSameSite(referrerUrl, targetUrl);
    return cookies.filter((cookie) => {
      if (!cookie) return false;
      if (protocol === "http:" && cookie.secure) return false;
      if (sameSite) return true;
      const mode = typeof cookie.sameSite === "string" ? cookie.sameSite.toLowerCase() : "";
      if (mode === "no_restriction" || mode === "none") return cookie.secure === true;
      return false;
    });
  }

  const api = { normalizeHost, isLocalOrPrivateHost, shouldIntercept, altBypassApplies, denyReason, denyReasonText, parseMinSizeMB, DEFAULT_MIN_SIZE_MB, MAX_MIN_SIZE_MB, isSameSite, filterSendableCookies };
  root.LeanGetEligibility = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

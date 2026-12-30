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

  // Expands an IPv6 literal to its 8 hextets, or null when malformed. The URL
  // parser already normalized the host, but the translation prefixes below
  // (NAT64/SIIT/6to4) need the embedded IPv4 at fixed hextet positions, so a
  // prefix-string check is not enough (`64:ff9b::a00:1` vs `64:ff9b:0:0:0:0:a00:1`).
  function parseIPv6Groups(host) {
    let h = host.toLowerCase();
    const zone = h.indexOf("%");
    if (zone >= 0) h = h.slice(0, zone);
    if (h.includes(".")) {
      const cut = h.lastIndexOf(":");
      if (cut < 0) return null;
      const v4 = h.slice(cut + 1).split(".");
      if (v4.length !== 4 || v4.some((p) => !/^\d{1,3}$/.test(p) || Number(p) > 255)) {
        return null;
      }
      const n = v4.map(Number);
      h = `${h.slice(0, cut + 1)}${((n[0] << 8) | n[1]).toString(16)}:${((n[2] << 8) | n[3]).toString(16)}`;
    }
    const halves = h.split("::");
    if (halves.length > 2) return null;
    const parsePart = (part) => {
      if (part === "") return [];
      const groups = part.split(":");
      if (groups.some((g) => !/^[0-9a-f]{1,4}$/.test(g))) return null;
      return groups.map((g) => parseInt(g, 16));
    };
    const left = parsePart(halves[0]);
    if (left === null) return null;
    if (halves.length === 1) return left.length === 8 ? left : null;
    const right = parsePart(halves[1]);
    if (right === null || left.length + right.length > 7) return null;
    return [...left, ...Array(8 - left.length - right.length).fill(0), ...right];
  }

  function embeddedIPv4IsPrivate(hi, lo) {
    return isPrivateIPv4(`${hi >> 8}.${hi & 255}.${lo >> 8}.${lo & 255}`);
  }

  function isPrivateIPv6(host) {
    const g = parseIPv6Groups(host);
    if (g === null) return false;
    if (g.every((v) => v === 0)) return true; // ::
    if (g.slice(0, 7).every((v) => v === 0) && g[7] === 1) return true; // ::1
    // IPv4-mapped ::ffff:a.b.c.d and IPv4-translated (SIIT) ::ffff:0:a.b.c.d
    // inherit the embedded IPv4 verdict.
    if (g.slice(0, 5).every((v) => v === 0) && g[5] === 0xffff) {
      return embeddedIPv4IsPrivate(g[6], g[7]);
    }
    if (g.slice(0, 4).every((v) => v === 0) && g[4] === 0xffff && g[5] === 0) {
      return embeddedIPv4IsPrivate(g[6], g[7]);
    }
    // NAT64 well-known 64:ff9b::/96 and local-use 64:ff9b:1::/48 embed the
    // IPv4 target in the last 32 bits; a private embedded address reaches
    // the LAN through the translator exactly like the literal would.
    if (g[0] === 0x0064 && g[1] === 0xff9b && g.slice(2, 6).every((v) => v === 0)) {
      return embeddedIPv4IsPrivate(g[6], g[7]);
    }
    if (g[0] === 0x0064 && g[1] === 0xff9b && g[2] === 0x0001) {
      // RFC 6052 /48 embedding puts the IPv4 in hextets 3-4.
      return embeddedIPv4IsPrivate(g[3], g[4]);
    }
    // 6to4 2002::/16 embeds the IPv4 relay/target in hextets 1-2.
    if (g[0] === 0x2002) {
      return embeddedIPv4IsPrivate(g[1], g[2]);
    }
    // Unique-local fc00::/7, link-local fe80::/10 and the deprecated
    // site-local fec0::/10 (IANA special-purpose registry, non-global),
    // by hextet value (LG-048) — mirrors the native classifier in
    // src/core/http.rs so extension and app never disagree.
    if (g[0] >= 0xfc00 && g[0] <= 0xfdff) return true;
    if (g[0] >= 0xfe80 && g[0] <= 0xfebf) return true;
    if (g[0] >= 0xfec0 && g[0] <= 0xfeff) return true;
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

  // Normalizes one stored disabled-sites entry (bare host or pasted URL)
  // to the `normalizeHost` form; "" for unusable entries.
  function normalizeDisabledSite(entry) {
    if (typeof entry !== "string") return "";
    const trimmed = entry.trim();
    if (!trimmed) return "";
    if (trimmed.includes("://")) return normalizeHost(trimmed);
    return trimmed
      .split("/")[0]
      .toLowerCase()
      .replace(/\.+$/, "")
      .replace(/^www\./, "");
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

  function urlOrigin(rawUrl) {
    if (typeof rawUrl !== "string" || !rawUrl) return "";
    try {
      const origin = new URL(rawUrl).origin;
      return origin && origin !== "null" ? origin : "";
    } catch {
      return "";
    }
  }

  // Alt+Click bypass is bound to the exact link that was clicked (hash-stripped).
  // When `tabId` is present (e.g. Firefox / non-Chromium), strict tabId matching
  // applies. Chromium omits `DownloadItem.tabId`, so the fallback binds to
  // `incognito` (when both sides report it) and `referrer` origin (when both
  // `referrer` and `pageUrl` are present; empty `no-referrer` remains allowed).
  function altBypassApplies({ altBypass, tabId, incognito, referrer, targetUrl, downloadUrl, now }) {
    if (!altBypass || typeof now !== "number" || now >= altBypass.until) return false;
    if (typeof tabId === "number" && tabId >= 0) {
      if (altBypass.tabId !== tabId) return false;
    } else {
      if (
        typeof altBypass.incognito === "boolean" &&
        typeof incognito === "boolean" &&
        altBypass.incognito !== incognito
      ) {
        return false;
      }
      if (
        typeof referrer === "string" &&
        referrer !== "" &&
        typeof altBypass.pageUrl === "string" &&
        altBypass.pageUrl !== ""
      ) {
        const refOrigin = urlOrigin(referrer);
        const pageOrigin = urlOrigin(altBypass.pageUrl);
        if (!refOrigin || !pageOrigin || refOrigin !== pageOrigin) {
          return false;
        }
      }
    }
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
  function denyReason({ settings, targetUrl, downloadUrl, referrer, totalBytes, now, altBypass, tabId, incognito }) {
    if (altBypassApplies({ altBypass, tabId, incognito, referrer, targetUrl, downloadUrl, now })) {
      return "alt-bypass";
    }
    // `settings === null` means the worker has not loaded settings yet
    // (cold start) or the load failed. Never intercept — and therefore
    // never pause — on unknown settings: pausing/resuming a download
    // LeanGet then ignores can break non-resumable/single-use transfers.
    // The download stays in Chrome; the caller loads settings before the
    // decision when it can. Silent like global-off (no popup text).
    if (settings === null || settings === undefined) {
      return "settings-not-loaded";
    }
    if (!settings.enabled) {
      return "global-off";
    }
    // LG-R22: legacy stored entries may be unnormalized ("WWW.Example.COM.",
    // a pasted URL); normalize each entry the same way hosts are, or the
    // pause silently never matches. A paused site also covers its
    // subdomains (downloads.example.com), never its parent or siblings.
    const disabledSites = (Array.isArray(settings.disabledSites)
      ? settings.disabledSites
      : []
    )
      .map(normalizeDisabledSite)
      .filter(Boolean);
    const referrerHost = normalizeHost(referrer || "");
    const targetHost = normalizeHost(targetUrl || "");
    const sitePaused = (host) =>
      Boolean(host) &&
      disabledSites.some((site) => host === site || host.endsWith(`.${site}`));
    if (sitePaused(referrerHost) || sitePaused(targetHost)) {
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

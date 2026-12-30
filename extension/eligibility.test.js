"use strict";

// Node test for the pause-before-eligibility decision. Run: node extension/eligibility.test.js
const assert = require("node:assert");
const { normalizeHost, isLocalOrPrivateHost, shouldIntercept, denyReason, denyReasonText, parseMinSizeMB, DEFAULT_MIN_SIZE_MB, MAX_MIN_SIZE_MB, isSameSite, filterSendableCookies } = require("./eligibility.js");

const settings = { enabled: true, minSizeMB: 1, disabledSites: [] };

// Unknown settings (cold worker wake / failed load) are NOT intercepted:
// pausing a download LeanGet then ignores can break non-resumable or
// single-use-token transfers, so it stays in Chrome untouched.
assert.strictEqual(
  shouldIntercept({ settings: null, targetUrl: "https://example.com/a.zip", totalBytes: 1, now: 1, altBypass: null }),
  false
);
assert.strictEqual(
  shouldIntercept({ settings: undefined, targetUrl: "https://example.com/a.zip", totalBytes: 2 * 1024 * 1024, now: 1, altBypass: null }),
  false
);

// Alt+Click bypass wins before any pause, but only for the clicked tab+link.
const bypass = { tabId: 7, url: "https://example.com/a.zip", until: 200 };
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.zip", tabId: 7, totalBytes: 2 * 1024 * 1024, now: 100, altBypass: bypass }),
  false
);
// Same window, other tab: still intercepted.
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.zip", tabId: 8, totalBytes: 2 * 1024 * 1024, now: 100, altBypass: bypass }),
  true
);
// Same tab, different link: still intercepted.
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/b.zip", tabId: 7, totalBytes: 2 * 1024 * 1024, now: 100, altBypass: bypass }),
  true
);
// Redirected final URL still matches via the original download URL.
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "https://cdn.example.com/a.zip?sig=1",
    downloadUrl: "https://example.com/a.zip",
    tabId: 7,
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: bypass,
  }),
  false
);
// Expired bypass does not apply.
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.zip", tabId: 7, totalBytes: 2 * 1024 * 1024, now: 200, altBypass: bypass }),
  true
);

// Chromium DownloadItem omits tabId: fallback binds to URL, incognito, and
// referrer origin (while allowing empty no-referrer and origin-only referrer
// from strict-origin-when-cross-origin).
const chromeBypass = {
  tabId: 7,
  url: "https://cdn.example.com/a.zip#frag",
  pageUrl: "https://page.test/downloads/list.html",
  incognito: false,
  until: 200,
};
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "https://page.test/downloads/list.html",
    incognito: false,
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: chromeBypass,
  }),
  false,
  "Chromium DownloadItem without tabId bypasses on matching URL/origin/incognito"
);
assert.strictEqual(
  denyReason({
    settings,
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "https://page.test/",
    incognito: false,
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: chromeBypass,
  }),
  "alt-bypass",
  "cross-origin download with origin-only referrer bypasses"
);
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "",
    incognito: false,
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: chromeBypass,
  }),
  false,
  "empty referrer (no-referrer link) bypasses"
);
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "https://cdn.example.com/other.zip",
    referrer: "https://page.test/",
    incognito: false,
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: chromeBypass,
  }),
  true,
  "different URL without tabId is still intercepted"
);
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "https://page.test/",
    incognito: true,
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: chromeBypass,
  }),
  true,
  "mismatched incognito without tabId is still intercepted"
);
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "https://evil.test/",
    incognito: false,
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: chromeBypass,
  }),
  true,
  "mismatched referrer origin without tabId is still intercepted"
);
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "https://page.test/",
    incognito: false,
    totalBytes: 2 * 1024 * 1024,
    now: 200,
    altBypass: chromeBypass,
  }),
  true,
  "expired bypass without tabId is still intercepted"
);

// Disabled interception and known-small downloads never pause Chrome.
assert.strictEqual(
  shouldIntercept({ settings: { ...settings, enabled: false }, targetUrl: "https://example.com/a.zip", totalBytes: 10, now: 1, altBypass: null }),
  false
);
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.bin", totalBytes: 1024 * 1024 - 1, now: 1, altBypass: null }),
  false
);
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.bin", totalBytes: 1024 * 1024, now: 1, altBypass: null }),
  true
);
// Unknown size (chunked) stays eligible.
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.bin", totalBytes: 0, now: 1, altBypass: null }),
  true
);

// A disabled site blocks by target host and by referrer host.
assert.strictEqual(
  shouldIntercept({
    settings: { ...settings, disabledSites: ["example.com"] },
    targetUrl: "https://www.example.com/a.zip",
    totalBytes: 0,
    now: 1,
    altBypass: null,
  }),
  false
);
assert.strictEqual(
  shouldIntercept({
    settings: { ...settings, disabledSites: ["news.test"] },
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "https://news.test/page",
    totalBytes: 0,
    now: 1,
    altBypass: null,
  }),
  false
);

assert.strictEqual(normalizeHost("https://www.Example.COM/a"), "example.com");
assert.strictEqual(normalizeHost("not a url"), "");
// Trailing dot(s) are the same host: `example.com.` must match a disabled `example.com`.
assert.strictEqual(normalizeHost("https://example.com./a"), "example.com");
assert.strictEqual(normalizeHost("https://www.example.com./a"), "example.com");
assert.strictEqual(normalizeHost("https://example.com../a"), "example.com");
assert.strictEqual(
  shouldIntercept({
    settings: { ...settings, disabledSites: ["example.com"] },
    targetUrl: "https://example.com./a.zip",
    totalBytes: 0,
    now: 1,
    altBypass: null,
  }),
  false
);
assert.strictEqual(
  shouldIntercept({
    settings: { ...settings, disabledSites: ["news.test"] },
    targetUrl: "https://cdn.example.com/a.zip",
    referrer: "https://news.test./page",
    totalBytes: 0,
    now: 1,
    altBypass: null,
  }),
  false
);

// RB-35: public initiators must not route private/loopback targets through the native helper;
// private -> private (LAN sites) and explicit context-menu downloads still work.
for (const local of [
  "http://127.0.0.1:8080/file.bin",
  "http://localhost:3000/download/a.zip",
  "http://[::1]/a.bin",
  "http://10.0.0.5/a.zip",
  "http://172.16.4.2/a.zip",
  "http://192.168.1.10/a.zip",
  "http://169.254.1.2/a.zip",
  "http://nas/a.zip",
  "http://printer.local/a.zip",
  "http://[fd00::1]/a.zip",
  "http://[::ffff:192.168.1.1]/a.zip",
]) {
  assert.strictEqual(isLocalOrPrivateHost(local), true, local);
  assert.strictEqual(
    shouldIntercept({
      settings,
      targetUrl: local,
      referrer: "https://public.example/page",
      totalBytes: 2 * 1024 * 1024,
      now: 1,
      altBypass: null,
    }),
    false,
    `public page must not intercept ${local}`
  );
  assert.strictEqual(
    shouldIntercept({
      settings,
      targetUrl: local,
      totalBytes: 2 * 1024 * 1024,
      now: 1,
      altBypass: null,
    }),
    false,
    `missing initiator must not intercept ${local}`
  );
  assert.strictEqual(
    shouldIntercept({
      settings,
      targetUrl: local,
      referrer: "http://192.168.1.20/index.html",
      totalBytes: 2 * 1024 * 1024,
      now: 1,
      altBypass: null,
    }),
    true,
    `LAN page may still intercept ${local}`
  );
}
for (const publicUrl of [
  "https://example.com/a.zip",
  "http://8.8.8.8/a.bin",
  "https://203.0.113.5/a.bin",
  "https://[2606:4700:4700::1111]/a.bin",
]) {
  assert.strictEqual(isLocalOrPrivateHost(publicUrl), false, publicUrl);
  assert.strictEqual(
    shouldIntercept({
      settings,
      targetUrl: publicUrl,
      referrer: "https://public.example/page",
      totalBytes: 2 * 1024 * 1024,
      now: 1,
      altBypass: null,
    }),
    true,
    publicUrl
  );
}
assert.strictEqual(
  shouldIntercept({
    settings,
    targetUrl: "http://192.168.1.10/a.zip",
    referrer: "https://public.example/page",
    totalBytes: 2 * 1024 * 1024,
    now: 100,
    altBypass: bypass,
    tabId: 7,
  }),
  false
);
assert.strictEqual(isLocalOrPrivateHost("not a url"), false);
// Translation prefixes embedding a private IPv4 are private; embedding a
// public IPv4 stays public (NAT64 well-known/local-use, SIIT, 6to4).
for (const [url, expected] of [
  ["http://[64:ff9b::a00:1]/a.bin", true],
  ["http://[64:ff9b::10.0.0.1]/a.bin", true],
  ["http://[64:ff9b::808:808]/a.bin", false],
  ["http://[64:ff9b:1:a00:1::]/a.bin", true],
  ["http://[64:ff9b:1::a00:1]/a.bin", true],
  ["http://[64:ff9b:1:808:808::808:808]/a.bin", false],
  ["http://[::ffff:0:a00:1]/a.bin", true],
  ["http://[::ffff:0:808:808]/a.bin", false],
  ["http://[2002:a00:1::]/a.bin", true],
  ["http://[2002:c0a8:101::]/a.bin", true],
  ["http://[2002:808:808::]/a.bin", false],
]) {
  assert.strictEqual(isLocalOrPrivateHost(url), expected, url);
}

// UX-012 deny reasons: only site-paused / RB-35 (private-target) get popup text;
// global-off, below-min-size and alt-bypass stay silent.
assert.strictEqual(denyReason({ settings, targetUrl: "https://example.com/a.zip", totalBytes: 2 * 1024 * 1024, now: 1, altBypass: null }), null);
assert.strictEqual(
  denyReason({ settings: { ...settings, disabledSites: ["example.com"] }, targetUrl: "https://example.com/a.zip", totalBytes: 0, now: 1, altBypass: null }),
  "site-paused"
);
assert.strictEqual(
  denyReason({ settings, targetUrl: "http://192.168.1.10/a.zip", referrer: "https://public.example/", totalBytes: 0, now: 1, altBypass: null }),
  "private-target"
);
assert.strictEqual(
  denyReason({ settings: { ...settings, enabled: false }, targetUrl: "https://example.com/a.zip", totalBytes: 0, now: 1, altBypass: null }),
  "global-off"
);
assert.strictEqual(
  denyReason({ settings, targetUrl: "https://example.com/a.bin", totalBytes: 1, now: 1, altBypass: null }),
  "below-min-size"
);
assert.strictEqual(
  denyReason({ settings, targetUrl: "https://example.com/a.zip", tabId: 7, totalBytes: 0, now: 100, altBypass: bypass }),
  "alt-bypass"
);
// Cold settings: denied as settings-not-loaded, silently (no popup text).
assert.strictEqual(
  denyReason({ settings: null, targetUrl: "https://example.com/a.zip", totalBytes: 1, now: 1, altBypass: null }),
  "settings-not-loaded"
);
assert.strictEqual(denyReasonText("settings-not-loaded"), "");
assert.strictEqual(denyReasonText("site-paused"), "this site is paused");
assert.strictEqual(denyReasonText("private-target"), "local/private target from a public page");
assert.strictEqual(denyReasonText("global-off"), "");
assert.strictEqual(denyReasonText("below-min-size"), "");
assert.strictEqual(denyReasonText("alt-bypass"), "");
assert.strictEqual(denyReasonText(null), "");

// LG-R18-008: shared minSizeMB parser — valid values pass, everything else is null
// (callers fall back to DEFAULT_MIN_SIZE_MB, never to silent 0).
assert.strictEqual(DEFAULT_MIN_SIZE_MB, 1);
assert.strictEqual(MAX_MIN_SIZE_MB, 10240);
for (const [raw, expected] of [[0, 0], [1, 1], [2.5, 2.5], ["3", 3], [" 4 ", 4], [MAX_MIN_SIZE_MB, MAX_MIN_SIZE_MB]]) {
  assert.strictEqual(parseMinSizeMB(raw), expected, `valid ${JSON.stringify(raw)}`);
}
for (const raw of ["abc", "", "  ", -1, -0.5, NaN, Infinity, -Infinity, 1e999, MAX_MIN_SIZE_MB + 1, null, undefined, true, false, {}, []]) {
  assert.strictEqual(parseMinSizeMB(raw), null, `invalid ${JSON.stringify(raw)}`);
}
// Invalid stored values gate at the 1 MB default in the eligibility formula itself:
// a 512 KiB download is below-min-size, a 2 MiB one is intercepted.
for (const bad of ["abc", -1, 1e999, MAX_MIN_SIZE_MB + 1]) {
  assert.strictEqual(
    denyReason({ settings: { ...settings, minSizeMB: bad }, targetUrl: "https://example.com/a.bin", totalBytes: 512 * 1024, now: 1, altBypass: null }),
    "below-min-size",
    `invalid minSizeMB ${bad} falls back to default`
  );
  assert.strictEqual(
    shouldIntercept({ settings: { ...settings, minSizeMB: bad }, targetUrl: "https://example.com/a.bin", totalBytes: 2 * 1024 * 1024, now: 1, altBypass: null }),
    true,
    `invalid minSizeMB ${bad} still intercepts above default`
  );
}
// Valid 0 keeps its meaning: intercept at any known size.
assert.strictEqual(
  shouldIntercept({ settings: { ...settings, minSizeMB: 0 }, targetUrl: "https://example.com/a.bin", totalBytes: 1, now: 1, altBypass: null }),
  true
);
// LG-048: fc00::/7, fe80::/10 and fec0::/10 (deprecated site-local, non-global
// per the IANA special-purpose registry — same verdict as the native classifier
// in src/core/http.rs) are range checks on the first hextet, not nibble
// patterns — abbreviated groups outside the ranges (fc0:: = 0x0fc0, fe8:: = 0x0fe8)
// are NOT private, while the exact range edges are.
for (const [url, expected] of [
  ["http://[fc0::]/a.bin", false],
  ["http://[fc00::]/a.bin", true],
  ["http://[fdff::1]/a.bin", true],
  ["http://[fd00::1]/a.bin", true],
  ["http://[fe7f::1]/a.bin", false],
  ["http://[fe80::1]/a.bin", true],
  ["http://[febf::1]/a.bin", true],
  ["http://[fec0::1]/a.bin", true],
  ["http://[feff::1]/a.bin", true],
  ["http://[ff00::1]/a.bin", false],
  ["http://[fe8::1]/a.bin", false],
]) {
  assert.strictEqual(isLocalOrPrivateHost(url), expected, url);
}

// LG-011: same-site is host equality or a subdomain relation between referrer and
// target (no PSL in the extension; sibling subdomains fail closed as cross-site).
assert.strictEqual(isSameSite("https://example.com/page", "https://example.com/f.zip"), true);
assert.strictEqual(isSameSite("https://www.example.com/page", "https://example.com/f.zip"), true);
assert.strictEqual(isSameSite("https://example.com/page", "https://cdn.example.com/f.zip"), true);
assert.strictEqual(isSameSite("https://www.example.com/page", "https://cdn.example.com/f.zip"), false);
assert.strictEqual(isSameSite("https://example.com/page", "https://evil-example.com/f.zip"), false);
assert.strictEqual(isSameSite("https://example.com/page", "https://example.org/f.zip"), false);
assert.strictEqual(isSameSite("https://example.com./page", "https://example.com/f.zip"), true);
assert.strictEqual(isSameSite("", "https://example.com/f.zip"), false);
assert.strictEqual(isSameSite("not a url", "https://example.com/f.zip"), false);
assert.strictEqual(isSameSite("https://example.com/page", "not a url"), false);

const sendNames = (cookies, url, referrer) =>
  filterSendableCookies(cookies, url, referrer).map((c) => c.name);
const mixedCookies = [
  { name: "strict", value: "1", sameSite: "strict", secure: true },
  { name: "lax", value: "2", sameSite: "lax", secure: false },
  { name: "unspecified", value: "3", sameSite: "unspecified", secure: false },
  { name: "missing", value: "4", secure: false },
  { name: "none", value: "5", sameSite: "no_restriction", secure: true },
  { name: "none-insecure", value: "6", sameSite: "none", secure: false },
];
// Same-site initiator: everything goes (over https).
assert.deepStrictEqual(
  sendNames(mixedCookies, "https://example.com/f.zip", "https://example.com/page"),
  ["strict", "lax", "unspecified", "missing", "none", "none-insecure"]
);
// Cross-site initiator: Strict/Lax/unspecified/missing are dropped; only a Secure
// SameSite=None cookie may cross.
assert.deepStrictEqual(
  sendNames(mixedCookies, "https://example.com/f.zip", "https://evil.test/page"),
  ["none"]
);
// Unknown initiator fails closed the same way.
assert.deepStrictEqual(sendNames(mixedCookies, "https://example.com/f.zip", ""), ["none"]);
assert.deepStrictEqual(sendNames(mixedCookies, "https://example.com/f.zip", null), ["none"]);
// Plain http drops Secure cookies even same-site (none of really is Secure here).
assert.deepStrictEqual(
  sendNames(mixedCookies, "http://example.com/f.zip", "https://example.com/page"),
  ["lax", "unspecified", "missing", "none-insecure"]
);
// Capitalised scheme + capitalised SameSite values behave identically (LG-046/LG-011).
assert.deepStrictEqual(
  sendNames(
    [{ name: "s", value: "1", sameSite: "Strict", secure: true }],
    "HTTPS://example.com/f.zip",
    "https://other.test/"
  ),
  []
);
assert.deepStrictEqual(filterSendableCookies(null, "https://example.com/f.zip", "https://example.com/"), []);
assert.deepStrictEqual(filterSendableCookies(mixedCookies, "not a url", "https://example.com/"), []);

// LG-R22: legacy unnormalized disabled-site entries still pause, and a
// paused site covers its subdomains (not parent/siblings).
for (const entry of ["WWW.Example.COM.", "www.example.com", "https://www.example.com/page"]) {
  assert.strictEqual(
    denyReason({
      settings: { ...settings, disabledSites: [entry] },
      targetUrl: "https://downloads.example.com/a.zip",
      totalBytes: 0,
      now: 1,
      altBypass: null,
    }),
    "site-paused",
    `legacy entry ${entry} pauses subdomains`
  );
}
assert.strictEqual(
  shouldIntercept({
    settings: { ...settings, disabledSites: ["downloads.example.com"] },
    targetUrl: "https://example.com/a.zip",
    totalBytes: 0,
    now: 1,
    altBypass: null,
  }),
  true,
  "pausing a subdomain does not pause the parent"
);
assert.strictEqual(
  shouldIntercept({
    settings: { ...settings, disabledSites: ["example.com"] },
    targetUrl: "https://evil-example.com/a.zip",
    totalBytes: 0,
    now: 1,
    altBypass: null,
  }),
  true,
  "suffix lookalikes are not subdomains"
);

console.log("eligibility.test.js: ok");

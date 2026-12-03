"use strict";

// Node test for the pause-before-eligibility decision. Run: node extension/eligibility.test.js
const assert = require("node:assert");
const { normalizeHost, shouldIntercept } = require("./eligibility.js");

const settings = { enabled: true, minSizeMB: 1, disabledSites: [] };

// Unknown settings (cold worker wake) are intercepted so the async settings load can decide.
assert.strictEqual(
  shouldIntercept({ settings: null, targetUrl: "https://example.com/a.zip", totalBytes: 1, now: 1, altBypassUntil: 0 }),
  true
);

// Alt+Click bypass wins before any pause.
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.zip", totalBytes: 10, now: 100, altBypassUntil: 200 }),
  false
);

// Disabled interception and known-small downloads never pause Chrome.
assert.strictEqual(
  shouldIntercept({ settings: { ...settings, enabled: false }, targetUrl: "https://example.com/a.zip", totalBytes: 10, now: 1, altBypassUntil: 0 }),
  false
);
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.bin", totalBytes: 1024 * 1024 - 1, now: 1, altBypassUntil: 0 }),
  false
);
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.bin", totalBytes: 1024 * 1024, now: 1, altBypassUntil: 0 }),
  true
);
// Unknown size (chunked) stays eligible.
assert.strictEqual(
  shouldIntercept({ settings, targetUrl: "https://example.com/a.bin", totalBytes: 0, now: 1, altBypassUntil: 0 }),
  true
);

// A disabled site blocks by target host and by referrer host.
assert.strictEqual(
  shouldIntercept({
    settings: { ...settings, disabledSites: ["example.com"] },
    targetUrl: "https://www.example.com/a.zip",
    totalBytes: 0,
    now: 1,
    altBypassUntil: 0,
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
    altBypassUntil: 0,
  }),
  false
);

assert.strictEqual(normalizeHost("https://www.Example.COM/a"), "example.com");
assert.strictEqual(normalizeHost("not a url"), "");

console.log("eligibility.test.js: ok");

"use strict";

// Guard the least-privilege boundary documented in PRIVACY.md.
// Chromium host permissions already grant access to sensitive Tab fields for
// matching HTTP(S) pages; the separate "tabs" permission would widen that
// access to unrelated schemes such as browser-internal pages.
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");

const manifest = JSON.parse(
  fs.readFileSync(path.join(__dirname, "manifest.json"), "utf8")
);
const permissions = new Set(manifest.permissions || []);
const hostPermissions = new Set(manifest.host_permissions || []);

assert.ok(permissions.has("cookies"), "authenticated downloads require cookie access");
assert.ok(!permissions.has("tabs"), 'do not request the broader "tabs" permission');
assert.ok(hostPermissions.has("http://*/*"), "HTTP host access is required");
assert.ok(hostPermissions.has("https://*/*"), "HTTPS host access is required");

const contentMatches = new Set(
  (manifest.content_scripts || []).flatMap((script) => script.matches || [])
);
assert.ok(contentMatches.has("http://*/*"), "Alt+Click must work on HTTP pages");
assert.ok(contentMatches.has("https://*/*"), "Alt+Click must work on HTTPS pages");

console.log("permissions.test.js: ok");

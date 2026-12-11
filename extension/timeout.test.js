"use strict";

// Node test for the browser <-> native host timeout split (AIO review P3-1).
// Run: node extension/timeout.test.js
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");

const background = fs.readFileSync(path.join(__dirname, "background.js"), "utf8");
const host = fs.readFileSync(
  path.join(__dirname, "..", "src", "bin", "leanget_host.rs"),
  "utf8"
);

function constant(source, pattern, label) {
  const match = source.match(pattern);
  assert.ok(match, `${label} not found`);
  return Number(match[1]);
}

// The browser gives up after NATIVE_TIMEOUT_MS; the host can spend the probe, discovery and
// pipe exchange budgets before it answers. The host must report first, otherwise the popup
// shows a timeout while LeanGet may still queue the download and Chrome resumes its own.
const nativeTimeoutMs = constant(
  background,
  /const NATIVE_TIMEOUT_MS = (\d+);/,
  "NATIVE_TIMEOUT_MS"
);
const probeSecs = constant(
  host,
  /const INITIAL_PROBE_TIMEOUT_SECS: u64 = (\d+);/,
  "INITIAL_PROBE_TIMEOUT_SECS"
);
const discoverySecs = constant(
  host,
  /const DISCOVERY_TIMEOUT_SECS: u64 = (\d+);/,
  "DISCOVERY_TIMEOUT_SECS"
);
const exchangeSecs = constant(
  host,
  /const PIPE_EXCHANGE_TIMEOUT_SECS: u64 = (\d+);/,
  "PIPE_EXCHANGE_TIMEOUT_SECS"
);

const worstCaseMs = (probeSecs + discoverySecs + exchangeSecs) * 1000;
assert.ok(
  nativeTimeoutMs > worstCaseMs,
  `NATIVE_TIMEOUT_MS (${nativeTimeoutMs}) must exceed the host worst case (${worstCaseMs})`
);

// A cold start only answers after the app's IPC handler is ready; a shorter
// exchange would fail every launch that is still starting. Parsed from ipc.rs
// so the two constants cannot drift apart silently.
const ipcSource = fs.readFileSync(
  path.join(__dirname, "..", "src", "io", "ipc.rs"),
  "utf8"
);
const handlerReadySecs = constant(
  ipcSource,
  /HANDLER_READY_TIMEOUT: Duration = Duration::from_secs\((\d+)\)/,
  "HANDLER_READY_TIMEOUT"
);
assert.ok(
  exchangeSecs > handlerReadySecs,
  `PIPE_EXCHANGE_TIMEOUT_SECS (${exchangeSecs}) must outlast HANDLER_READY_TIMEOUT (${handlerReadySecs} s)`
);

console.log("timeout.test.js: ok");

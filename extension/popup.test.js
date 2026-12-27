"use strict";

// Node tests for the popup's pure status helpers (UX-011/UX-012): queued-count
// honesty, Send-label visible/total split, host-failure text. popup.js guards its
// DOMContentLoaded registration, so it can be required without a document.
// Run: node extension/popup.test.js
const assert = require("node:assert");

global.LeanGetProtocol = require("./protocol.js");
global.LeanGetEligibility = require("./eligibility.js");
const {
  MAX_RENDER_LINKS,
  formatSendLabel,
  formatQueuedText,
  hostFailureStatusText,
  resolveMinSizeInput,
} = require("./popup.js");

// Send button: visible-selected vs total selected.
assert.strictEqual(formatSendLabel(3, 3), "Send (3)");
assert.strictEqual(formatSendLabel(0, 0), "Send (0)");
assert.strictEqual(formatSendLabel(2, 5), "Send (2 visible · 5 total)");

// Queued status: existing wording without drops; honest denominator + skipped
// parenthetical only for the kinds that actually dropped items.
assert.strictEqual(
  formatQueuedText(2, 3, {}),
  "Queued 2 of 3 downloads in LeanGet."
);
assert.strictEqual(
  formatQueuedText(1, 1, { droppedLocal: 2, droppedOverCap: 0 }),
  "Queued 1 of 3 (2 local/private skipped)"
);
assert.strictEqual(
  formatQueuedText(200, 200, { droppedLocal: 0, droppedOverCap: 50 }),
  "Queued 200 of 250 (50 over 200 cap skipped)"
);
assert.strictEqual(
  formatQueuedText(1, 2, { droppedLocal: 1, droppedOverCap: 3 }),
  "Queued 1 of 6 (1 local/private skipped, 3 over 200 cap skipped)"
);

// Host failures reuse protocol.js describeHost text; non-host errors keep fallback.
assert.strictEqual(
  hostFailureStatusText({ ok: false, error: "Update LeanGet to continue" }, "fallback"),
  "Update LeanGet to continue"
);
assert.strictEqual(
  hostFailureStatusText({ ok: false, error: "Timed out waiting for LeanGet" }, "fallback"),
  "Host offline: Timed out waiting for LeanGet"
);
assert.strictEqual(
  hostFailureStatusText({ ok: false, error: "No valid HTTP/HTTPS URLs selected" }, "fallback"),
  "fallback"
);
assert.strictEqual(hostFailureStatusText({ ok: false }, "Batch send failed."), "Batch send failed.");

// renderLinks DOM cap matches the router/content cap of 200.
assert.strictEqual(MAX_RENDER_LINKS, 200);

// LG-R18-008: min-size input resolves through the shared eligibility parser;
// invalid entries are rejected with a hint (previous value kept), never stored as 0.
assert.deepStrictEqual(resolveMinSizeInput("2"), { ok: true, value: 2, hint: "" });
assert.deepStrictEqual(resolveMinSizeInput(0), { ok: true, value: 0, hint: "" });
for (const raw of ["abc", "", -1, "1e999", 10241]) {
  const resolved = resolveMinSizeInput(raw);
  assert.strictEqual(resolved.ok, false, `rejected ${JSON.stringify(raw)}`);
  assert.strictEqual(resolved.value, null);
  assert.match(resolved.hint, /0 to 10240 MB/);
}

console.log("popup.test.js: ok");

"use strict";

// Node test for the extension <-> app protocol helpers. Run: node extension/protocol.test.js
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const { PROTOCOL_VERSION, withVersion, describeHost, protocolTooNew, isAmbiguousExchangeTimeout, shouldResumePausedDownload } = require("./protocol.js");

// The extension and the app must agree on the protocol number.
const ipc = fs.readFileSync(path.join(__dirname, "..", "src", "io", "ipc.rs"), "utf8");
const match = ipc.match(/pub const IPC_PROTOCOL_VERSION: u32 = (\d+);/);
assert.ok(match, "IPC_PROTOCOL_VERSION not found in src/io/ipc.rs");
assert.strictEqual(Number(match[1]), PROTOCOL_VERSION);

// Requests get the version without mutating the caller's object.
const payload = { cmd: "ping" };
assert.deepStrictEqual(withVersion(payload), { cmd: "ping", v: PROTOCOL_VERSION });
assert.deepStrictEqual(payload, { cmd: "ping" });

// Current app: connected with its version. The version comes from Cargo.toml so this
// fixture cannot go stale when the crate version bumps (LG-036).
const cargoToml = fs.readFileSync(path.join(__dirname, "..", "Cargo.toml"), "utf8");
const crateVersion = cargoToml.match(/^version = "([^"]+)"/m)[1];
assert.deepStrictEqual(
  describeHost({ ok: true, error: null, protocol: 1, app_version: crateVersion }),
  { text: `Connected · ${crateVersion}`, cls: "status ok", title: "" }
);
// App older than the protocol field: still connected, but nudged to update.
assert.strictEqual(describeHost({ ok: true, error: null }).cls, "status warn");
// App refuses a newer protocol.
assert.strictEqual(
  describeHost({ ok: false, error: "The browser extension needs a newer LeanGet (...). Update LeanGet." }).text,
  "Update LeanGet"
);
// ipc.rs also emits a lowercase "update LeanGet" (its pipe-client error): the match
// must be case-insensitive or that refusal reads as a generic "Host offline" (LG-012).
assert.strictEqual(
  describeHost({
    ok: false,
    error: `LeanGet answered with protocol ${PROTOCOL_VERSION + 1}, this LeanGet speaks ${PROTOCOL_VERSION}; update LeanGet`,
  }).text,
  "Update LeanGet"
);
// A newer app protocol must never report green `Connected`, even on an ok reply (LG-012).
assert.strictEqual(protocolTooNew({ ok: true, protocol: PROTOCOL_VERSION + 1 }), true);
assert.strictEqual(protocolTooNew({ ok: true, protocol: PROTOCOL_VERSION }), false);
assert.strictEqual(protocolTooNew({ ok: true }), false);
assert.strictEqual(protocolTooNew(undefined), false);
{
  const tooNew = describeHost({ ok: true, protocol: PROTOCOL_VERSION + 1 });
  assert.strictEqual(tooNew.cls, "status warn");
  assert.strictEqual(tooNew.text, "Update extension");
  assert.ok(tooNew.title.includes(String(PROTOCOL_VERSION + 1)), tooNew.title);
}
// No host at all.
assert.strictEqual(describeHost({ ok: false, error: "Specified native messaging host not found." }).text, "Host offline");
assert.strictEqual(describeHost(undefined).cls, "status err");

// Protocol gate (R16 003): only an integer in [1, PROTOCOL_VERSION] is a clean
// "Connected". protocol 1 is that clean case.
assert.deepStrictEqual(
  describeHost({ ok: true, error: null, protocol: 1, app_version: crateVersion }),
  { text: `Connected · ${crateVersion}`, cls: "status ok", title: "" }
);
// Newer than this extension: warn/Update, mirroring the Rust ipc.rs guard
// ("LeanGet answered with protocol {n}, this LeanGet speaks {v}; update LeanGet").
{
  const host = describeHost({ ok: true, error: null, protocol: 999, app_version: "9.9.9" });
  assert.strictEqual(host.text, "Update extension");
  assert.strictEqual(host.cls, "status warn");
  assert.strictEqual(
    host.title,
    `This LeanGet speaks protocol 999, newer than this extension (${PROTOCOL_VERSION}). Update the browser extension.`
  );
}
// Zero / fractional protocols: older/unknown warn branch, never clean Connected.
for (const bad of [0, 1.5]) {
  const host = describeHost({ ok: true, error: null, protocol: bad, app_version: crateVersion });
  assert.strictEqual(host.cls, "status warn", `protocol ${bad} must not read clean`);
  assert.strictEqual(host.text, "Connected · update LeanGet");
}

// Resume decision (R16 001): ambiguous exchange timeout => never resume (the
// host may have queued the download); definitive failure => resume; a
// confirmed handoff / ok reply => no resume.
const ambiguousResp = { ok: false, error: "Timed out waiting for LeanGet", ambiguous: true, exchangeTimeout: true };
const definitiveResp = { ok: false, error: "Specified native messaging host not found." };
assert.strictEqual(isAmbiguousExchangeTimeout(ambiguousResp), true);
assert.strictEqual(isAmbiguousExchangeTimeout({ ok: false, exchangeTimeout: true }), true);
assert.strictEqual(isAmbiguousExchangeTimeout(definitiveResp), false);
assert.strictEqual(isAmbiguousExchangeTimeout(null), false);
assert.strictEqual(shouldResumePausedDownload(ambiguousResp, false), false);
assert.strictEqual(shouldResumePausedDownload(definitiveResp, false), true);
assert.strictEqual(shouldResumePausedDownload({ ok: false, error: "nope" }, false), true);
assert.strictEqual(shouldResumePausedDownload({ ok: true }, false), false);
assert.strictEqual(shouldResumePausedDownload(definitiveResp, true), false);
assert.strictEqual(shouldResumePausedDownload(null, true), false);
// Nothing was dispatched before the failure (e.g. settings read failed): resume.
assert.strictEqual(shouldResumePausedDownload(null, false), true);
assert.strictEqual(shouldResumePausedDownload(undefined, false), true);

// LG-R19-002: host error/version text is stripped of C0/C1 + bidi/zero-width
// controls and capped at 200 chars before it reaches title/text.
{
  const hostile = describeHost({
    ok: false,
    error: `bad\u202E\u200B\uFEFF\u0001\u0085${"x".repeat(5000)}`,
  });
  assert.strictEqual(hostile.title, `bad${"x".repeat(197)}`);
  assert.ok(hostile.title.length <= 200, "sanitized title must be <=200 chars");
  for (const bad of ["\u202E", "\u200B", "\uFEFF", "\u0001", "\u0085"]) {
    assert.ok(!hostile.title.includes(bad), `title must not contain U+${bad.codePointAt(0).toString(16)}`);
  }

  const longVersion = describeHost({
    ok: true,
    protocol: 1,
    app_version: `1\u202E${"v".repeat(5000)}`,
  });
  assert.strictEqual(longVersion.text, `Connected · 1${"v".repeat(199)}`);
  assert.ok(!longVersion.text.includes("\u202E"), "version text must not contain bidi controls");
  assert.ok(longVersion.text.length <= `Connected · `.length + 200);
}

console.log("protocol.test.js: ok");

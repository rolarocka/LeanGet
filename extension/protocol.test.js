"use strict";

// Node test for the extension <-> app protocol helpers. Run: node extension/protocol.test.js
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const { PROTOCOL_VERSION, withVersion, describeHost, protocolTooNew } = require("./protocol.js");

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

console.log("protocol.test.js: ok");

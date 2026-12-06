"use strict";

// Node test for the extension <-> app protocol helpers. Run: node extension/protocol.test.js
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const { PROTOCOL_VERSION, withVersion, describeHost } = require("./protocol.js");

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
// No host at all.
assert.strictEqual(describeHost({ ok: false, error: "Specified native messaging host not found." }).text, "Host offline");
assert.strictEqual(describeHost(undefined).cls, "status err");

console.log("protocol.test.js: ok");

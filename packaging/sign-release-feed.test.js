"use strict";

// Node test for the feed-signature gate (RB-02): the release gate must verify
// 'releases.win.json.sig' against the key pinned in src/core/app_update.rs, not against
// whichever private key happened to sign the feed.
// Run: node packaging/sign-release-feed.test.js
const assert = require("node:assert");
const crypto = require("node:crypto");
const fs = require("node:fs");
const os = require("node:os");
const path = require("node:path");
const { spawnSync } = require("node:child_process");

const {
  parsePinnedPublicKey,
  verifyFeedFile,
  verifyFeedSignature,
} = require("./sign-release-feed.js");

const script = path.join(__dirname, "sign-release-feed.js");
const repoPinSource = path.join(__dirname, "..", "src", "core", "app_update.rs");

function rawPublicKey(privateKey) {
  const der = crypto.createPublicKey(privateKey).export({ type: "spki", format: "der" });
  return Buffer.from(der).subarray(der.length - 32);
}

function pinSourceFor(rawKey) {
  const bytes = [...rawKey]
    .map((byte) => `0x${byte.toString(16).padStart(2, "0")}`)
    .join(", ");
  return `const FEED_SIGNING_PUBLIC_KEY: [u8; 32] = [${bytes}];\n`;
}

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), "leanget-sign-test-"));
const feedPath = path.join(tmp, "releases.win.json");
const sigPath = path.join(tmp, "releases.win.json.sig");
const fixturePinPath = path.join(tmp, "fixture-app-update.rs");
const feed = Buffer.from('{"Assets":[{"FileName":"LeanGet-win-Setup.exe"}]}\n', "utf8");
fs.writeFileSync(feedPath, feed);

const pinned = crypto.generateKeyPairSync("ed25519");
const foreign = crypto.generateKeyPairSync("ed25519");
const pinnedRaw = rawPublicKey(pinned.privateKey);
const foreignRaw = rawPublicKey(foreign.privateKey);

const pinnedSig = crypto.sign(null, feed, pinned.privateKey);
const foreignSig = crypto.sign(null, feed, foreign.privateKey);
fs.writeFileSync(sigPath, `${pinnedSig.toString("hex")}\n`);
fs.writeFileSync(fixturePinPath, pinSourceFor(pinnedRaw));

function runVerify(env) {
  return spawnSync(process.execPath, [script, "--verify", feedPath, sigPath], {
    encoding: "utf8",
    env,
  });
}

// 1. The extractor reads exactly 32 bytes from a pin definition; the real repo pin parses too.
if (parsePinnedPublicKey(pinSourceFor(pinnedRaw)).length !== 32) {
  throw new Error("parsePinnedPublicKey did not return 32 bytes");
}
if (parsePinnedPublicKey(fs.readFileSync(repoPinSource, "utf8")).length !== 32) {
  throw new Error("the real FEED_SIGNING_PUBLIC_KEY in app_update.rs did not parse to 32 bytes");
}
assert.throws(() => parsePinnedPublicKey("const FEED_SIGNING_PUBLIC_KEY: [u8; 32] = [0x01];"));
assert.throws(() => parsePinnedPublicKey("const OTHER: [u8; 32] = [];"));

// 2. A generated pair works positively and rejects a foreign key with the same feed.
assert.strictEqual(verifyFeedSignature(feed, pinnedSig, pinnedRaw), true);
assert.strictEqual(verifyFeedSignature(feed, foreignSig, pinnedRaw), false);
assert.strictEqual(verifyFeedSignature(feed, pinnedSig, foreignRaw), false);
assert.strictEqual(verifyFeedSignature(feed, Buffer.alloc(63), pinnedRaw), false);

// 3. The whole-file check (feed + .sig + pin source) agrees with that result.
assert.strictEqual(verifyFeedFile(feedPath, sigPath, fixturePinPath), null);
fs.writeFileSync(sigPath, `${foreignSig.toString("hex")}\n`);
assert.match(verifyFeedFile(feedPath, sigPath, fixturePinPath), /does not match/);

// 4. The CLI exit code is what the PowerShell gate keys on.
const baseEnv = { ...process.env };
delete baseEnv.LEANGET_FEED_PIN_PATH;
delete baseEnv.LEANGET_FEED_SIGNING_KEY;
delete baseEnv.LEANGET_FEED_SIGNING_KEY_PATH;
fs.writeFileSync(sigPath, `${pinnedSig.toString("hex")}\n`);
const ok = runVerify({ ...baseEnv, LEANGET_FEED_PIN_PATH: fixturePinPath });
assert.strictEqual(ok.status, 0, `pinned fixture must pass: ${ok.stderr}`);

fs.writeFileSync(sigPath, `${foreignSig.toString("hex")}\n`);
const pinnedFixtureReject = runVerify({ ...baseEnv, LEANGET_FEED_PIN_PATH: fixturePinPath });
assert.notStrictEqual(pinnedFixtureReject.status, 0, "a foreign key must fail the fixture pin");

// No override: the real pinned key in app_update.rs rejects a foreign signature. This is the
// release-gate case — a feed signed with the wrong key must not pass as green.
const realPinReject = runVerify(baseEnv);
assert.notStrictEqual(realPinReject.status, 0, "a foreign key must fail the real pinned key");
assert.match(realPinReject.stderr, /does not match the pinned FEED_SIGNING_PUBLIC_KEY/);

// A malformed signature is rejected before the key even matters.
fs.writeFileSync(sigPath, "not-a-signature\n");
assert.notStrictEqual(runVerify(baseEnv).status, 0);

// 5. CLI sign mode -> CLI verify roundtrip with an env-held key in the tmp dir:
// the real script signs, and the real pinned-key verify accepts its output.
const cliKeyPair = crypto.generateKeyPairSync("ed25519");
const cliPem = cliKeyPair.privateKey.export({ type: "pkcs8", format: "pem" });
const cliFeedPath = path.join(tmp, "cli-releases.win.json");
const cliSigPath = path.join(tmp, "cli-releases.win.json.sig");
const cliPinPath = path.join(tmp, "cli-fixture-app-update.rs");
fs.writeFileSync(cliFeedPath, feed);
fs.writeFileSync(cliPinPath, pinSourceFor(rawPublicKey(cliKeyPair.privateKey)));
const signEnv = { ...baseEnv, LEANGET_FEED_SIGNING_KEY: cliPem };
delete signEnv.LEANGET_FEED_SIGNING_KEY_PATH;
const signed = spawnSync(process.execPath, [script, cliFeedPath, cliSigPath], {
  encoding: "utf8",
  env: signEnv,
});
assert.strictEqual(signed.status, 0, `CLI sign must succeed: ${signed.stderr}`);
assert.match(
  fs.readFileSync(cliSigPath, "utf8").trim(),
  /^[0-9a-f]{128}$/,
  "CLI sign must write a 128-hex signature file"
);
const cliVerified = spawnSync(process.execPath, [script, "--verify", cliFeedPath, cliSigPath], {
  encoding: "utf8",
  env: { ...baseEnv, LEANGET_FEED_PIN_PATH: cliPinPath },
});
assert.strictEqual(cliVerified.status, 0, `CLI verify of the signed feed must pass: ${cliVerified.stderr}`);

// 6. A non-Ed25519 env key is refused at load time with a generic message.
const rsaPem = crypto
  .generateKeyPairSync("rsa", { modulusLength: 2048 })
  .privateKey.export({ type: "pkcs8", format: "pem" });
const rsaRejected = spawnSync(process.execPath, [script, cliFeedPath, cliSigPath], {
  encoding: "utf8",
  env: { ...signEnv, LEANGET_FEED_SIGNING_KEY: rsaPem },
});
assert.notStrictEqual(rsaRejected.status, 0, "an RSA signing key must be rejected");
assert.match(rsaRejected.stderr, /not an Ed25519 private key/);

fs.rmSync(tmp, { recursive: true, force: true });
console.log("sign-release-feed.test.js: ok");

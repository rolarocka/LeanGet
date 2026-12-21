#!/usr/bin/env node
// Signs the Velopack update feed ('releases.win.json') with an offline-held Ed25519 key
// (external review LG-002): installed clients verify 'releases.win.json.sig' against a
// public key pinned in src/core/app_update.rs before they trust the feed, so a GitHub
// account compromise alone no longer yields code execution on clients.
//
// Usage:
//   node packaging/sign-release-feed.js <feed.json> <out.sig>
//   node packaging/sign-release-feed.js --generate <privateKeyOut>
//   node packaging/sign-release-feed.js --verify <feed.json> <feed.sig>
//
// Key lookup (sign mode): $LEANGET_FEED_SIGNING_KEY (PEM text, CI secret), else
// $LEANGET_FEED_SIGNING_KEY_PATH, else %LOCALAPPDATA%\LeanGet\signing\releases-win-ed25519.pem.
// The private key must never be committed; back it up offline (password manager /
// encrypted media). Rotating the key means shipping a new pinned public key.
//
// Verify mode (RB-02): checks the signature against FEED_SIGNING_PUBLIC_KEY parsed from
// src/core/app_update.rs, so the release gate fails when the feed was signed with a key the
// installed clients do not trust. $LEANGET_FEED_PIN_PATH overrides that source file (tests).
'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

// DER prefix of an Ed25519 SPKI public key; the raw 32-byte key follows it.
const ED25519_SPKI_PREFIX = Buffer.from('302a300506032b6570032100', 'hex');
const PIN_PATTERN =
  /FEED_SIGNING_PUBLIC_KEY\s*:\s*\[\s*u8\s*;\s*32\s*\]\s*=\s*\[([^\]]*)\]/g;

function fail(message) {
  console.error(`sign-release-feed: ERROR: ${message}`);
  process.exit(1);
}

function defaultKeyPath() {
  const base = process.env.LOCALAPPDATA;
  if (!base) {
    fail('LOCALAPPDATA is not set; pass LEANGET_FEED_SIGNING_KEY_PATH or use --generate <path>.');
  }
  return path.join(base, 'LeanGet', 'signing', 'releases-win-ed25519.pem');
}

// Only Ed25519 keys may sign the feed: an RSA/EC key loaded by mistake must
// fail here with a generic message, not later as a mismatched signature.
function assertEd25519PrivateKey(keyObject) {
  if (!keyObject || keyObject.asymmetricKeyType !== 'ed25519') {
    fail('signing key is not an Ed25519 private key; generate one with: node packaging/sign-release-feed.js --generate <path> and pin the printed public key.');
  }
  return keyObject;
}

function publicKeyHex(privateKey) {
  assertEd25519PrivateKey(privateKey);
  const der = Buffer.from(
    crypto.createPublicKey(privateKey).export({ type: 'spki', format: 'der' })
  );
  // Validate the SPKI prefix and total length before taking the last 32 bytes:
  // the raw 32-byte Ed25519 public key follows ED25519_SPKI_PREFIX (the same
  // prefix publicKeyFromRaw constructs), so anything else is not Ed25519 SPKI.
  if (
    der.length !== ED25519_SPKI_PREFIX.length + 32 ||
    !der.subarray(0, ED25519_SPKI_PREFIX.length).equals(ED25519_SPKI_PREFIX)
  ) {
    fail('derived public key is not an Ed25519 SPKI key; refusing to derive the pinned public key.');
  }
  return der.subarray(der.length - 32).toString('hex');
}

function defaultPinPath() {
  return (
    process.env.LEANGET_FEED_PIN_PATH ||
    path.join(__dirname, '..', 'src', 'core', 'app_update.rs')
  );
}

// Parses the 32-byte pinned key out of the Rust source. The array must be present exactly
// once and hold 32 `0xNN` bytes; anything else is a broken pin, not a signature failure.
function parsePinnedPublicKey(source) {
  const matches = [...source.matchAll(PIN_PATTERN)];
  if (matches.length !== 1) {
    throw new Error(
      `expected exactly one FEED_SIGNING_PUBLIC_KEY: [u8; 32] definition, found ${matches.length}`
    );
  }
  const tokens = matches[0][1]
    .split(',')
    .map((token) => token.trim())
    .filter((token) => token.length > 0);
  if (tokens.length !== 32) {
    throw new Error(`FEED_SIGNING_PUBLIC_KEY must hold 32 bytes, found ${tokens.length}`);
  }
  const bytes = tokens.map((token) => {
    if (!/^0x[0-9a-fA-F]{2}$/.test(token)) {
      throw new Error(`FEED_SIGNING_PUBLIC_KEY byte is not 0xNN: '${token}'`);
    }
    return parseInt(token.slice(2), 16);
  });
  return Buffer.from(bytes);
}

function publicKeyFromRaw(rawKey) {
  if (!Buffer.isBuffer(rawKey) || rawKey.length !== 32) {
    throw new Error('raw Ed25519 public key must be a 32-byte buffer');
  }
  return crypto.createPublicKey({
    key: Buffer.concat([ED25519_SPKI_PREFIX, rawKey]),
    format: 'der',
    type: 'spki',
  });
}

// Returns true only when `signature` is a valid Ed25519 signature of `feed` under the raw
// 32-byte public key. Malformed signatures/keys return false instead of throwing.
function verifyFeedSignature(feed, signature, rawKey) {
  if (!Buffer.isBuffer(signature) || signature.length !== 64) return false;
  let key;
  try {
    key = publicKeyFromRaw(rawKey);
  } catch {
    return false;
  }
  try {
    return crypto.verify(null, feed, key, signature);
  } catch {
    return false;
  }
}

// Reads the feed, the 128-hex signature file and the pinned key; returns a reason string on
// failure so callers (CLI and the PowerShell gate) can print it without re-implementing checks.
function verifyFeedFile(feedPath, sigPath, pinPath) {
  if (!fs.existsSync(feedPath)) return `feed file not found: ${feedPath}`;
  if (!fs.existsSync(sigPath)) return `signature file not found: ${sigPath}`;
  const sigText = fs.readFileSync(sigPath, 'utf8').trim();
  if (!/^[0-9a-fA-F]{128}$/.test(sigText)) {
    return `signature is not 128 hex characters: ${sigPath}`;
  }
  const sourcePath = pinPath || defaultPinPath();
  if (!fs.existsSync(sourcePath)) return `pinned key source not found: ${sourcePath}`;
  const rawKey = parsePinnedPublicKey(fs.readFileSync(sourcePath, 'utf8'));
  const feed = fs.readFileSync(feedPath);
  const signature = Buffer.from(sigText, 'hex');
  if (!verifyFeedSignature(feed, signature, rawKey)) {
    return `signature does not match the pinned FEED_SIGNING_PUBLIC_KEY (${sourcePath})`;
  }
  return null;
}

function verify(feedPath, sigPath) {
  let reason;
  try {
    reason = verifyFeedFile(feedPath, sigPath);
  } catch (err) {
    fail(err.message);
  }
  if (reason) fail(reason);
  console.log(`sign-release-feed: signature verified against the pinned key: ${sigPath}`);
}

function loadPrivateKey() {
  const fromEnv = process.env.LEANGET_FEED_SIGNING_KEY;
  if (fromEnv && fromEnv.trim()) {
    let key;
    try {
      key = crypto.createPrivateKey(fromEnv);
    } catch {
      // Generic message on purpose: raw OpenSSL errors leak parser internals
      // and never tell the operator anything actionable beyond "fix the key".
      fail('LEANGET_FEED_SIGNING_KEY is not a valid PEM private key; replace the secret with an Ed25519 PEM key (node packaging/sign-release-feed.js --generate <path>).');
    }
    return assertEd25519PrivateKey(key);
  }
  const keyPath = process.env.LEANGET_FEED_SIGNING_KEY_PATH || defaultKeyPath();
  if (!fs.existsSync(keyPath)) {
    fail(`signing key not found at ${keyPath}. Generate one with: node packaging/sign-release-feed.js --generate "${keyPath}" and pin the printed public key in src/core/app_update.rs.`);
  }
  let key;
  try {
    key = crypto.createPrivateKey(fs.readFileSync(keyPath));
  } catch {
    fail(`signing key at ${keyPath} is not a valid PEM private key; regenerate it with: node packaging/sign-release-feed.js --generate "${keyPath}" and pin the printed public key in src/core/app_update.rs.`);
  }
  return assertEd25519PrivateKey(key);
}

function generate(outPath) {
  if (fs.existsSync(outPath)) {
    fail(`refusing to overwrite existing key file: ${outPath}`);
  }
  const { privateKey } = crypto.generateKeyPairSync('ed25519');
  const pem = privateKey.export({ type: 'pkcs8', format: 'pem' });
  fs.mkdirSync(path.dirname(outPath), { recursive: true });
  fs.writeFileSync(outPath, pem, { mode: 0o600 });
  console.log(`sign-release-feed: private key written to ${outPath}`);
  console.log('sign-release-feed: back this file up offline and never commit it.');
  console.log(`sign-release-feed: pinned public key (hex): ${publicKeyHex(privateKey)}`);
  console.log('sign-release-feed: paste that hex into FEED_SIGNING_PUBLIC_KEY in src/core/app_update.rs.');
}

function sign(feedPath, outPath) {
  if (!fs.existsSync(feedPath)) {
    fail(`feed file not found: ${feedPath}`);
  }
  const key = loadPrivateKey();
  const feed = fs.readFileSync(feedPath);
  const signature = crypto.sign(null, feed, key);
  // Self-check with the derived public key before anything is published.
  if (!crypto.verify(null, feed, crypto.createPublicKey(key), signature)) {
    fail('self-verification of the new signature failed; refusing to write it');
  }
  fs.writeFileSync(outPath, `${signature.toString('hex')}\n`);
  console.log(`sign-release-feed: signed ${feedPath} -> ${outPath}`);
  console.log(`sign-release-feed: public key (hex): ${publicKeyHex(key)}`);
}

const USAGE =
  'node packaging/sign-release-feed.js <feed.json> <out.sig> | --generate <privateKeyOut> | --verify <feed.json> <feed.sig>';

if (require.main === module) {
  const args = process.argv.slice(2);
  if (args[0] === '--generate') {
    if (args.length !== 2) fail(`usage: ${USAGE}`);
    generate(path.resolve(args[1]));
  } else if (args[0] === '--verify') {
    if (args.length !== 3) fail(`usage: ${USAGE}`);
    verify(path.resolve(args[1]), path.resolve(args[2]));
  } else if (args.length === 2) {
    sign(path.resolve(args[0]), path.resolve(args[1]));
  } else {
    fail(`usage: ${USAGE}`);
  }
}

module.exports = {
  parsePinnedPublicKey,
  publicKeyFromRaw,
  verifyFeedSignature,
  verifyFeedFile,
};

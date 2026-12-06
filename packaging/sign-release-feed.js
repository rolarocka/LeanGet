#!/usr/bin/env node
// Signs the Velopack update feed ('releases.win.json') with an offline-held Ed25519 key
// (external review LG-002): installed clients verify 'releases.win.json.sig' against a
// public key pinned in src/core/app_update.rs before they trust the feed, so a GitHub
// account compromise alone no longer yields code execution on clients.
//
// Usage:
//   node packaging/sign-release-feed.js <feed.json> <out.sig>
//   node packaging/sign-release-feed.js --generate <privateKeyOut>
//
// Key lookup (sign mode): $LEANGET_FEED_SIGNING_KEY (PEM text, CI secret), else
// $LEANGET_FEED_SIGNING_KEY_PATH, else %LOCALAPPDATA%\LeanGet\signing\releases-win-ed25519.pem.
// The private key must never be committed; back it up offline (password manager /
// encrypted media). Rotating the key means shipping a new pinned public key.
'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');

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

function publicKeyHex(privateKey) {
  const der = crypto.createPublicKey(privateKey).export({ type: 'spki', format: 'der' });
  // The raw 32-byte Ed25519 public key is the last 32 bytes of the SPKI DER form.
  return Buffer.from(der).subarray(der.length - 32).toString('hex');
}

function loadPrivateKey() {
  const fromEnv = process.env.LEANGET_FEED_SIGNING_KEY;
  if (fromEnv && fromEnv.trim()) {
    try {
      return crypto.createPrivateKey(fromEnv);
    } catch (err) {
      fail(`LEANGET_FEED_SIGNING_KEY is not a valid PEM private key: ${err.message}`);
    }
  }
  const keyPath = process.env.LEANGET_FEED_SIGNING_KEY_PATH || defaultKeyPath();
  if (!fs.existsSync(keyPath)) {
    fail(`signing key not found at ${keyPath}. Generate one with: node packaging/sign-release-feed.js --generate "${keyPath}" and pin the printed public key in src/core/app_update.rs.`);
  }
  return crypto.createPrivateKey(fs.readFileSync(keyPath));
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

const args = process.argv.slice(2);
if (args[0] === '--generate') {
  if (args.length !== 2) fail('usage: node packaging/sign-release-feed.js --generate <privateKeyOut>');
  generate(path.resolve(args[1]));
} else if (args.length === 2) {
  sign(path.resolve(args[0]), path.resolve(args[1]));
} else {
  fail('usage: node packaging/sign-release-feed.js <feed.json> <out.sig> | node packaging/sign-release-feed.js --generate <privateKeyOut>');
}

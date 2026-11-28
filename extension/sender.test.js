"use strict";

// Node test for the background message-sender check. Run: node extension/sender.test.js
const assert = require("node:assert");
const { isExtensionPage } = require("./sender.js");

const id = "dkkgnfiiopeaacamdenhhjpgglpgohfc";
const base = `chrome-extension://${id}/`;

// Valid use: the popup (an extension page, no tab) is accepted.
assert.strictEqual(isExtensionPage({ id, url: `${base}popup.html` }, id, base), true);

// Security regression: a content script inside a web page is rejected, even with our id.
assert.strictEqual(
  isExtensionPage({ id, url: "https://evil.example/", tab: { id: 7 } }, id, base),
  false
);
// Another extension, a missing sender and a foreign URL are rejected.
assert.strictEqual(isExtensionPage({ id: "other", url: `${base}popup.html` }, id, base), false);
assert.strictEqual(isExtensionPage(undefined, id, base), false);
assert.strictEqual(isExtensionPage({ id, url: "https://evil.example/" }, id, base), false);

console.log("sender.test.js: ok");

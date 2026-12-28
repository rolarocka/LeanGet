"use strict";

// Node test for the background message-sender check. Run: node extension/sender.test.js
const assert = require("node:assert");
const { isExtensionPage, isOwnExtensionSender } = require("./sender.js");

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

// Own-extension sender (content script: has a tab and a page URL): accepted for the messages
// a content script legitimately sends, unlike the popup-only check above. Other extensions
// and missing senders are refused.
assert.strictEqual(
  isOwnExtensionSender({ id, tab: { id: 7 }, url: "https://example.com/" }, id),
  true
);
assert.strictEqual(
  isOwnExtensionSender({ id: "other", tab: { id: 7 }, url: "https://example.com/" }, id),
  false
);
assert.strictEqual(isOwnExtensionSender(undefined, id), false);
assert.strictEqual(isOwnExtensionSender({ tab: { id: 7 } }, id), false);

// Only popup.html itself: other extension pages and lookalike paths refuse.
assert.strictEqual(isExtensionPage({ id, url: `${base}popup.html?x=1` }, id, base), true);
assert.strictEqual(isExtensionPage({ id, url: `${base}options.html` }, id, base), false);
assert.strictEqual(isExtensionPage({ id, url: `${base}popup.html.evil` }, id, base), false);
assert.strictEqual(isExtensionPage({ id, url: `${base}popup.html/extra` }, id, base), false);
assert.strictEqual(isExtensionPage({ id, url: `${base}sub/popup.html` }, id, base), false);

console.log("sender.test.js: ok");

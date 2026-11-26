"use strict";

// Node test for the Batch Grabber size splitter. Run: node extension/batch.test.js
const assert = require("node:assert");
const { splitBatchBySize, BATCH_BUDGET_BYTES } = require("./batch.js");

const NATIVE_CAP_BYTES = 256 * 1024;
const cookie = "session=" + "a".repeat(2000);
const items = Array.from({ length: 200 }, (_, i) => ({
  url: `https://example.com/file-${i}.bin`,
  filename: `file-${i}.bin`,
  referrer: "https://example.com/downloads",
  user_agent: "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/120.0.0.0",
  cookies: cookie,
}));

const batches = splitBatchBySize(items, BATCH_BUDGET_BYTES);
assert.ok(batches.length > 1, "a large authenticated batch must be split");
assert.strictEqual(
  batches.reduce((count, batch) => count + batch.length, 0),
  items.length,
  "splitting must not drop or duplicate items"
);

for (const batch of batches) {
  const bytes = Buffer.byteLength(
    JSON.stringify({ cmd: "add_batch", items: batch }),
    "utf8"
  );
  assert.ok(
    bytes <= NATIVE_CAP_BYTES,
    `serialized add_batch is ${bytes} bytes, above the ${NATIVE_CAP_BYTES}-byte cap`
  );
}

const small = splitBatchBySize(items.slice(0, 3), BATCH_BUDGET_BYTES);
assert.strictEqual(small.length, 1, "small batches stay in one message");

console.log(
  `batch split test PASS: ${items.length} items -> ${batches.length} messages, all <= ${NATIVE_CAP_BYTES} bytes`
);

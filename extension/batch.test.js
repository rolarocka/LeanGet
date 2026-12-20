"use strict";

// Node test for the Batch Grabber size splitter. Run: node extension/batch.test.js
const assert = require("node:assert");
const { splitBatchBySize, sendBatches, BATCH_BUDGET_BYTES } = require("./batch.js");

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

// A single item larger than the whole budget is skipped+reported, not sent
// into a batch the native side must reject forever.
const oversize = { url: "https://example.com/huge.bin", cookies: "s=" + "a".repeat(200 * 1024) };
const withHuge = splitBatchBySize([items[0], oversize, items[1]], BATCH_BUDGET_BYTES);
assert.strictEqual(
  withHuge.reduce((count, batch) => count + batch.length, 0),
  2,
  "oversize item must be skipped, the rest kept"
);
assert.deepStrictEqual(withHuge.skippedUrls, ["https://example.com/huge.bin"]);

// A failing middle batch: the others are still sent and exactly their URLs count as queued.
(async () => {
  const parts = [[{ url: "https://a/1" }, { url: "https://a/2" }], [{ url: "https://a/3" }], [{ url: "https://a/4" }]];
  let calls = 0;
  const partial = await sendBatches(parts, async () =>
    ++calls === 2 ? { ok: false, error: "pipe busy" } : { ok: true }
  );
  assert.strictEqual(calls, 3);
  assert.deepStrictEqual(partial, {
    ok: false,
    error: "pipe busy",
    accepted: 3,
    queuedUrls: ["https://a/1", "https://a/2", "https://a/4"],
  });
  const all = await sendBatches(parts, async () => ({ ok: true }));
  assert.deepStrictEqual([all.ok, all.error, all.accepted], [true, null, 4]);
  const none = await sendBatches(parts, async () => undefined);
  assert.deepStrictEqual([none.ok, none.error, none.accepted], [false, "LeanGet rejected the batch", 0]);
  const skippedParts = [[{ url: "https://a/1" }]];
  skippedParts.skippedUrls = ["https://a/huge"];
  const skippedResult = await sendBatches(skippedParts, async () => ({ ok: true }));
  assert.strictEqual(skippedResult.ok, false);
  assert.ok(skippedResult.error.includes("were skipped"), skippedResult.error);
  assert.strictEqual(skippedResult.accepted, 1);
  // Partial acceptance inside a single batch must not claim all URLs were queued.
  const serverPartial = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }, { url: "https://a/3" }]],
    async () => ({
      ok: false,
      added: 2,
      failed: 1,
      error: "queued 2 of 3 downloads (1 failed: bad url)",
    })
  );
  assert.deepStrictEqual(serverPartial, {
    ok: false,
    error: "queued 2 of 3 downloads (1 failed: bad url)",
    accepted: 2,
    queuedUrls: [],
  });
  // Even if an older/misbehaving reply sets ok:true with failed>0, treat it as a failure.
  const okWithFailed = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }]],
    async () => ({ ok: true, added: 1, failed: 1 })
  );
  assert.deepStrictEqual(okWithFailed, {
    ok: false,
    error: "1 item(s) could not be queued",
    accepted: 1,
    queuedUrls: [],
  });
  console.log("batch send test PASS");
})().catch((err) => {
  console.error(err);
  process.exit(1);
});

console.log(
  `batch split test PASS: ${items.length} items -> ${batches.length} messages, all <= ${NATIVE_CAP_BYTES} bytes`
);

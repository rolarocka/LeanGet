"use strict";

// Node test for the Batch Grabber size splitter. Run: node extension/batch.test.js
const assert = require("node:assert");
const { splitBatchBySize, sendBatches, BATCH_BUDGET_BYTES, MAX_BATCH_ITEMS } = require("./batch.js");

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

// LG-R19-003: the per-batch count cap lives inside the splitter, so even tiny
// items can never produce a batch over MAX_BATCH_ITEMS (200).
{
  assert.strictEqual(MAX_BATCH_ITEMS, 200);
  const tiny = Array.from({ length: 250 }, (_, i) => ({
    url: `https://example.com/tiny-${i}.bin`,
  }));
  const tinyBatches = splitBatchBySize(tiny, BATCH_BUDGET_BYTES);
  assert.ok(tinyBatches.length >= 2, "250 tiny items must split into >=2 batches");
  for (const batch of tinyBatches) {
    assert.ok(batch.length <= MAX_BATCH_ITEMS, `batch of ${batch.length} exceeds count cap`);
  }
  assert.strictEqual(
    tinyBatches.reduce((count, batch) => count + batch.length, 0),
    tiny.length,
    "count-cap splitting must not drop or duplicate items"
  );
}
// Multi-byte UTF-8 (LG-049): sizes are UTF-8 bytes, not JS string length. This item
// is ~90k code units (under the budget as characters) but ~180k UTF-8 bytes (over
// it), so byte-accurate splitting must skip it where char-counting would keep it.
const unicodeOversize = {
  url: "https://example.com/unicode.bin",
  cookies: "s=" + "é".repeat(90000),
};
assert.ok(
  JSON.stringify(unicodeOversize).length < BATCH_BUDGET_BYTES,
  "fixture must be under budget counted in code units"
);
assert.ok(
  Buffer.byteLength(JSON.stringify(unicodeOversize), "utf8") > BATCH_BUDGET_BYTES,
  "fixture must be over budget counted in UTF-8 bytes"
);
const unicodeSplit = splitBatchBySize([unicodeOversize], BATCH_BUDGET_BYTES);
assert.strictEqual(unicodeSplit.length, 0, "oversize-by-bytes item must not be sent");
assert.deepStrictEqual(unicodeSplit.skippedUrls, ["https://example.com/unicode.bin"]);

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
        alreadyQueuedCount: 0,
    queuedUrls: ["https://a/1", "https://a/2", "https://a/4"],
  });
  const all = await sendBatches(parts, async () => ({ ok: true }));
  assert.deepStrictEqual([all.ok, all.error, all.accepted], [true, null, 4]);
  const none = await sendBatches(parts, async () => undefined);
  // A malformed (missing) reply is ambiguous: every URL is reported as
  // possibly queued so a retry cannot duplicate a batch that may have landed.
  assert.strictEqual(none.ok, false);
  assert.ok(none.error.includes("malformed"), none.error);
  assert.strictEqual(none.accepted, 0);
  assert.strictEqual(none.ambiguous, true);
  assert.deepStrictEqual(none.queuedUrls, ["https://a/1", "https://a/2", "https://a/3", "https://a/4"]);
  const skippedParts = [[{ url: "https://a/1" }]];
  skippedParts.skippedUrls = ["https://a/huge"];
  const skippedResult = await sendBatches(skippedParts, async () => ({ ok: true }));
  assert.strictEqual(skippedResult.ok, false);
  assert.ok(skippedResult.error.includes("were skipped"), skippedResult.error);
  assert.strictEqual(skippedResult.accepted, 1);
  // Partial acceptance inside a single batch: a host that lists its queued
  // URLs must surface exactly those, so a retry never re-sends them.
  const serverPartial = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }, { url: "https://a/3" }]],
    async () => ({
      ok: false,
      added: 2,
      failed: 1,
      queuedUrls: ["https://a/1", "https://a/2"],
      error: "queued 2 of 3 downloads (1 failed: bad url)",
    })
  );
  assert.deepStrictEqual(serverPartial, {
    ok: false,
    error: "queued 2 of 3 downloads (1 failed: bad url)",
    accepted: 2,
        alreadyQueuedCount: 0,
    queuedUrls: ["https://a/1", "https://a/2"],
  });
  assert.strictEqual(serverPartial.accepted, serverPartial.queuedUrls.length);
  // Even if an older/misbehaving reply sets ok:true with failed>0, treat it as a failure.
  const okWithFailed = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }]],
    async () => ({ ok: true, added: 1, failed: 1, queuedUrls: ["https://a/1"] })
  );
  assert.deepStrictEqual(okWithFailed, {
    ok: false,
    error: "1 item(s) could not be queued",
    accepted: 1,
        alreadyQueuedCount: 0,
    queuedUrls: ["https://a/1"],
  });
  assert.strictEqual(okWithFailed.accepted, okWithFailed.queuedUrls.length);
  // Old-host fallback: counts only, no queued-URL list — the landed URLs
  // cannot be named, so the batch is ambiguous and every URL is reported
  // possibly-queued (a retry must not duplicate the landed share).
  const oldHostPartial = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }, { url: "https://a/3" }]],
    async () => ({
      ok: false,
      added: 2,
      failed: 1,
      error: "queued 2 of 3 downloads (1 failed: bad url)",
    })
  );
  assert.deepStrictEqual(oldHostPartial, {
    ok: false,
    error: "queued 2 of 3 downloads (1 failed: bad url)",
    accepted: 2,
        alreadyQueuedCount: 0,
    queuedUrls: ["https://a/1", "https://a/2", "https://a/3"],
    ambiguous: true,
  });
  // The snake_case wire spelling is accepted too.
  const snakePartial = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }]],
    async () => ({ ok: false, added: 1, failed: 1, queued_urls: ["https://a/2"] })
  );
  assert.deepStrictEqual(snakePartial.queuedUrls, ["https://a/2"]);
  assert.strictEqual(snakePartial.accepted, 1);
  // Full success with a list: exactly the listed URLs, accepted matches.
  const fullWithList = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }]],
    async () => ({ ok: true, added: 2, failed: 0, queuedUrls: ["https://a/1", "https://a/2"] })
  );
  assert.deepStrictEqual(fullWithList, {
    ok: true,
    error: null,
    accepted: 2,
        alreadyQueuedCount: 0,
    queuedUrls: ["https://a/1", "https://a/2"],
  });
  // Hostile list: a foreign URL and an over-count duplicate are dropped by
  // the occurrence-consistent intersection. added corroborates the filtered
  // length (1), so the list path survives with only the real batch URL.
  const hostile = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }]],
    async () => ({
      ok: false,
      added: 1,
      failed: 1,
      queuedUrls: ["https://evil/x", "https://a/1", "https://a/1"],
    })
  );
  assert.deepStrictEqual(hostile, {
    ok: false,
    error: "1 item(s) could not be queued",
    accepted: 1,
        alreadyQueuedCount: 0,
    queuedUrls: ["https://a/1"],
  });
  assert.strictEqual(hostile.accepted, hostile.queuedUrls.length);
  // Occurrence-consistency is a multiset, not a set: a URL sent twice in the
  // batch may legitimately be listed twice (a third listing is dropped).
  const duplicateBatch = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/1" }]],
    async () => ({
      ok: false,
      added: 2,
      failed: 0,
      queuedUrls: ["https://a/1", "https://a/1", "https://a/1"],
    })
  );
  assert.deepStrictEqual(duplicateBatch.queuedUrls, ["https://a/1", "https://a/1"]);
  assert.strictEqual(duplicateBatch.accepted, 2);
  // Count/list mismatch: distrust the list; the landed share cannot be
  // named, so the batch is ambiguous and all URLs stay deselected.
  const mismatch = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }, { url: "https://a/3" }]],
    async () => ({
      ok: false,
      added: 1,
      failed: 2,
      queuedUrls: ["https://a/1", "https://a/2", "https://a/3"],
      error: "queued 1 of 3 downloads (2 failed)",
    })
  );
  assert.deepStrictEqual(mismatch, {
    ok: false,
    error: "queued 1 of 3 downloads (2 failed)",
    accepted: 1,
        alreadyQueuedCount: 0,
    queuedUrls: ["https://a/1", "https://a/2", "https://a/3"],
    ambiguous: true,
  });
  // LG-R15-006: newer host splits added (created) from already_queued_count
  // (deduped). accepted stays the confirmed-queued total and queuedUrls
  // still names every landed URL, but the dedup share is reported apart.
  const dedupedBatch = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }, { url: "https://a/3" }]],
    async () => ({
      ok: true,
      added: 1,
      already_queued_count: 2,
      failed: 0,
      queuedUrls: ["https://a/1", "https://a/2", "https://a/3"],
    })
  );
  assert.deepStrictEqual(dedupedBatch, {
    ok: true,
    error: null,
    accepted: 3,
    alreadyQueuedCount: 2,
    queuedUrls: ["https://a/1", "https://a/2", "https://a/3"],
  });
  // Counts-only dedup reply (no URL list): accepted is added+already, and an
  // all-duplicates batch is still a full success.
  const dedupOnly = await sendBatches(
    [[{ url: "https://a/1" }]],
    async () => ({ ok: true, added: 0, alreadyQueuedCount: 1, failed: 0 })
  );
  assert.strictEqual(dedupOnly.ok, true);
  assert.strictEqual(dedupOnly.accepted, 1);
  assert.strictEqual(dedupOnly.alreadyQueuedCount, 1);
  // Ambiguous timeout: nothing is confirmed, everything is possibly queued.
  const timedOut = await sendBatches(
    [[{ url: "https://a/1" }, { url: "https://a/2" }]],
    async () => ({ ok: false, ambiguous: true, exchangeTimeout: true, error: "Timed out waiting for LeanGet" })
  );
  assert.strictEqual(timedOut.ambiguous, true);
  assert.strictEqual(timedOut.accepted, 0);
  assert.deepStrictEqual(timedOut.queuedUrls, ["https://a/1", "https://a/2"]);
  // Malformed counts (negative, fractional, over-total, unaccounted) are
  // never trusted as a clean partial.
  for (const bad of [
    { ok: false, added: -1, failed: 1 },
    { ok: false, added: 1.5, failed: 1 },
    { ok: false, added: 3, failed: 0 },
    { ok: false, added: 1, failed: 0 },
    { ok: "yes", added: 2, failed: 0 },
    { ok: false, added: 1, failed: 1, queuedUrls: "https://a/1" },
    { ok: false, added: 1, already_queued_count: 2, failed: 0 },
  ]) {
    const result = await sendBatches(
      [[{ url: "https://a/1" }, { url: "https://a/2" }]],
      async () => bad
    );
    assert.strictEqual(result.ok, false, JSON.stringify(bad));
    assert.strictEqual(result.ambiguous, true, JSON.stringify(bad));
    assert.deepStrictEqual(result.queuedUrls, ["https://a/1", "https://a/2"], JSON.stringify(bad));
  }
  // A throwing send is ambiguous too (dispatch state unknown).
  const threw = await sendBatches([[{ url: "https://a/1" }]], async () => {
    throw new Error("pipe exploded");
  });
  assert.strictEqual(threw.ambiguous, true);
  assert.deepStrictEqual(threw.queuedUrls, ["https://a/1"]);
  console.log("batch send test PASS");
})().catch((err) => {
  console.error(err);
  process.exit(1);
});

console.log(
  `batch split test PASS: ${items.length} items -> ${batches.length} messages, all <= ${NATIVE_CAP_BYTES} bytes`
);

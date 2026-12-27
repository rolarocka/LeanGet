// Batch splitting shared by the MV3 service worker and the Node unit test.
(function (root) {
  "use strict";

  // Native messages and the LeanGet pipe both cap at 256 KiB. Cookie headers repeat per item,
  // so keep each add_batch well below that cap and split larger grabs into sequential messages.
  const MAX_BATCH_ITEMS = 200;
  const BATCH_BUDGET_BYTES = 160 * 1024;
  const encoder = new TextEncoder();

  function splitBatchBySize(items, budgetBytes) {
    const batches = [];
    const skippedUrls = [];
    let batch = [];
    let batchBytes = 0;
    for (const item of items) {
      const itemBytes = encoder.encode(JSON.stringify(item)).length + 1;
      if (itemBytes > budgetBytes) {
        // A single oversize item (e.g. huge cookie header) can never fit a
        // native message; skip+report it instead of failing every retry.
        skippedUrls.push(item.url);
        continue;
      }
      if (batch.length > 0 && batchBytes + itemBytes > budgetBytes) {
        batches.push(batch);
        batch = [];
        batchBytes = 0;
      }
      batch.push(item);
      batchBytes += itemBytes;
    }
    if (batch.length > 0) batches.push(batch);
    batches.skippedUrls = skippedUrls;
    return batches;
  }

  // Sends every batch, also after a failure, and reports which URLs LeanGet took, so a retry
  // does not queue them a second time.
  async function sendBatches(batches, send) {
    const queuedUrls = [];
    let accepted = 0;
    let error = null;
    for (const items of batches) {
      const resp = await send(items);
      const hasCounts =
        resp && typeof resp.added === "number" && Number.isFinite(resp.added);
      const failedCount =
        resp && typeof resp.failed === "number" && Number.isFinite(resp.failed)
          ? resp.failed
          : 0;
      // Newer hosts list exactly which URLs were queued (`queuedUrls` on the
      // wire; `queued_urls` accepted as well). The list is intersected with
      // this batch's URLs occurrence-consistently: a URL survives only while
      // an unconsumed occurrence of it remains in `items`, so foreign URLs
      // and duplicates beyond the batch count are dropped. If a count is
      // present and disagrees with the filtered list length, the list is
      // distrusted entirely (counts-only fallback below). Older hosts send
      // only counts, so a partial batch then cannot name its accepted URLs
      // and we fall back to the all-or-nothing behaviour.
      const providedRaw =
        resp && Array.isArray(resp.queuedUrls)
          ? resp.queuedUrls
          : resp && Array.isArray(resp.queued_urls)
            ? resp.queued_urls
            : null;
      let providedUrls = null;
      if (providedRaw !== null) {
        const remaining = new Map();
        for (const item of items) {
          remaining.set(item.url, (remaining.get(item.url) || 0) + 1);
        }
        const filtered = [];
        for (const url of providedRaw) {
          if (typeof url !== "string") continue;
          const left = remaining.get(url) || 0;
          if (left === 0) continue;
          remaining.set(url, left - 1);
          filtered.push(url);
        }
        if (!(hasCounts && resp.added !== filtered.length)) {
          providedUrls = filtered;
        }
      }
      if (
        resp &&
        resp.ok === true &&
        failedCount === 0 &&
        (providedUrls !== null
          ? providedUrls.length >= items.length
          : !hasCounts || resp.added >= items.length)
      ) {
        if (providedUrls !== null) {
          for (const url of providedUrls) queuedUrls.push(url);
          accepted += providedUrls.length;
        } else {
          for (const item of items) queuedUrls.push(item.url);
          accepted += items.length;
        }
      } else {
        const addedInBatch =
          providedUrls !== null
            ? providedUrls.length
            : hasCounts
              ? Math.max(0, Math.min(items.length, resp.added))
              : 0;
        if (providedUrls !== null) {
          for (const url of providedUrls) queuedUrls.push(url);
        }
        accepted += addedInBatch;
        if (error === null) {
          const missing = Math.max(failedCount, items.length - addedInBatch);
          error =
            (resp && resp.error) ||
            (addedInBatch > 0 && missing > 0
              ? `${missing} item(s) could not be queued`
              : "LeanGet rejected the batch");
        }
      }
    }
    if (error === null && batches.skippedUrls && batches.skippedUrls.length > 0) {
      error = `${batches.skippedUrls.length} item(s) exceed LeanGet's message size limit and were skipped`;
    }
    return { ok: error === null, error, accepted, queuedUrls };
  }

  const api = { MAX_BATCH_ITEMS, BATCH_BUDGET_BYTES, splitBatchBySize, sendBatches };
  root.LeanGetBatch = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

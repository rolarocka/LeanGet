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
      if (
        batch.length > 0 &&
        (batch.length >= MAX_BATCH_ITEMS || batchBytes + itemBytes > budgetBytes)
      ) {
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
  // does not queue them a second time. A reply that cannot name exactly what landed
  // (ambiguous timeout, malformed counts/list, counts-only partial) marks the whole
  // batch as possibly queued: the popup deselects those URLs instead of re-sending
  // them into duplicates, and `ambiguous` says why they were not confirmed.
  async function sendBatches(batches, send) {
    const queuedUrls = [];
    let accepted = 0;
    let alreadyQueuedCount = 0;
    let ambiguous = false;
    let error = null;
    const validCount = (value, max) =>
      value === undefined ||
      (typeof value === "number" && Number.isInteger(value) && value >= 0 && value <= max);
    for (const items of batches) {
      let resp;
      try {
        resp = await send(items);
      } catch (err) {
        resp = {
          ok: false,
          ambiguous: true,
          error: err instanceof Error ? err.message : String(err),
        };
      }
      const plainObject =
        !!resp && typeof resp === "object" && !Array.isArray(resp);
      const respError =
        plainObject && typeof resp.error === "string" && resp.error !== ""
          ? resp.error.slice(0, 200)
          : null;
      const markAmbiguous = (message) => {
        ambiguous = true;
        for (const item of items) queuedUrls.push(item.url);
        if (error === null) error = message;
      };
      if (!plainObject || typeof resp.ok !== "boolean") {
        markAmbiguous(
          "LeanGet sent a malformed batch reply; check LeanGet before retrying (these links were not re-selected, to avoid duplicates)"
        );
        continue;
      }
      if (resp.ambiguous === true || resp.exchangeTimeout === true) {
        markAmbiguous(
          respError ||
            "Timed out waiting for LeanGet; check LeanGet before retrying (these links were not re-selected, to avoid duplicates)"
        );
        continue;
      }
      const alreadyRaw =
        resp.already_queued_count !== undefined
          ? resp.already_queued_count
          : resp.alreadyQueuedCount;
      const countsValid =
        validCount(resp.added, items.length) &&
        validCount(resp.failed, items.length) &&
        validCount(alreadyRaw, items.length) &&
        (resp.added === undefined ||
          (resp.added + (alreadyRaw || 0) + (resp.failed || 0) <= items.length &&
            // A counts reply must account for every item; a shortfall means
            // some items' fate is unknown (ambiguous), not silently failed.
            (resp.failed === undefined ||
              resp.added + (alreadyRaw || 0) + resp.failed === items.length)));
      const providedRaw =
        resp.queuedUrls !== undefined ? resp.queuedUrls : resp.queued_urls;
      const listValid =
        providedRaw === undefined ||
        (Array.isArray(providedRaw) &&
          providedRaw.length <= items.length * 4 + 16 &&
          providedRaw.every((url) => typeof url === "string" && url.length <= 32768));
      if (!countsValid || !listValid) {
        markAmbiguous(
          "LeanGet sent inconsistent batch counts; check LeanGet before retrying (these links were not re-selected, to avoid duplicates)"
        );
        continue;
      }
      const hasCounts = resp.added !== undefined;
      const respAlreadyQueued = alreadyRaw || 0;
      const confirmedTotal = hasCounts ? resp.added + respAlreadyQueued : respAlreadyQueued;
      const failedCount = resp.failed || 0;
      let providedUrls = null;
      if (providedRaw !== undefined) {
        const remaining = new Map();
        for (const item of items) {
          remaining.set(item.url, (remaining.get(item.url) || 0) + 1);
        }
        const filtered = [];
        for (const url of providedRaw) {
          const left = remaining.get(url) || 0;
          if (left === 0) continue;
          remaining.set(url, left - 1);
          filtered.push(url);
        }
        // The list is trustworthy only when it agrees with the counts (or
        // there are no counts to contradict it).
        if (!hasCounts || confirmedTotal === filtered.length) {
          providedUrls = filtered;
        }
      }
      const fullSuccess =
        resp.ok === true &&
        failedCount === 0 &&
        (providedUrls !== null
          ? providedUrls.length >= items.length
          : !hasCounts || confirmedTotal >= items.length);
      if (fullSuccess) {
        if (providedUrls !== null) {
          for (const url of providedUrls) queuedUrls.push(url);
          accepted += providedUrls.length;
        } else {
          for (const item of items) queuedUrls.push(item.url);
          accepted += items.length;
        }
        alreadyQueuedCount += Math.min(respAlreadyQueued, items.length);
        continue;
      }
      if (providedUrls !== null) {
        for (const url of providedUrls) queuedUrls.push(url);
        accepted += providedUrls.length;
        alreadyQueuedCount += Math.min(respAlreadyQueued, providedUrls.length);
        if (error === null) {
          const missing = Math.max(failedCount, items.length - providedUrls.length);
          error =
            respError ||
            (missing > 0
              ? `${missing} item(s) could not be queued`
              : "LeanGet rejected the batch");
        }
        continue;
      }
      if (hasCounts && confirmedTotal > 0) {
        // Counts-only partial (old host) or a list that contradicts the
        // counts: some items landed but cannot be named. Report the count,
        // mark every URL possibly-queued so a retry cannot duplicate the
        // landed share, and say so instead of pretending a clean partial.
        accepted += confirmedTotal;
        alreadyQueuedCount += Math.min(respAlreadyQueued, confirmedTotal);
        markAmbiguous(
          respError ||
            `${confirmedTotal} of ${items.length} item(s) were queued, but LeanGet did not name them; check LeanGet before retrying (these links were not re-selected, to avoid duplicates)`
        );
        continue;
      }
      // Definitive rejection with nothing queued (host/app error, no counts
      // claiming a landing): the whole batch stays selected for a retry.
      if (error === null) error = respError || "LeanGet rejected the batch";
    }
    if (error === null && batches.skippedUrls && batches.skippedUrls.length > 0) {
      error = `${batches.skippedUrls.length} item(s) exceed LeanGet's message size limit and were skipped`;
    }
    return {
      ok: error === null,
      error,
      accepted,
      alreadyQueuedCount,
      queuedUrls,
      ...(ambiguous ? { ambiguous: true } : {}),
    };
  }

  const api = { MAX_BATCH_ITEMS, BATCH_BUDGET_BYTES, splitBatchBySize, sendBatches };
  root.LeanGetBatch = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

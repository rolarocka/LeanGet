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
    let batch = [];
    let batchBytes = 0;
    for (const item of items) {
      const itemBytes = encoder.encode(JSON.stringify(item)).length + 1;
      if (batch.length > 0 && batchBytes + itemBytes > budgetBytes) {
        batches.push(batch);
        batch = [];
        batchBytes = 0;
      }
      batch.push(item);
      batchBytes += itemBytes;
    }
    if (batch.length > 0) batches.push(batch);
    return batches;
  }

  // Sends every batch, also after a failure, and reports which URLs LeanGet took, so a retry
  // does not queue them a second time.
  async function sendBatches(batches, send) {
    const queuedUrls = [];
    let error = null;
    for (const items of batches) {
      const resp = await send(items);
      if (resp && resp.ok === true) {
        for (const item of items) queuedUrls.push(item.url);
      } else if (error === null) {
        error = (resp && resp.error) || "LeanGet rejected the batch";
      }
    }
    return { ok: error === null, error, accepted: queuedUrls.length, queuedUrls };
  }

  const api = { MAX_BATCH_ITEMS, BATCH_BUDGET_BYTES, splitBatchBySize, sendBatches };
  root.LeanGetBatch = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

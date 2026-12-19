// Message router for the MV3 service worker. Dependencies are injected so the
// popup-only / own-extension-only trust gate can be unit-tested without Chrome.
(function (root) {
  "use strict";

  const BATCH_COOKIE_CONCURRENCY = 8;

  function createRouter(deps) {
    const {
      runtimeId,
      extensionBaseUrl,
      isHttpUrl,
      isLocalOrPrivateHost,
      senderApi,
      resolveCookieStoreId,
      gatherCookies,
      sendNative,
      flashBadge,
      setAltBypass,
      pingTimeoutMs,
      userAgent,
      now,
      batchApi,
    } = deps;

    return function onMessage(message, sender, sendResponse) {
      if (message && message.type === "alt_bypass") {
        // Only our own content script may open the bypass window; a page-dispatched synthetic
        // click or another extension must not skip the interception pipeline.
        if (!senderApi.isOwnExtensionSender(sender, runtimeId)) {
          return false;
        }
        const tabId = sender && sender.tab && typeof sender.tab.id === "number" ? sender.tab.id : -1;
        if (tabId >= 0 && isHttpUrl(message.url)) {
          setAltBypass({ tabId, url: message.url, until: now() + 3000 });
        }
        return false;
      }
      if (!senderApi.isExtensionPage(sender, runtimeId, extensionBaseUrl)) {
        return false;
      }
      if (message && message.type === "ping") {
        (async () => {
          const resp = await sendNative({ cmd: "ping" }, pingTimeoutMs);
          sendResponse(resp);
        })();
        return true;
      }
      if (message && message.type === "add_batch") {
        (async () => {
          const rawItems = Array.isArray(message.items)
            ? message.items.slice(0, batchApi.MAX_BATCH_ITEMS)
            : [];
          // Mirror eligibility.js (RB-35 / LG-005): a public page must not route
          // loopback/LAN targets through the native helper via Batch Link Grabber.
          const referrerIsLocal =
            typeof isLocalOrPrivateHost === "function" &&
            isLocalOrPrivateHost(message.referrer || "");
          const filteredEntries = [];
          for (const entry of rawItems) {
            if (!entry || !isHttpUrl(entry.url)) continue;
            if (
              typeof isLocalOrPrivateHost === "function" &&
              isLocalOrPrivateHost(entry.url) &&
              !referrerIsLocal
            ) {
              continue;
            }
            filteredEntries.push(entry);
          }
          if (filteredEntries.length === 0) {
            sendResponse({ ok: false, error: "No valid HTTP/HTTPS URLs selected" });
            return;
          }
          // Resolve the cookie store once per batch instead of repeating
          // `getAllCookieStores()` / `tabs.get()` for up to 200 items.
          const baseStoreCtx = {
            tabId: message.tabId,
            incognito: message.incognito,
          };
          const storeCtx =
            typeof resolveCookieStoreId === "function"
              ? {
                  ...baseStoreCtx,
                  hasResolvedStoreId: true,
                  storeId: await resolveCookieStoreId(baseStoreCtx),
                }
              : baseStoreCtx;
          const payloadItems = new Array(filteredEntries.length);
          for (let i = 0; i < filteredEntries.length; i += BATCH_COOKIE_CONCURRENCY) {
            const slice = filteredEntries.slice(i, i + BATCH_COOKIE_CONCURRENCY);
            const resolved = await Promise.all(
              slice.map(async (entry) => {
                const cookies = await gatherCookies(entry.url, storeCtx);
                return {
                  url: entry.url,
                  filename: entry.filename || null,
                  referrer: message.referrer || null,
                  user_agent: userAgent || null,
                  cookies,
                };
              })
            );
            for (let j = 0; j < resolved.length; j += 1) {
              payloadItems[i + j] = resolved[j];
            }
          }
          const result = await batchApi.sendBatches(
            batchApi.splitBatchBySize(payloadItems, batchApi.BATCH_BUDGET_BYTES),
            (items) => sendNative({ cmd: "add_batch", items })
          );
          if (result.ok) {
            await flashBadge("↓", "#0284c7");
          } else {
            await flashBadge("ERR", "#dc2626");
          }
          sendResponse({ ...result, count: payloadItems.length });
        })();
        return true;
      }
      return false;
    };
  }

  root.LeanGetRouter = { createRouter };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = { createRouter };
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

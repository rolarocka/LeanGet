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
      resetBadge,
      pingTimeoutMs,
      userAgent,
      now,
      batchApi,
      getTabUrl,
      clearDenyReason,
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
          // Chromium DownloadItem omits tabId, so also record the initiating
          // page URL and incognito flag for origin/profile binding fallback.
          const pageUrl = sender && typeof sender.url === "string" && sender.url !== "" ? sender.url : null;
          const incognito = Boolean(sender && sender.tab && sender.tab.incognito);
          setAltBypass({ tabId, url: message.url, pageUrl, incognito, until: now() + 3000 });
        }
        return false;
      }
      if (!senderApi.isExtensionPage(sender, runtimeId, extensionBaseUrl)) {
        return false;
      }
      if (message && message.type === "reset_badge") {
        // LG-R17-007: popup-only (extension-page gate above). The worker runs
        // the reset inside its serialized badge chain and answers only after
        // it landed, so the popup can tell a handled reset from a fallback.
        if (typeof resetBadge !== "function") return false;
        (async () => {
          try {
            await resetBadge();
            sendResponse({ ok: true });
          } catch (err) {
            sendResponse({
              ok: false,
              error: err instanceof Error ? err.message : String(err),
            });
          }
        })();
        return true;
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
          try {
            const allItems = Array.isArray(message.items) ? message.items : [];
            const rawItems = allItems.slice(0, batchApi.MAX_BATCH_ITEMS);
            // Items past the 200 cap are never attempted; report them so the popup can
            // say so instead of silently looking like a partial host failure.
            const droppedOverCap = Math.max(0, allItems.length - rawItems.length);
            // Mirror eligibility.js (RB-35 / LG-005): a public page must not route
            // loopback/LAN targets through the native helper via Batch Link Grabber.
            // Locality is derived from the LIVE tab URL (`getTabUrl` dep, backed by
            // `chrome.tabs.get` in the worker), never from the popup-supplied
            // `message.referrer`: any popup/content caller could otherwise claim a
            // private referrer to smuggle loopback/LAN targets onto a public page.
            // `message.referrer` is kept only as the payload's legacy referrer/log
            // field below. Lookup failure/throw (tab closed, no tabId, dep absent)
            // fails closed: treated as public, so private targets are dropped.
            let referrerIsLocal = false;
            if (
              typeof getTabUrl === "function" &&
              typeof isLocalOrPrivateHost === "function" &&
              typeof message.tabId === "number" &&
              message.tabId >= 0
            ) {
              try {
                const liveUrl = await getTabUrl(message.tabId);
                referrerIsLocal =
                  typeof liveUrl === "string" && liveUrl !== "" && isLocalOrPrivateHost(liveUrl);
              } catch {
                referrerIsLocal = false;
              }
            }
            const filteredEntries = [];
            let droppedLocal = 0;
            for (const entry of rawItems) {
              if (!entry || typeof entry.url !== "string" || entry.url.length > 32768 || !isHttpUrl(entry.url)) continue;
              if (
                typeof isLocalOrPrivateHost === "function" &&
                isLocalOrPrivateHost(entry.url) &&
                !referrerIsLocal
              ) {
                droppedLocal += 1;
                continue;
              }
              filteredEntries.push(entry);
            }
            if (filteredEntries.length === 0) {
              sendResponse({
                ok: false,
                error: "No valid HTTP/HTTPS URLs selected",
                droppedLocal,
                droppedOverCap,
              });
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
                    filename:
                      typeof entry.filename === "string" && entry.filename !== ""
                        ? Array.from(entry.filename).slice(0, 1024).join("")
                        : null,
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
            const batches = batchApi.splitBatchBySize(
              payloadItems,
              batchApi.BATCH_BUDGET_BYTES
            );
            // Honest denominator: items dropped as oversize by the splitter were never
            // attempted, so they must not inflate the popup's "accepted of total" count.
            const skippedCount =
              batches && Array.isArray(batches.skippedUrls) ? batches.skippedUrls.length : 0;
            const attemptedCount = Math.max(0, payloadItems.length - skippedCount);
            const result = await batchApi.sendBatches(batches, (items) =>
              sendNative({ cmd: "add_batch", items })
            );
            // `result.accepted` is the count LeanGet confirmed (HEAD batch semantics); a
            // partial batch still increments the badge counter by what landed, while the
            // error flash takes display precedence until the alarm restores the counter.
            const acceptedCount =
              typeof result.accepted === "number" && Number.isFinite(result.accepted)
                ? Math.max(0, Math.floor(result.accepted))
                : Array.isArray(result.queuedUrls)
                  ? result.queuedUrls.length
                  : result.ok
                    ? attemptedCount
                    : 0;
            // LG-R15-006: a batch that landed only as duplicates gets no
            // green new-download flash/counter bump — neutral badge instead.
            const alreadyQueuedCount =
              typeof result.alreadyQueuedCount === "number" && Number.isFinite(result.alreadyQueuedCount)
                ? Math.max(0, Math.floor(result.alreadyQueuedCount))
                : 0;
            // R15 P3: a mixed batch bumps the counter by newly queued items only —
            // deduped (already-queued) URLs were not fresh downloads. Older hosts
            // omit `alreadyQueuedCount`, which batch.js normalizes to 0 above.
            const freshCount = Math.max(0, acceptedCount - alreadyQueuedCount);
            // A fully successful batch supersedes the last recorded denial
            // (the worker's `clearDenyReason` dep clears the popup notice).
            if (result.ok && typeof clearDenyReason === "function") {
              await clearDenyReason();
            }
            if (result.ok && acceptedCount > 0 && alreadyQueuedCount >= acceptedCount) {
              await flashBadge("=", "#64748b", 0);
            } else if (result.ok) {
              await flashBadge("↓", "#16a34a", freshCount);
            } else {
              await flashBadge("ERR", "#dc2626", freshCount);
            }
            sendResponse({ ...result, count: attemptedCount, droppedLocal, droppedOverCap });
          } catch (err) {
            sendResponse({
              ok: false,
              error: err instanceof Error ? err.message : String(err),
            });
          }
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

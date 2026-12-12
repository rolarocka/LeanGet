importScripts("batch.js", "sender.js", "protocol.js", "eligibility.js");

const NATIVE_HOST_NAME = "dev.rolarocka.leanget";
const CONTEXT_MENU_ID = "leanget-download-link";
const CLEAR_BADGE_ALARM = "leanget-clear-badge";
// Chrome clamps alarms to a 30 s minimum, so ask for exactly that instead of an unsupported 6 s.
const CLEAR_BADGE_DELAY_MINUTES = 0.5;
// Must exceed the native host's whole worst-case budget (3 s probe + 8 s discovery + 15 s pipe
// exchange = 26 s) so the host reports its own error first; `extension/timeout.test.js` enforces
// the relationship against the constants in `src/bin/leanget_host.rs`.
const NATIVE_TIMEOUT_MS = 30000;
const PING_TIMEOUT_MS = 10000;

const DEFAULT_SETTINGS = {
  enabled: true,
  minSizeMB: 1,
  disabledSites: [],
};

let altBypass = null; // { tabId, url, until } from the Alt+Clicked link
// Last loaded settings; `null` until the first async load completes (cold worker wake).
let cachedSettings = null;

async function getSettings() {
  const stored = await chrome.storage.local.get(DEFAULT_SETTINGS);
  const disabledSites = Array.isArray(stored.disabledSites)
    ? stored.disabledSites.filter((s) => typeof s === "string" && s.length > 0)
    : [];
  return {
    enabled: Boolean(stored.enabled),
    minSizeMB: Number.isFinite(Number(stored.minSizeMB)) ? Math.max(0, Number(stored.minSizeMB)) : 1,
    disabledSites,
  };
}

async function refreshCachedSettings() {
  try {
    cachedSettings = await getSettings();
  } catch {
    // Keep the previous cache (or null) so the next download retries the load.
  }
}

void refreshCachedSettings();

chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== "local") return;
  if (!("enabled" in changes) && !("minSizeMB" in changes) && !("disabledSites" in changes)) {
    return;
  }
  if (cachedSettings === null) {
    void refreshCachedSettings();
    return;
  }
  const next = { ...cachedSettings };
  if ("enabled" in changes) next.enabled = Boolean(changes.enabled.newValue);
  if ("minSizeMB" in changes) {
    const value = Number(changes.minSizeMB.newValue);
    next.minSizeMB = Number.isFinite(value) ? Math.max(0, value) : 1;
  }
  if ("disabledSites" in changes) {
    const list = changes.disabledSites.newValue;
    next.disabledSites = Array.isArray(list)
      ? list.filter((s) => typeof s === "string" && s.length > 0)
      : [];
  }
  cachedSettings = next;
});

function isHttpUrl(rawUrl) {
  if (!rawUrl || typeof rawUrl !== "string") return false;
  return rawUrl.startsWith("http://") || rawUrl.startsWith("https://");
}

// Finds the cookie store a download/click belongs to (incognito and container windows have
// their own); `undefined` falls back to the default store.
async function resolveCookieStoreId({ tabId, incognito }) {
  try {
    const stores = await chrome.cookies.getAllCookieStores();
    if (typeof tabId === "number" && tabId >= 0) {
      const byTab = stores.find((s) => Array.isArray(s.tabIds) && s.tabIds.includes(tabId));
      if (byTab) return byTab.id;
    }
    if (typeof incognito === "boolean") {
      for (const store of stores) {
        for (const id of store.tabIds || []) {
          try {
            const tab = await chrome.tabs.get(id);
            if (tab.incognito === incognito) return store.id;
            break; // One live tab is enough to classify a store.
          } catch {
            // Tab closed meanwhile: try the next tab of this store.
          }
        }
      }
    }
  } catch {
    // Fall through to the default store.
  }
  return undefined;
}

async function gatherCookies(url, storeContext = {}) {
  try {
    const query = { url };
    const storeId = await resolveCookieStoreId(storeContext);
    // Never fall back to the default (non-incognito) store for an incognito download.
    if (storeContext.incognito === true && storeId === undefined) {
      return null;
    }
    if (storeId !== undefined) query.storeId = storeId;
    const cookies = await chrome.cookies.getAll(query);
    if (!Array.isArray(cookies) || cookies.length === 0) {
      return null;
    }
    // Chromium never sends Secure cookies over plaintext http itself; forwarding them would
    // downgrade them, so drop them for http URLs.
    const isPlainHttp = typeof url === "string" && url.startsWith("http://");
    const sendable = isPlainHttp ? cookies.filter((c) => !c.secure) : cookies;
    if (sendable.length === 0) {
      return null;
    }
    return sendable.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return null;
  }
}

async function sendNative(payload, timeoutMs = NATIVE_TIMEOUT_MS) {
  let timer;
  try {
    // A wedged host/app must not leave callers (and a paused browser download) waiting forever.
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error("Timed out waiting for LeanGet")), timeoutMs);
    });
    const response = await Promise.race([
      chrome.runtime.sendNativeMessage(NATIVE_HOST_NAME, LeanGetProtocol.withVersion(payload)),
      timeout,
    ]);
    return response ?? { ok: false, error: "Empty response from native host" };
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    };
  } finally {
    clearTimeout(timer);
  }
}

async function flashBadge(text, color) {
  try {
    await chrome.action.setBadgeBackgroundColor({ color });
    await chrome.action.setBadgeText({ text });
    await chrome.alarms.create(CLEAR_BADGE_ALARM, { delayInMinutes: CLEAR_BADGE_DELAY_MINUTES });
  } catch {
    // Ignore badge errors if action is unavailable.
  }
}

chrome.alarms.onAlarm.addListener(async (alarm) => {
  if (alarm.name === CLEAR_BADGE_ALARM) {
    await chrome.action.setBadgeText({ text: "" });
  }
});

chrome.runtime.onInstalled.addListener(async () => {
  const current = await chrome.storage.local.get(null);
  if (typeof current.enabled !== "boolean" || typeof current.minSizeMB !== "number") {
    await chrome.storage.local.set({
      enabled: typeof current.enabled === "boolean" ? current.enabled : DEFAULT_SETTINGS.enabled,
      minSizeMB: typeof current.minSizeMB === "number" ? current.minSizeMB : DEFAULT_SETTINGS.minSizeMB,
    });
  }

  try {
    await chrome.contextMenus.removeAll();
    chrome.contextMenus.create({
      id: CONTEXT_MENU_ID,
      title: "Download with LeanGet",
      contexts: ["link"],
    });
  } catch {
    // Ignore duplicate menu errors.
  }
});

// LeanGet now owns the transfer: cancel Chrome's in-progress download and erase its list entry.
// Never delete already-completed files on disk in case cancel raced with completion.
async function dropBrowserDownload(id) {
  try {
    await chrome.downloads.cancel(id);
  } catch {
    // Download already completed or vanished; leave any finished file untouched.
  }
  try {
    await chrome.downloads.erase({ id });
  } catch {
    // Entry already gone.
  }
}

chrome.downloads.onCreated.addListener(async (item) => {
  const targetUrl = item.finalUrl || item.url;
  if (!isHttpUrl(targetUrl)) {
    return;
  }

  // Decide before pausing: pausing and resuming a download that LeanGet ignores can break
  // non-resumable transfers (single-use tokens) even though Chrome never hands it to us.
  const eligibleBeforePause = LeanGetEligibility.shouldIntercept({
    settings: cachedSettings,
    targetUrl,
    referrer: item.referrer,
    totalBytes: item.totalBytes,
    downloadUrl: item.url,
    tabId: item.tabId,
    now: Date.now(),
    altBypass,
  });
  if (!eligibleBeforePause) {
    return;
  }

  // Pause immediately so fast downloads do not finish in Chrome while we inspect settings/cookies/host.
  let pausedByUs = false;
  if (item.state === "in_progress") {
    try {
      await chrome.downloads.pause(item.id);
      pausedByUs = true;
    } catch {
      // Download may have already completed or is non-pausable.
    }
  }

  let handedOff = false;
  try {
    const settings = cachedSettings || (await getSettings());
    cachedSettings = settings;
    const eligible = LeanGetEligibility.shouldIntercept({
      settings,
      targetUrl,
      referrer: item.referrer,
      totalBytes: item.totalBytes,
      downloadUrl: item.url,
      tabId: item.tabId,
      now: Date.now(),
      altBypass,
    });
    if (!eligible) {
      return;
    }

    const cookies = await gatherCookies(targetUrl, {
      tabId: item.tabId,
      incognito: item.incognito,
    });
    const filename = item.filename
      ? item.filename.split(/[/\\]/).pop() || null
      : null;

    const payload = {
      cmd: "add_download",
      url: targetUrl,
      filename,
      referrer: item.referrer || null,
      user_agent: navigator.userAgent || null,
      cookies,
    };

    const resp = await sendNative(payload);
    if (resp && resp.ok === true) {
      handedOff = true;
      await dropBrowserDownload(item.id);
      await flashBadge("↓", "#0284c7");
    }
  } finally {
    if (pausedByUs && !handedOff) {
      // Native host unavailable, disabled, below threshold, or settings read failed: resume Chrome.
      try {
        await chrome.downloads.resume(item.id);
      } catch {}
    }
  }
});

chrome.contextMenus.onClicked.addListener(async (info, tab) => {
  if (info.menuItemId !== CONTEXT_MENU_ID || !isHttpUrl(info.linkUrl)) {
    return;
  }

  const cookies = await gatherCookies(info.linkUrl, {
    tabId: tab && tab.id,
    incognito: tab && tab.incognito,
  });
  const resp = await sendNative({
    cmd: "add_download",
    url: info.linkUrl,
    filename: null,
    referrer: info.pageUrl || null,
    user_agent: navigator.userAgent || null,
    cookies,
  });

  if (resp && resp.ok === true) {
    await flashBadge("↓", "#0284c7");
  } else {
    await flashBadge("ERR", "#dc2626");
  }
});

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  if (message && message.type === "alt_bypass") {
    // Only our own content script may open the bypass window; a page-dispatched synthetic
    // click or another extension must not skip the interception pipeline.
    if (!LeanGetSender.isOwnExtensionSender(sender, chrome.runtime.id)) {
      return false;
    }
    const tabId = sender && sender.tab && typeof sender.tab.id === "number" ? sender.tab.id : -1;
    if (tabId >= 0 && isHttpUrl(message.url)) {
      altBypass = { tabId, url: message.url, until: Date.now() + 3000 };
    }
    return false;
  }
  if (!LeanGetSender.isExtensionPage(sender, chrome.runtime.id, chrome.runtime.getURL(""))) {
    return false;
  }
  if (message && message.type === "ping") {
    (async () => {
      const resp = await sendNative({ cmd: "ping" }, PING_TIMEOUT_MS);
      sendResponse(resp);
    })();
    return true;
  }
  if (message && message.type === "add_batch") {
    (async () => {
      const rawItems = Array.isArray(message.items)
        ? message.items.slice(0, LeanGetBatch.MAX_BATCH_ITEMS)
        : [];
      const payloadItems = [];
      for (const entry of rawItems) {
        if (!entry || !isHttpUrl(entry.url)) continue;
        const cookies = await gatherCookies(entry.url, {
          tabId: message.tabId,
          incognito: message.incognito,
        });
        payloadItems.push({
          url: entry.url,
          filename: entry.filename || null,
          referrer: message.referrer || null,
          user_agent: navigator.userAgent || null,
          cookies,
        });
      }
      if (payloadItems.length === 0) {
        sendResponse({ ok: false, error: "No valid HTTP/HTTPS URLs selected" });
        return;
      }
      const result = await LeanGetBatch.sendBatches(
        LeanGetBatch.splitBatchBySize(payloadItems, LeanGetBatch.BATCH_BUDGET_BYTES),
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
});

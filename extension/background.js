importScripts("batch.js", "sender.js", "protocol.js", "eligibility.js", "router.js");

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
  badgeFeedback: true,
  minSizeMB: 1,
  disabledSites: [],
};

let altBypass = null; // { tabId, url, until } from the Alt+Clicked link
// Last loaded settings; `null` until the first async load completes (cold worker wake).
let cachedSettings = null;
// Monotonic counter so an older async `getSettings()` resolution never clobbers a newer
// refresh or `storage.onChanged` update.
let settingsVersion = 0;

async function getSettings() {
  const stored = await chrome.storage.local.get(DEFAULT_SETTINGS);
  const disabledSites = Array.isArray(stored.disabledSites)
    ? stored.disabledSites.filter((s) => typeof s === "string" && s.length > 0)
    : [];
  return {
    enabled: Boolean(stored.enabled),
    badgeFeedback:
      stored.badgeFeedback === undefined
        ? DEFAULT_SETTINGS.badgeFeedback
        : Boolean(stored.badgeFeedback),
    minSizeMB: Number.isFinite(Number(stored.minSizeMB)) ? Math.max(0, Number(stored.minSizeMB)) : 1,
    disabledSites,
  };
}

async function refreshCachedSettings() {
  const version = ++settingsVersion;
  try {
    const loaded = await getSettings();
    if (version === settingsVersion) {
      cachedSettings = loaded;
    }
  } catch {
    // Keep the previous cache (or null) so the next download retries the load.
  }
}

void refreshCachedSettings();

chrome.storage.onChanged.addListener((changes, area) => {
  if (area !== "local") return;
  if (
    !("enabled" in changes) &&
    !("badgeFeedback" in changes) &&
    !("minSizeMB" in changes) &&
    !("disabledSites" in changes)
  ) {
    return;
  }
  if (cachedSettings === null) {
    void refreshCachedSettings();
    return;
  }
  settingsVersion += 1;
  const next = { ...cachedSettings };
  // A removed key (`newValue === undefined`) falls back to the same default
  // `getSettings()` would merge in, instead of reading as false/0.
  if ("enabled" in changes) {
    next.enabled =
      changes.enabled.newValue === undefined
        ? DEFAULT_SETTINGS.enabled
        : Boolean(changes.enabled.newValue);
  }
  if ("badgeFeedback" in changes) {
    next.badgeFeedback =
      changes.badgeFeedback.newValue === undefined
        ? DEFAULT_SETTINGS.badgeFeedback
        : Boolean(changes.badgeFeedback.newValue);
  }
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
  if (next.badgeFeedback === false) {
    // Toggling badge feedback off clears any live counter display immediately.
    void withBadgeOperation(clearBadgeUnlocked);
  }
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
    const storeId = storeContext.hasResolvedStoreId
      ? storeContext.storeId
      : await resolveCookieStoreId(storeContext);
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
    // Only THIS timer expiry is tagged ambiguous: by then the host process was started and
    // the request may have crossed the pipe exchange (LeanGet may have queued it), whereas
    // a `sendNativeMessage` rejection (host not found / disconnected) is a connect/discovery
    // failure where nothing was dispatched. Callers must not treat the two alike
    // (see `LeanGetProtocol.shouldResumePausedDownload`).
    const timeout = new Promise((_, reject) => {
      timer = setTimeout(() => {
        const err = new Error("Timed out waiting for LeanGet");
        err.exchangeTimeout = true;
        err.ambiguous = true;
        reject(err);
      }, timeoutMs);
    });
    const response = await Promise.race([
      chrome.runtime.sendNativeMessage(NATIVE_HOST_NAME, LeanGetProtocol.withVersion(payload)),
      timeout,
    ]);
    return response ?? { ok: false, error: "Empty response from native host" };
  } catch (err) {
    const ambiguous = !!(err && (err.exchangeTimeout === true || err.ambiguous === true));
    return {
      ok: false,
      error: err instanceof Error ? err.message : String(err),
      ...(ambiguous ? { ambiguous: true, exchangeTimeout: true } : {}),
    };
  } finally {
    clearTimeout(timer);
  }
}

// Session badge counter (item 106): the count lives in `chrome.storage.session`, so it
// survives service-worker restarts but dies with the browser session (never local storage).
// The popup resets it on open; every counter mutation is serialized through
// `badgeOperationChain` and reads storage fresh, so a popup reset is picked up by the next
// flash instead of a stale in-memory value resurrecting it.
const BADGE_COUNT_KEY = "badgeCount";
const BADGE_SUCCESS_COLOR = "#16a34a";
const BADGE_ERROR_COLOR = "#dc2626";
const BADGE_DEFAULT_TITLE = "LeanGet";
let badgeOperationChain = Promise.resolve();

function withBadgeOperation(operation) {
  const run = badgeOperationChain.then(operation, operation);
  badgeOperationChain = run.then(
    () => undefined,
    () => undefined
  );
  return run;
}

function formatBadgeCount(count) {
  if (!Number.isFinite(count) || count <= 0) return "";
  const n = Math.floor(count);
  return n > 99 ? "99+" : String(n);
}

function badgeTitleForCount(count) {
  return count > 0 ? `LeanGet – ${count} download(s) queued` : BADGE_DEFAULT_TITLE;
}

async function readBadgeCount() {
  try {
    const stored = await chrome.storage.session.get({ [BADGE_COUNT_KEY]: 0 });
    const n = Number(stored[BADGE_COUNT_KEY]);
    return Number.isFinite(n) && n > 0 ? Math.floor(n) : 0;
  } catch {
    return 0;
  }
}

async function storeBadgeCount(count) {
  try {
    await chrome.storage.session.set({ [BADGE_COUNT_KEY]: count });
  } catch {
    // Session storage unavailable: the flash still shows the computed count once.
  }
}

// Only call from inside `withBadgeOperation` (the read-modify-write must not interleave).
async function addToBadgeCount(delta) {
  const next = (await readBadgeCount()) + delta;
  await storeBadgeCount(next);
  return next;
}

async function clearBadgeUnlocked() {
  await storeBadgeCount(0);
  try {
    await chrome.action.setBadgeText({ text: "" });
  } catch {
    // Ignore badge errors if action is unavailable.
  }
  try {
    await chrome.action.setTitle({ title: BADGE_DEFAULT_TITLE });
  } catch {
    // Ignore title errors if action is unavailable.
  }
}

async function isBadgeFeedbackEnabled() {
  if (cachedSettings) return cachedSettings.badgeFeedback !== false;
  await refreshCachedSettings();
  return cachedSettings ? cachedSettings.badgeFeedback !== false : true;
}

async function flashBadgeUnlocked(text, color, acceptedCount, title) {
  if (!(await isBadgeFeedbackEnabled())) {
    await clearBadgeUnlocked();
    return;
  }
  const delta =
    Number.isFinite(acceptedCount) && acceptedCount > 0 ? Math.floor(acceptedCount) : 0;
  const count = delta > 0 ? await addToBadgeCount(delta) : await readBadgeCount();
  const isError = text === "ERR";
  // Schedule the restore alarm first, in its own try, so a throwing action call
  // below can never strand the flash (no alarm => ERR badge never restored).
  try {
    await chrome.alarms.create(CLEAR_BADGE_ALARM, { delayInMinutes: CLEAR_BADGE_DELAY_MINUTES });
  } catch {
    // Ignore alarm errors if alarms are unavailable.
  }
  try {
    await chrome.action.setBadgeBackgroundColor({
      color: isError ? BADGE_ERROR_COLOR : color,
    });
    await chrome.action.setBadgeText({
      text: isError ? text : formatBadgeCount(count) || text,
    });
    // A caller-supplied title (host-failure reason) is set here, inside the
    // serialized badge operation, so a racing restore/clear cannot land after
    // it and silently drop the reason. Without one, a counted flash keeps the
    // queued-count title as before.
    if (typeof title === "string" && title !== "") {
      await chrome.action.setTitle({ title });
    } else if (delta > 0) {
      await chrome.action.setTitle({ title: badgeTitleForCount(count) });
    }
  } catch {
    // Ignore badge errors if action is unavailable.
  }
}

// `acceptedCount` is how many downloads this flash hands to LeanGet (0 for a pure error):
// a partial batch increments by the accepted part but still shows the error flash.
// `title`, when given, is applied inside the same badge operation (see above).
async function flashBadge(text, color, acceptedCount = 0, title) {
  return withBadgeOperation(() => flashBadgeUnlocked(text, color, acceptedCount, title));
}

// UX-012: a bare "ERR" badge cannot say WHY the host send failed. The badge text stays
// short, but the action title carries the protocol.js host text ("Update LeanGet" /
// "Host offline") until the next popup open / successful flash resets it. The title is
// passed INTO `flashBadge` so it is set inside the serialized badge operation, not raced
// after it. An ambiguous exchange timeout gets the "check LeanGet" title instead: the
// download may already be queued there, so nothing may claim the host is simply offline.
async function flashHostFailure(resp) {
  let title;
  if (LeanGetProtocol.isAmbiguousExchangeTimeout(resp)) {
    title = "LeanGet – check LeanGet";
  } else {
    const hostState = LeanGetProtocol.describeHost(resp);
    if (hostState && hostState.text) {
      title = `LeanGet – ${hostState.text}`;
    }
  }
  await flashBadge("ERR", "#dc2626", 0, title);
}

const LAST_DENY_REASON_KEY = "lastDenyReason";

// UX-012: remember only the two user-actionable eligibility denials (site paused,
// RB-35 private target) in session storage for the popup's one-line notice.
// Global-off / below-min-size / Alt-bypass denials stay silent by design.
async function rememberDenyReason(decisionArgs) {
  try {
    const code = LeanGetEligibility.denyReason(decisionArgs);
    if (code !== "site-paused" && code !== "private-target") return;
    const text = LeanGetEligibility.denyReasonText(code);
    if (text) {
      await chrome.storage.session.set({ [LAST_DENY_REASON_KEY]: text });
    }
  } catch {
    // Session storage unavailable: the download simply proceeds without the notice.
  }
}

// A successful handoff supersedes the last denial: the popup must not keep
// telling the user a download was "not taken" after downloads flow again.
async function clearLastDenyReason() {
  try {
    await chrome.storage.session.remove(LAST_DENY_REASON_KEY);
  } catch {
    // Session storage unavailable: the stale notice simply survives this session.
  }
}

async function restoreBadgeUnlocked() {
  try {
    if (!(await isBadgeFeedbackEnabled())) {
      await clearBadgeUnlocked();
      return;
    }
    const count = await readBadgeCount();
    if (count > 0) {
      await chrome.action.setBadgeBackgroundColor({ color: BADGE_SUCCESS_COLOR });
      await chrome.action.setBadgeText({ text: formatBadgeCount(count) });
      await chrome.action.setTitle({ title: badgeTitleForCount(count) });
    } else {
      await chrome.action.setBadgeText({ text: "" });
      // Also drop any error/count title a flash left behind. The manifest has
      // no `default_title`, so set the explicit default title: "LeanGet" is
      // correct whether Chrome renders "" as an empty tooltip or ignores it
      // (which would leave the stale error title alive).
      await chrome.action.setTitle({ title: BADGE_DEFAULT_TITLE });
    }
  } catch {
    // Ignore badge errors if action is unavailable.
  }
}

chrome.alarms.onAlarm.addListener(async (alarm) => {
  if (alarm.name === CLEAR_BADGE_ALARM) {
    // After an error flash this restores the counter badge; with no count it clears.
    await withBadgeOperation(restoreBadgeUnlocked);
  }
});

chrome.runtime.onInstalled.addListener(async () => {
  const current = await chrome.storage.local.get(null);
  if (
    typeof current.enabled !== "boolean" ||
    typeof current.badgeFeedback !== "boolean" ||
    typeof current.minSizeMB !== "number"
  ) {
    await chrome.storage.local.set({
      enabled: typeof current.enabled === "boolean" ? current.enabled : DEFAULT_SETTINGS.enabled,
      badgeFeedback:
        typeof current.badgeFeedback === "boolean"
          ? current.badgeFeedback
          : DEFAULT_SETTINGS.badgeFeedback,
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
  const decisionBeforePause = {
    settings: cachedSettings,
    targetUrl,
    referrer: item.referrer,
    totalBytes: item.totalBytes,
    downloadUrl: item.url,
    tabId: item.tabId,
    now: Date.now(),
    altBypass,
  };
  const eligibleBeforePause = LeanGetEligibility.shouldIntercept(decisionBeforePause);
  if (!eligibleBeforePause) {
    void rememberDenyReason(decisionBeforePause);
    return;
  }

  // Pause immediately so fast downloads do not finish in Chrome while we inspect settings/cookies/host.
  let pausedByUs = false;
  if (item.state === "in_progress") {
    try {
      await chrome.downloads.pause(item.id);
      pausedByUs = true;
    } catch {
      // The download may already have completed (pausing lost the race) or be
      // non-pausable. Re-query it: only a still in-progress/paused item may be handed
      // off; a completed/interrupted/vanished one is left alone so LeanGet never queues
      // a duplicate of a file Chrome already finished.
      let currentState = null;
      try {
        const found = await chrome.downloads.search({ id: item.id });
        currentState = found && found[0] ? found[0].state : null;
      } catch {
        currentState = null;
      }
      if (currentState !== "in_progress" && currentState !== "paused") {
        return;
      }
    }
  }

  let handedOff = false;
  // Kept outside the try so the finally below can classify the outcome: an
  // ambiguous exchange timeout (`ambiguous`/`exchangeTimeout` tag from
  // `sendNative`) must NOT resume Chrome's copy (LeanGet may have queued it).
  let nativeResp = null;
  try {
    let settings = cachedSettings;
    if (!settings) {
      const version = ++settingsVersion;
      const loaded = await getSettings();
      if (version === settingsVersion) {
        cachedSettings = loaded;
        settings = loaded;
      } else if (cachedSettings) {
        settings = cachedSettings;
      } else {
        // The version raced (a newer refresh/`onChanged` won) but the cache is still
        // null, so `loaded` is a pre-change snapshot: re-read once, fresh, instead of
        // deciding eligibility from the stale load.
        settings = await getSettings();
      }
    }
    const decision = {
      settings,
      targetUrl,
      referrer: item.referrer,
      totalBytes: item.totalBytes,
      downloadUrl: item.url,
      tabId: item.tabId,
      now: Date.now(),
      altBypass,
    };
    const eligible = LeanGetEligibility.shouldIntercept(decision);
    if (!eligible) {
      await rememberDenyReason(decision);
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
    nativeResp = resp;
    if (resp && resp.ok === true) {
      handedOff = true;
      await clearLastDenyReason();
      await dropBrowserDownload(item.id);
      // LG-R15-006: LeanGet already had this queued — the Chrome copy is
      // still dropped, but no green new-download badge/counter bump.
      if (resp.already_queued === true || resp.alreadyQueued === true) {
        await flashBadge("=", "#64748b", 0);
      } else {
        await flashBadge("↓", "#16a34a", 1);
      }
    } else {
      await flashHostFailure(resp);
    }
  } finally {
    // Resume Chrome's copy only on a definitive outcome (nothing dispatched:
    // host unreachable, ineligible, settings read failed). On an ambiguous
    // exchange timeout the download stays paused — LeanGet may already have
    // queued it — and `flashHostFailure` has flashed ERR / "check LeanGet".
    if (
      pausedByUs &&
      LeanGetProtocol.shouldResumePausedDownload(nativeResp, handedOff)
    ) {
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
    // Fail closed: without a tab the click cannot be proven non-incognito, so treat it
    // as incognito (cookies for an unresolved store are then dropped, not inherited).
    incognito: tab ? Boolean(tab.incognito) : true,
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
    await clearLastDenyReason();
    // LG-R15-006: deduped adds flash neutral, without the new-download bump.
    if (resp.already_queued === true || resp.alreadyQueued === true) {
      await flashBadge("=", "#64748b", 0);
    } else {
      await flashBadge("↓", "#16a34a", 1);
    }
  } else {
    await flashHostFailure(resp);
  }
});

const messageRouter = LeanGetRouter.createRouter({
  runtimeId: chrome.runtime.id,
  extensionBaseUrl: chrome.runtime.getURL(""),
  isHttpUrl,
  isLocalOrPrivateHost: LeanGetEligibility.isLocalOrPrivateHost,
  senderApi: LeanGetSender,
  resolveCookieStoreId,
  gatherCookies,
  sendNative,
  flashBadge,
  setAltBypass: (value) => {
    altBypass = value;
  },
  pingTimeoutMs: PING_TIMEOUT_MS,
  userAgent: navigator.userAgent || null,
  now: () => Date.now(),
  batchApi: LeanGetBatch,
  // A fully successful batch supersedes the last recorded denial (popup notice).
  clearDenyReason: clearLastDenyReason,
  // SEC-003: RB-35 locality comes from the live tab URL, not popup-supplied state.
  getTabUrl: async (tabId) => {
    try {
      const tab = await chrome.tabs.get(tabId);
      return tab && typeof tab.url === "string" ? tab.url : null;
    } catch {
      return null;
    }
  },
});
chrome.runtime.onMessage.addListener(messageRouter);

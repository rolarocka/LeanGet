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

let altBypass = null; // { tabId, url, pageUrl, incognito, until } from the Alt+Clicked link
// LG-R22: set once the persisted record was read (or written) this worker
// lifetime. Without it, a null RAM record re-read session storage before
// EVERY download decision, delaying the pause of fast downloads.
let altBypassLoaded = false;
// LG-R17-005: the bypass also lives in session storage so it survives an MV3
// service-worker restart inside its 3 s window; eligibility.js re-checks
// tab/url/expiry on every decision, so a stale record can never widen it.
const ALT_BYPASS_KEY = "altBypass";

function validAltBypassRecord(value) {
  return (
    !!value &&
    typeof value === "object" &&
    typeof value.tabId === "number" &&
    value.tabId >= 0 &&
    typeof value.url === "string" &&
    isHttpUrl(value.url) &&
    typeof value.until === "number" &&
    Number.isFinite(value.until) &&
    (value.pageUrl === undefined || value.pageUrl === null || typeof value.pageUrl === "string") &&
    (value.incognito === undefined || typeof value.incognito === "boolean")
  );
}

// One-shot consume after an Alt+Click bypass matches so a second download of
// the same URL inside the 3 s window is intercepted again.
async function consumeAltBypass() {
  altBypass = null;
  altBypassLoaded = true;
  try {
    await chrome.storage.session.remove(ALT_BYPASS_KEY);
  } catch {
    // Session storage unavailable: RAM bypass is already cleared.
  }
}

// RAM first; on a cold worker reload the persisted record (when shape-valid).
// An expired record is dropped from storage; a tab/url mismatch is NOT dropped
// here — eligibility decides per download, exactly as for the RAM record.
async function loadPersistedAltBypass() {
  if (altBypass || altBypassLoaded) return altBypass;
  try {
    const stored = await chrome.storage.session.get({ [ALT_BYPASS_KEY]: null });
    altBypassLoaded = true;
    const record = stored ? stored[ALT_BYPASS_KEY] : null;
    if (validAltBypassRecord(record)) {
      if (record.until <= Date.now()) {
        try {
          await chrome.storage.session.remove(ALT_BYPASS_KEY);
        } catch {
          // Session storage unavailable: the expired record simply stays inert.
        }
        return null;
      }
      altBypass = record;
    }
  } catch {
    // Session storage unavailable: proceed without the persisted bypass.
  }
  return altBypass;
}
// Last loaded settings; `null` until the first async load completes (cold worker wake).
let cachedSettings = null;
// Monotonic counter so an older async `getSettings()` resolution never clobbers a newer
// refresh or `storage.onChanged` update.
let settingsVersion = 0;

// Legacy stored booleans may be strings ("false" from an old popup/build):
// Boolean("false") is true, which would silently re-enable interception.
function storedBoolean(value, fallback) {
  if (value === undefined) return fallback;
  if (typeof value === "string") {
    const normalized = value.trim().toLowerCase();
    return normalized !== "false" && normalized !== "0" && normalized !== "";
  }
  return Boolean(value);
}

async function getSettings() {
  const stored = await chrome.storage.local.get(DEFAULT_SETTINGS);
  const disabledSites = Array.isArray(stored.disabledSites)
    ? stored.disabledSites.filter((s) => typeof s === "string" && s.length > 0)
    : [];
  return {
    enabled: storedBoolean(stored.enabled, DEFAULT_SETTINGS.enabled),
    badgeFeedback: storedBoolean(
      stored.badgeFeedback,
      DEFAULT_SETTINGS.badgeFeedback
    ),
    // LG-R18-008: shared parser/fallback with the popup (invalid stored value -> default 1 MB).
    minSizeMB: LeanGetEligibility.parseMinSizeMB(stored.minSizeMB) ?? LeanGetEligibility.DEFAULT_MIN_SIZE_MB,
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

// LG-R17-006: a direct (non-refresh) settings read still goes through the
// version bump, so its result is cached and guarded like every other load
// instead of living only in a caller's local variable. If a newer load/update
// won the race meanwhile, the cache is newer than `loaded` and wins; if the
// cache is still empty, one refresh retry replaces the raced snapshot.
async function readSettingsThroughVersionGuard() {
  const version = ++settingsVersion;
  const loaded = await getSettings();
  if (version === settingsVersion) {
    cachedSettings = loaded;
    return loaded;
  }
  if (cachedSettings) return cachedSettings;
  await refreshCachedSettings();
  return cachedSettings ?? loaded;
}

// LG-R17-006: settings for the post-pause decision. `versionBeforePause` was
// captured before the pre-pause decision; a moved version (popup toggle /
// storage change landed while the download was being paused) or a cache that
// was still a cold fallback (`null` at the first decision) forces a fresh
// `refreshCachedSettings()` instead of deciding from the pre-pause snapshot.
async function settingsForPostPauseDecision(versionBeforePause) {
  if (!cachedSettings || settingsVersion !== versionBeforePause) {
    await refreshCachedSettings();
  }
  if (cachedSettings) return cachedSettings;
  return readSettingsThroughVersionGuard();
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
    next.enabled = storedBoolean(
      changes.enabled.newValue,
      DEFAULT_SETTINGS.enabled
    );
  }
  if ("badgeFeedback" in changes) {
    next.badgeFeedback = storedBoolean(
      changes.badgeFeedback.newValue,
      DEFAULT_SETTINGS.badgeFeedback
    );
  }
  if ("minSizeMB" in changes) {
    // LG-R18-008: same shared fallback as getSettings() (removed/invalid -> default).
    next.minSizeMB =
      LeanGetEligibility.parseMinSizeMB(changes.minSizeMB.newValue) ??
      LeanGetEligibility.DEFAULT_MIN_SIZE_MB;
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
  // Parse instead of a case-sensitive prefix check: URL schemes are case-insensitive,
  // so "HTTP://…" must count as http too (LG-046).
  try {
    const protocol = new URL(rawUrl).protocol;
    return protocol === "http:" || protocol === "https:";
  } catch {
    return false;
  }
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
    // SameSite-aware forwarding (LG-011): Strict/Lax (and unspecified, which Chrome
    // treats as Lax-by-default) cookies go only to same-site initiators, and Secure
    // cookies never go over plaintext http. The initiating page is the caller's
    // referrer; when a caller cannot supply one (e.g. the batch router's store
    // context), fall back to the tab's current URL — an unknown referrer otherwise
    // counts as cross-site and fails closed.
    let referrer = typeof storeContext.referrer === "string" ? storeContext.referrer : "";
    if (
      !referrer &&
      typeof storeContext.tabId === "number" &&
      storeContext.tabId >= 0 &&
      typeof chrome !== "undefined" &&
      chrome.tabs &&
      typeof chrome.tabs.get === "function"
    ) {
      try {
        const tab = await chrome.tabs.get(storeContext.tabId);
        referrer = tab && typeof tab.url === "string" ? tab.url : "";
      } catch {
        // Tab closed meanwhile: leave the referrer unknown (cross-site).
      }
    }
    const sendable = LeanGetEligibility.filterSendableCookies(cookies, url, referrer);
    if (sendable.length === 0) {
      return null;
    }
    return sendable.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return null;
  }
}

async function sendNative(payload, timeoutMs = NATIVE_TIMEOUT_MS) {
  // Precheck before dispatch: shrink an oversize single message (cookies
  // first) or refuse definitively, so Chrome's paused copy can resume
  // instead of stranding on an ambiguous post-dispatch host error.
  const fitted = LeanGetProtocol.fitNativePayload(LeanGetProtocol.withVersion(payload));
  if (fitted === null) {
    return { ok: false, error: "Download URL exceeds LeanGet's message size limit" };
  }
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
      chrome.runtime.sendNativeMessage(NATIVE_HOST_NAME, fitted),
      timeout,
    ]);
    // A newer app protocol must not be acted on as v1 (LG-012): report it as a
    // failure (callers resume Chrome / flash ERR) but keep the protocol field so
    // `describeHost` can show the "update the extension" warning for pings.
    // An invalid protocol field (string/float/0/negative) is rejected the
    // same way; only a missing field (pre-0.1.5 app) stays usable.
    if (LeanGetProtocol.protocolTooNew(response) || LeanGetProtocol.protocolInvalid(response)) {
      return {
        ok: false,
        protocol: response.protocol,
        error: LeanGetProtocol.protocolTooNew(response)
          ? `LeanGet answered with protocol ${response.protocol}, this extension speaks ${LeanGetProtocol.PROTOCOL_VERSION}; update the browser extension`
          : `LeanGet answered with an invalid protocol (${String(response.protocol)}), this extension speaks ${LeanGetProtocol.PROTOCOL_VERSION}; update LeanGet`,
      };
    }
    if (!LeanGetProtocol.isWellFormedResponse(response)) {
      // A reply arrived but cannot be trusted; the command may already have
      // been dispatched, so this is ambiguous (never resume Chrome's copy
      // into a duplicate, never claim success).
      return {
        ok: false,
        ambiguous: true,
        exchangeTimeout: true,
        error: "Malformed response from native host; check LeanGet",
      };
    }
    return response;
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

// LG-R17-009: one shared session-operation chain serializes every
// session-storage read-modify-write (badge counter AND last-deny-reason), so
// the latest outcome in call order always wins and no write can resurrect a
// value a later operation already superseded. Callers inside an operation
// must use the `*Unlocked` bodies, never these wrapped forms (deadlock).
function withSessionOperation(operation) {
  const run = badgeOperationChain.then(operation, operation);
  badgeOperationChain = run.then(
    () => undefined,
    () => undefined
  );
  return run;
}

function withBadgeOperation(operation) {
  return withSessionOperation(operation);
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
  if (cachedSettings) return cachedSettings.badgeFeedback !== false;
  // LG-R17-006: the refresh failed or lost its version race but storage may
  // still answer — a guarded direct read (which also populates the cache)
  // beats defaulting to true when a stored `false` is detectable this way.
  try {
    const settings = await readSettingsThroughVersionGuard();
    return !settings || settings.badgeFeedback !== false;
  } catch {
    return true;
  }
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
// LG-R17-009: remember/clear run as `*Unlocked` bodies on the shared
// session-operation chain (see `withSessionOperation`), so a clear queued
// after a remember cannot be overwritten by that remember's late write.
async function rememberDenyReasonUnlocked(decisionArgs) {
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

function rememberDenyReason(decisionArgs) {
  return withSessionOperation(() => rememberDenyReasonUnlocked(decisionArgs));
}

// A successful handoff supersedes the last denial: the popup must not keep
// telling the user a download was "not taken" after downloads flow again.
async function clearLastDenyReasonUnlocked() {
  try {
    await chrome.storage.session.remove(LAST_DENY_REASON_KEY);
  } catch {
    // Session storage unavailable: the stale notice simply survives this session.
  }
}

function clearLastDenyReason() {
  return withSessionOperation(clearLastDenyReasonUnlocked);
}

const AMBIGUOUS_HANDOFF_KEY = "ambiguousHandoff";

// Ambiguous handoff recovery: persist a popup notice (filename only, no URL
// or cookies) so the paused browser download is never a silent strand.
async function rememberAmbiguousHandoffUnlocked(resp, filename) {
  try {
    const text = LeanGetProtocol.ambiguousHandoffNotice(resp, filename);
    if (text) {
      await chrome.storage.session.set({ [AMBIGUOUS_HANDOFF_KEY]: text });
    }
  } catch {}
}

function rememberAmbiguousHandoff(resp, filename) {
  return withSessionOperation(() => rememberAmbiguousHandoffUnlocked(resp, filename));
}

async function clearAmbiguousHandoffUnlocked() {
  try {
    await chrome.storage.session.remove(AMBIGUOUS_HANDOFF_KEY);
  } catch {}
}

function clearAmbiguousHandoff() {
  return withSessionOperation(clearAmbiguousHandoffUnlocked);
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
    LeanGetEligibility.parseMinSizeMB(current.minSizeMB) === null
  ) {
    await chrome.storage.local.set({
      enabled: storedBoolean(current.enabled, DEFAULT_SETTINGS.enabled),
      badgeFeedback: storedBoolean(
        current.badgeFeedback,
        DEFAULT_SETTINGS.badgeFeedback
      ),
      // LG-R18-008: also reject NaN/Infinity/negative/over-cap stored numbers here.
      minSizeMB:
        LeanGetEligibility.parseMinSizeMB(current.minSizeMB) ??
        LeanGetEligibility.DEFAULT_MIN_SIZE_MB,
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
  // LG-R17-006: capture the settings version before this first decision so a
  // change landing during the pause below is detected before the second one.
  // LG-R17-005: on a cold worker the RAM bypass is null — load the persisted
  // record first (eligibility still applies its tab/url/expiry checks).
  let versionBeforePause = settingsVersion;
  const effectiveAltBypass = await loadPersistedAltBypass();
  // Cold worker: load settings BEFORE deciding instead of pausing
  // defensively on unknown settings (eligibility denies
  // `settings-not-loaded`, and pausing a download LeanGet then ignores can
  // break non-resumable transfers). A failed load leaves the cache null
  // and the download stays in Chrome untouched. The version is recaptured
  // after the load so only changes during the pause force a re-read.
  if (cachedSettings === null) {
    try {
      await settingsForPostPauseDecision(versionBeforePause);
    } catch {
      // Settings load failed: cachedSettings stays null, no interception.
    }
    versionBeforePause = settingsVersion;
  }
  const decisionBeforePause = {
    settings: cachedSettings,
    targetUrl,
    referrer: item.referrer,
    totalBytes: item.totalBytes,
    downloadUrl: item.url,
    tabId: item.tabId,
    incognito: typeof item.incognito === "boolean" ? item.incognito : undefined,
    now: Date.now(),
    altBypass: effectiveAltBypass,
  };
  const reasonBeforePause = LeanGetEligibility.denyReason(decisionBeforePause);
  if (reasonBeforePause !== null) {
    if (reasonBeforePause === "alt-bypass") {
      await consumeAltBypass();
    }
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
    // LG-R17-006: refresh first when the version moved during the pause; a
    // still-empty cache goes through the version-guarded read that also
    // populates it.
    const settings = await settingsForPostPauseDecision(versionBeforePause);
    const decision = {
      settings,
      targetUrl,
      referrer: item.referrer,
      totalBytes: item.totalBytes,
      downloadUrl: item.url,
      tabId: item.tabId,
      incognito: typeof item.incognito === "boolean" ? item.incognito : undefined,
      now: Date.now(),
      altBypass,
    };
    const reason = LeanGetEligibility.denyReason(decision);
    if (reason !== null) {
      if (reason === "alt-bypass") {
        await consumeAltBypass();
      }
      await rememberDenyReason(decision);
      return;
    }

    const cookies = await gatherCookies(targetUrl, {
      tabId: item.tabId,
      incognito: item.incognito,
      referrer: item.referrer || null,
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
      await clearAmbiguousHandoff();
      await dropBrowserDownload(item.id);
      // LG-R15-006: LeanGet already had this queued — the Chrome copy is
      // still dropped, but no green new-download badge/counter bump.
      if (resp.already_queued === true || resp.alreadyQueued === true) {
        await flashBadge("=", "#64748b", 0);
      } else {
        await flashBadge("↓", "#16a34a", 1);
      }
    } else {
      await rememberAmbiguousHandoff(resp, filename);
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
    referrer: info.pageUrl || null,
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
    await clearAmbiguousHandoff();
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
    altBypassLoaded = true;
    // LG-R17-005: persist alongside RAM so an SW restart inside the 3 s
    // window still honors the bypass (`loadPersistedAltBypass`).
    try {
      void Promise.resolve(
        chrome.storage.session.set({ [ALT_BYPASS_KEY]: value })
      ).catch(() => {
        // Session storage unavailable: the RAM bypass still applies.
      });
    } catch {
      // Session storage unavailable: the RAM bypass still applies.
    }
  },
  // LG-R17-007: the popup badge reset lands on the same serialized chain as
  // flashes, so a reset arriving mid-flash cannot be resurrected by it.
  resetBadge: () => withBadgeOperation(clearBadgeUnlocked),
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

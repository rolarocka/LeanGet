const NATIVE_HOST_NAME = "dev.rolarocka.leanget";
const CONTEXT_MENU_ID = "leanget-download-link";
const CLEAR_BADGE_ALARM = "leanget-clear-badge";

const DEFAULT_SETTINGS = {
  enabled: true,
  minSizeMB: 1,
};

async function getSettings() {
  const stored = await chrome.storage.local.get(DEFAULT_SETTINGS);
  return {
    enabled: Boolean(stored.enabled),
    minSizeMB: Number.isFinite(Number(stored.minSizeMB)) ? Math.max(0, Number(stored.minSizeMB)) : 1,
  };
}

function isHttpUrl(rawUrl) {
  if (!rawUrl || typeof rawUrl !== "string") return false;
  return rawUrl.startsWith("http://") || rawUrl.startsWith("https://");
}

async function gatherCookies(url) {
  try {
    const cookies = await chrome.cookies.getAll({ url });
    if (!Array.isArray(cookies) || cookies.length === 0) {
      return null;
    }
    return cookies.map((c) => `${c.name}=${c.value}`).join("; ");
  } catch {
    return null;
  }
}

async function sendNative(payload) {
  try {
    const response = await chrome.runtime.sendNativeMessage(NATIVE_HOST_NAME, payload);
    return response ?? { ok: false, error: "Empty response from native host" };
  } catch (err) {
    return {
      ok: false,
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

async function flashBadge(text, color) {
  try {
    await chrome.action.setBadgeBackgroundColor({ color });
    await chrome.action.setBadgeText({ text });
    await chrome.alarms.create(CLEAR_BADGE_ALARM, { delayInMinutes: 0.1 });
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

chrome.downloads.onCreated.addListener(async (item) => {
  const targetUrl = item.finalUrl || item.url;
  if (!isHttpUrl(targetUrl)) {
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

  const settings = await getSettings();
  if (!settings.enabled) {
    if (pausedByUs) {
      try { await chrome.downloads.resume(item.id); } catch {}
    }
    return;
  }

  const minBytes = settings.minSizeMB * 1024 * 1024;
  if (item.totalBytes > 0 && item.totalBytes < minBytes) {
    if (pausedByUs) {
      try { await chrome.downloads.resume(item.id); } catch {}
    }
    return;
  }

  const cookies = await gatherCookies(targetUrl);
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
    try {
      await chrome.downloads.cancel(item.id);
      await chrome.downloads.erase({ id: item.id });
    } catch {
      // Download may already have finished before cancel.
    }
    await flashBadge("OK", "#059669");
  } else if (pausedByUs) {
    // Native host unavailable: resume Chrome's download cleanly as fallback.
    try {
      await chrome.downloads.resume(item.id);
    } catch {}
  }
});

chrome.contextMenus.onClicked.addListener(async (info) => {
  if (info.menuItemId !== CONTEXT_MENU_ID || !isHttpUrl(info.linkUrl)) {
    return;
  }

  const cookies = await gatherCookies(info.linkUrl);
  const resp = await sendNative({
    cmd: "add_download",
    url: info.linkUrl,
    filename: null,
    referrer: info.pageUrl || null,
    user_agent: navigator.userAgent || null,
    cookies,
  });

  if (resp && resp.ok === true) {
    await flashBadge("OK", "#059669");
  } else {
    await flashBadge("ERR", "#dc2626");
  }
});

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (message && message.type === "ping") {
    (async () => {
      const resp = await sendNative({ cmd: "ping" });
      sendResponse(resp);
    })();
    return true;
  }
  return false;
});

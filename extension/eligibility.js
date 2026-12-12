// Download interception decision shared by the MV3 service worker and the Node unit test.
// Keeping this pure lets the worker decide before pausing a Chrome download: pausing and
// resuming a non-resumable or single-use-token download breaks it even when LeanGet ignores it.
(function (root) {
  "use strict";

  function normalizeHost(rawUrl) {
    try {
      return new URL(rawUrl).hostname.replace(/^www\./i, "").toLowerCase();
    } catch {
      return "";
    }
  }

  // `settings === null` means the worker has not loaded settings yet (cold start). In that case
  // the download is paused defensively and the caller re-checks after loading them.
  function sameUrl(a, b) {
    if (!a || !b) return false;
    try {
      const left = new URL(a);
      const right = new URL(b);
      left.hash = "";
      right.hash = "";
      return left.toString() === right.toString();
    } catch {
      return a === b;
    }
  }

  // Alt+Click bypass is bound to the tab and the exact link that was
  // clicked: a download in another tab, or a different URL in the same
  // tab, inside the window is still intercepted.
  function altBypassApplies({ altBypass, tabId, targetUrl, downloadUrl, now }) {
    if (!altBypass || typeof now !== "number" || now >= altBypass.until) return false;
    if (typeof tabId !== "number" || tabId < 0 || altBypass.tabId !== tabId) return false;
    return sameUrl(altBypass.url, targetUrl) || sameUrl(altBypass.url, downloadUrl);
  }

  function shouldIntercept({ settings, targetUrl, downloadUrl, referrer, totalBytes, now, altBypass, tabId }) {
    if (altBypassApplies({ altBypass, tabId, targetUrl, downloadUrl, now })) {
      return false;
    }
    if (settings === null || settings === undefined) {
      return true;
    }
    if (!settings.enabled) {
      return false;
    }
    const disabledSites = Array.isArray(settings.disabledSites) ? settings.disabledSites : [];
    const referrerHost = normalizeHost(referrer || "");
    const targetHost = normalizeHost(targetUrl || "");
    if (
      (referrerHost && disabledSites.includes(referrerHost)) ||
      (targetHost && disabledSites.includes(targetHost))
    ) {
      return false;
    }
    const minBytes = Math.max(0, Number(settings.minSizeMB) || 0) * 1024 * 1024;
    // Unknown size (0, e.g. chunked) is intercepted; only known-small downloads are skipped.
    if (typeof totalBytes === "number" && totalBytes > 0 && totalBytes < minBytes) {
      return false;
    }
    return true;
  }

  const api = { normalizeHost, shouldIntercept, altBypassApplies };
  root.LeanGetEligibility = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

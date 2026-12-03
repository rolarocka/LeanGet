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
  function shouldIntercept({ settings, targetUrl, referrer, totalBytes, now, altBypassUntil }) {
    if (typeof now === "number" && typeof altBypassUntil === "number" && now < altBypassUntil) {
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

  const api = { normalizeHost, shouldIntercept };
  root.LeanGetEligibility = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

// Message-sender check shared by the MV3 service worker and the Node unit test.
(function (root) {
  "use strict";

  // Content scripts run inside web page renderers, so only extension pages (the popup) may ask
  // for cookies or queue downloads. A compromised page renderer can at most trigger the
  // Alt+Click bypass.
  function isExtensionPage(sender, runtimeId, extensionBaseUrl) {
    if (
      !sender ||
      sender.id !== runtimeId ||
      sender.tab ||
      typeof sender.url !== "string" ||
      typeof extensionBaseUrl !== "string"
    ) {
      return false;
    }
    // Only the popup itself, not any extension page (options/about pages or a
    // future page must not inherit cookie/batch rights). A query/fragment on
    // the popup URL is fine; a different path that merely starts with
    // "popup.html" (popup.html.evil, popup.html/…) is not.
    const popupUrl = `${extensionBaseUrl}popup.html`;
    return (
      sender.url === popupUrl ||
      sender.url.startsWith(`${popupUrl}?`) ||
      sender.url.startsWith(`${popupUrl}#`)
    );
  }

  // Our own extension in any context (including our content scripts, which carry a tab).
  // Used for messages that a content script legitimately sends (Alt+Click bypass) where the
  // stricter popup-only check above must not apply; another extension is still refused.
  function isOwnExtensionSender(sender, runtimeId) {
    return !!sender && sender.id === runtimeId;
  }

  root.LeanGetSender = { isExtensionPage, isOwnExtensionSender };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = { isExtensionPage, isOwnExtensionSender };
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

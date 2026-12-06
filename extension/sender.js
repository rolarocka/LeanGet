// Message-sender check shared by the MV3 service worker and the Node unit test.
(function (root) {
  "use strict";

  // Content scripts run inside web page renderers, so only extension pages (the popup) may ask
  // for cookies or queue downloads. A compromised page renderer can at most trigger the
  // Alt+Click bypass.
  function isExtensionPage(sender, runtimeId, extensionBaseUrl) {
    return (
      !!sender &&
      sender.id === runtimeId &&
      !sender.tab &&
      typeof sender.url === "string" &&
      sender.url.startsWith(extensionBaseUrl)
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

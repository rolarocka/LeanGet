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

  root.LeanGetSender = { isExtensionPage };
  if (typeof module !== "undefined" && module.exports) {
    module.exports = { isExtensionPage };
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

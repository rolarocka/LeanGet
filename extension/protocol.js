// Message protocol shared by the MV3 service worker, the popup and the Node unit test.
(function (root) {
  "use strict";

  // Must match `IPC_PROTOCOL_VERSION` in src/io/ipc.rs. Bump both only for an incompatible change.
  const PROTOCOL_VERSION = 1;

  // Every request carries the protocol it speaks, so a newer extension never gets half-understood.
  function withVersion(payload) {
    return Object.assign({}, payload, { v: PROTOCOL_VERSION });
  }

  // Popup status line for a ping reply. Apps before 0.1.5 answer without `protocol`.
  function describeHost(resp) {
    if (!resp || resp.ok !== true) {
      const error = resp && typeof resp.error === "string" ? resp.error : "";
      if (error.includes("Update LeanGet")) {
        return { text: "Update LeanGet", cls: "status warn", title: error };
      }
      return { text: "Host offline", cls: "status err", title: error };
    }
    const version = typeof resp.app_version === "string" ? resp.app_version : "";
    if (typeof resp.protocol !== "number") {
      return {
        text: "Connected · update LeanGet",
        cls: "status warn",
        title: "This LeanGet is older than the extension. Downloads work; update LeanGet for the newest features.",
      };
    }
    return {
      text: version ? `Connected · ${version}` : "Connected",
      cls: "status ok",
      title: "",
    };
  }

  const api = { PROTOCOL_VERSION, withVersion, describeHost };
  root.LeanGetProtocol = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

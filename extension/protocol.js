// Message protocol shared by the MV3 service worker, the popup and the Node unit test.
(function (root) {
  "use strict";

  // Must match `IPC_PROTOCOL_VERSION` in src/io/ipc.rs. Bump both only for an incompatible change.
  const PROTOCOL_VERSION = 1;

  // Every request carries the protocol it speaks, so a newer extension never gets half-understood.
  function withVersion(payload) {
    return Object.assign({}, payload, { v: PROTOCOL_VERSION });
  }

  // LG-R19-002: host-supplied text (error / app_version) is untrusted display
  // input. Strip C0/C1 controls plus the bidi/zero-width classes mirrored from
  // `sanitized_tag_for_display` in src/core/update.rs, then cap at 200 chars so
  // neither `title` nor a version-bearing `text` can smuggle overrides or blow
  // out the popup layout.
  const HOST_TEXT_MAX_CHARS = 200;
  function sanitizeHostText(raw) {
    if (typeof raw !== "string") return "";
    return raw
      .replace(/[\u0000-\u001f\u007f-\u009f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g, "")
      .slice(0, HOST_TEXT_MAX_CHARS);
  }

  // True when the answering app speaks a protocol newer than this extension:
  // its replies must not be presented (or acted on) as if they were current.
  function protocolTooNew(resp) {
    return Boolean(resp) && typeof resp.protocol === "number" && Number.isInteger(resp.protocol) && resp.protocol > PROTOCOL_VERSION;
  }

  // Popup status line for a ping reply. Apps before 0.1.5 answer without `protocol`.
  function describeHost(resp) {
    if (protocolTooNew(resp)) {
      return {
        text: "Update extension",
        cls: "status warn",
        title: `This LeanGet speaks protocol ${resp.protocol}, newer than this extension (${PROTOCOL_VERSION}). Update the browser extension.`,
      };
    }
    if (!resp || resp.ok !== true) {
      const error = sanitizeHostText(resp && typeof resp.error === "string" ? resp.error : "");
      if (error.toLowerCase().includes("update leanget")) {
        return { text: "Update LeanGet", cls: "status warn", title: error };
      }
      return { text: "Host offline", cls: "status err", title: error };
    }
    const version = sanitizeHostText(resp.app_version);
    const protocol = resp.protocol;
    // A clean "Connected" needs a plausible protocol this extension speaks: an
    // integer in [1, PROTOCOL_VERSION]. Anything else is a warn, never clean.
    if (typeof protocol !== "number" || !Number.isInteger(protocol) || protocol < 1) {
      // Missing (pre-0.1.5), zero, negative or fractional: older/unknown host.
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

  // An exchange timeout is ambiguous: the native host process was started, the
  // request may already have been handed over the pipe and queued by LeanGet
  // before the reply timed out. Connect/discovery failures reject at once with
  // nothing dispatched, so they are definitive. `background.js` tags only its
  // own timer expiry (never a `sendNativeMessage` rejection) with these flags.
  function isAmbiguousExchangeTimeout(resp) {
    return !!(
      resp &&
      resp.ok !== true &&
      (resp.ambiguous === true || resp.exchangeTimeout === true)
    );
  }

  // Pure resume decision for a browser download `background.js` paused while
  // asking the host: resume Chrome's copy only on a definitive failure (nothing
  // was dispatched, so Chrome must take over). On an ambiguous exchange timeout
  // LeanGet MAY already own the download — resuming would double-queue it — so
  // leave the download paused for the user to check. A confirmed handoff (or a
  // successful reply) never resumes either.
  function shouldResumePausedDownload(resp, handedOff) {
    if (handedOff) return false;
    if (resp && resp.ok === true) return false;
    if (isAmbiguousExchangeTimeout(resp)) return false;
    return true;
  }

  const api = { PROTOCOL_VERSION, withVersion, describeHost, protocolTooNew, isAmbiguousExchangeTimeout, shouldResumePausedDownload };
  root.LeanGetProtocol = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

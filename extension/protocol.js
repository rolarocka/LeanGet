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
    // Cap by code point, not UTF-16 unit: slicing at 200 units could
    // split a surrogate pair and leave a lone surrogate in the title.
    return Array.from(
      raw.replace(
        /[\u0000-\u001f\u007f-\u009f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g,
        ""
      )
    )
      .slice(0, HOST_TEXT_MAX_CHARS)
      .join("");
  }

  // True when the answering app speaks a protocol newer than this extension:
  // its replies must not be presented (or acted on) as if they were current.
  // Strictly typed: a string/float protocol is never "newer", it is invalid.
  function protocolTooNew(resp) {
    return Boolean(resp) && typeof resp.protocol === "number" && Number.isInteger(resp.protocol) && resp.protocol > PROTOCOL_VERSION;
  }

  // True when a reply carries a `protocol` field that is not a plausible
  // version at all: a string ("1", "2"), a float (1.5), 0, a negative, NaN,
  // null or a boolean. Such a reply must be rejected, never acted on as a
  // current-protocol success. A *missing* field is not invalid: apps before
  // 0.1.5 answer without `protocol` and stay usable (describeHost warns).
  function protocolInvalid(resp) {
    if (!resp || resp.protocol === undefined) return false;
    return typeof resp.protocol !== "number" || !Number.isInteger(resp.protocol) || resp.protocol < 1;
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
    // A clean "Connected" needs a plausible protocol this extension speaks: an
    // integer in [1, PROTOCOL_VERSION]. Anything else is a warn, never clean.
    if (resp.protocol === undefined || protocolInvalid(resp)) {
      // Missing (pre-0.1.5), string, zero, negative or fractional: older/unknown host.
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

  // A native reply must be a plain object with a boolean `ok`; anything else
  // (array, string, ok:"yes") is malformed and must never be acted on as a
  // success. Counts, when present, are non-negative integers.
  function isWellFormedResponse(resp) {
    if (!resp || typeof resp !== "object" || Array.isArray(resp)) return false;
    if (typeof resp.ok !== "boolean") return false;
    if (resp.error !== undefined && resp.error !== null && typeof resp.error !== "string") return false;
    for (const key of ["added", "failed", "already_queued_count", "alreadyQueuedCount"]) {
      const value = resp[key];
      if (value !== undefined && (!Number.isInteger(value) || value < 0)) return false;
    }
    return true;
  }

  // Recovery notice for an ambiguous handoff: the browser download stays
  // paused (never blindly resent or resumed), so the popup must tell the
  // user exactly where to check and how to recover manually.
  function ambiguousHandoffNotice(resp, filename) {
    if (!isAmbiguousExchangeTimeout(resp)) return "";
    const name = sanitizeHostText(typeof filename === "string" ? filename : "");
    const what = name ? `“${name}”` : "A download";
    return `${what} may already be queued in LeanGet, so the browser copy stays paused. Check LeanGet first; if it is not there, resume it manually in the browser downloads list.`;
  }

  const NATIVE_MESSAGE_CAP_BYTES = 256 * 1024;
  // Single-message precheck: a payload over the native/pipe cap must be
  // shrunk BEFORE dispatch (dropping cookies first, then referrer/UA, then
  // capping the filename) or refused definitively — sending it anyway earns
  // a host error after dispatch, which reads as ambiguous and strands the
  // paused Chrome download. Returns the fitted payload, or null when even
  // the bare URL cannot fit.
  function fitNativePayload(payload, capBytes = NATIVE_MESSAGE_CAP_BYTES) {
    const encoder = new TextEncoder();
    const size = (value) => encoder.encode(JSON.stringify(value)).length;
    let fitted = { ...payload };
    if (typeof fitted.filename === "string" && fitted.filename.length > 1024) {
      fitted.filename = Array.from(fitted.filename).slice(0, 1024).join("");
    }
    if (size(fitted) <= capBytes) return fitted;
    for (const key of ["cookies", "referrer", "user_agent", "filename"]) {
      if (fitted[key] !== undefined && fitted[key] !== null) {
        fitted = { ...fitted, [key]: null };
        if (size(fitted) <= capBytes) return fitted;
      }
    }
    return null;
  }

  const api = { PROTOCOL_VERSION, withVersion, describeHost, protocolTooNew, protocolInvalid, isAmbiguousExchangeTimeout, ambiguousHandoffNotice, shouldResumePausedDownload, isWellFormedResponse, fitNativePayload, NATIVE_MESSAGE_CAP_BYTES };
  root.LeanGetProtocol = api;
  if (typeof module !== "undefined" && module.exports) {
    module.exports = api;
  }
})(typeof globalThis !== "undefined" ? globalThis : this);

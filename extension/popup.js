const DEFAULT_SETTINGS = {
  enabled: true,
  badgeFeedback: true,
  minSizeMB: 1,
  disabledSites: [],
};

function normalizeHost(rawUrl) {
  try {
    const u = new URL(rawUrl);
    if (u.protocol !== "http:" && u.protocol !== "https:") return "";
    return u.hostname.replace(/\.+$/, "").replace(/^www\./i, "").toLowerCase();
  } catch {
    return "";
  }
}

// LG-R17-007: the badge reset goes through the service worker, which runs it
// inside the same serialized chain as its flashes — a direct popup write could
// be overwritten by a flash read-modify-write already in flight. The direct
// writes below are a fallback ONLY for when `sendMessage` fails (no ack): the
// SW is unreachable while the popup is open only in rare teardown cases, and
// opening the popup normally wakes the worker so the message lands.
async function resetBadgeThroughWorker() {
  try {
    const resp = await chrome.runtime.sendMessage({ type: "reset_badge" });
    if (resp && resp.ok === true) return;
  } catch {
    // Fall through to the direct-write fallback.
  }
  try {
    await chrome.storage.session.set({ badgeCount: 0 });
  } catch {
    // Ignore session reset errors.
  }
  try {
    await chrome.action.setTitle({ title: "LeanGet" });
  } catch {
    // Ignore badge title reset errors.
  }
  try {
    await chrome.action.setBadgeText({ text: "" });
  } catch {
    // Ignore badge clear errors.
  }
}

async function initPopup() {
  const enabledEl = document.getElementById("enabled");
  const badgeFeedbackEl = document.getElementById("badge-feedback");
  const minSizeEl = document.getElementById("min-size");
  const minSizeHintEl = document.getElementById("min-size-hint");
  const siteRowEl = document.getElementById("site-row");
  const siteLabelEl = document.getElementById("site-label");
  const siteDisabledEl = document.getElementById("site-disabled");
  const hostStatusEl = document.getElementById("host-status");
  const extIdEl = document.getElementById("ext-id");
  const copyIdBtn = document.getElementById("copy-id");

  // Opening the popup acknowledges the queued downloads: reset the session
  // counter via the worker (LG-R17-007), serialized against in-flight flashes.
  await resetBadgeThroughWorker();

  extIdEl.textContent = chrome.runtime.id;

  const settings = await chrome.storage.local.get(DEFAULT_SETTINGS);
  enabledEl.checked = Boolean(settings.enabled);
  badgeFeedbackEl.checked = settings.badgeFeedback !== false;
  // LG-R18-008: an invalid stored value shows the shared default (1 MB), never a
  // silent 0, and says so; `lastValidMinSizeMB` is what a rejected edit reverts to.
  const storedMinSize = resolveMinSizeInput(settings.minSizeMB);
  let lastValidMinSizeMB = storedMinSize.ok ? storedMinSize.value : DEFAULT_SETTINGS.minSizeMB;
  minSizeEl.value = String(lastValidMinSizeMB);
  if (!storedMinSize.ok && minSizeHintEl) {
    minSizeHintEl.textContent = `Stored min size was invalid — showing ${DEFAULT_SETTINGS.minSizeMB} MB.`;
    minSizeHintEl.style.display = "block";
  }

  enabledEl.addEventListener("change", async () => {
    await chrome.storage.local.set({ enabled: enabledEl.checked });
  });

  badgeFeedbackEl.addEventListener("change", async () => {
    await chrome.storage.local.set({ badgeFeedback: badgeFeedbackEl.checked });
    if (!badgeFeedbackEl.checked) {
      // Off means no counter and no flashes: clear any live badge right away
      // (through the worker chain like the popup-open reset, LG-R17-007).
      await resetBadgeThroughWorker();
    }
  });

  minSizeEl.addEventListener("change", async () => {
    // LG-R18-008: reject non-finite/negative/over-cap instead of storing silent 0.
    // The previous valid value stays stored and is restored into the field; the
    // hint names the accepted range (cap from eligibility.js, the shared parser).
    const resolved = resolveMinSizeInput(minSizeEl.value);
    if (!resolved.ok) {
      minSizeEl.value = String(lastValidMinSizeMB);
      if (minSizeHintEl) {
        minSizeHintEl.textContent = resolved.hint;
        minSizeHintEl.style.display = "block";
      }
      return;
    }
    lastValidMinSizeMB = resolved.value;
    minSizeEl.value = String(resolved.value);
    if (minSizeHintEl) {
      minSizeHintEl.textContent = "";
      minSizeHintEl.style.display = "none";
    }
    await chrome.storage.local.set({ minSizeMB: resolved.value });
  });

  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    const siteHost = tab && tab.url ? normalizeHost(tab.url) : "";
    if (siteHost) {
      const currentList = Array.isArray(settings.disabledSites) ? settings.disabledSites : [];
      siteRowEl.style.display = "flex";
      siteLabelEl.textContent = `Pause on ${siteHost}`;
      siteDisabledEl.checked = currentList.includes(siteHost);
      siteDisabledEl.addEventListener("change", async () => {
        const latest = await chrome.storage.local.get(DEFAULT_SETTINGS);
        const set = new Set(Array.isArray(latest.disabledSites) ? latest.disabledSites : []);
        if (siteDisabledEl.checked) {
          set.add(siteHost);
        } else {
          set.delete(siteHost);
        }
        await chrome.storage.local.set({ disabledSites: Array.from(set) });
        if (!siteDisabledEl.checked) {
          // Un-pausing supersedes a recorded site-paused denial: clear the
          // popup's "last download not taken" notice along with the pause.
          // LG-R17-009: this stays a direct remove (not routed through the
          // worker chain): ordering against a worker-side remember/clear is
          // last-writer-by-time, which is acceptable for a one-line notice.
          try {
            await chrome.storage.session.remove("lastDenyReason");
          } catch {
            // Ignore session-storage errors.
          }
        }
      });
    }
  } catch {
    // Ignore active-tab query errors.
  }

  copyIdBtn.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(chrome.runtime.id);
      copyIdBtn.textContent = "Copied";
    } catch {
      copyIdBtn.textContent = "Failed";
    }
  });

  let ping;
  try {
    ping = await chrome.runtime.sendMessage({ type: "ping" });
  } catch (err) {
    ping = { ok: false, error: err instanceof Error ? err.message : String(err) };
  }
  const hostState = LeanGetProtocol.describeHost(ping);
  hostStatusEl.textContent = hostState.text;
  hostStatusEl.className = hostState.cls;
  hostStatusEl.title = hostState.title;

  // UX-012: one-line notice for the last download eligibility denied for a
  // user-actionable reason (site paused / RB-35), recorded by the worker.
  try {
    const denyEl = document.getElementById("last-deny-status");
    const stored = await chrome.storage.session.get({ lastDenyReason: "", ambiguousHandoff: "" });
    if (denyEl && stored.ambiguousHandoff) {
      denyEl.textContent = stored.ambiguousHandoff;
      denyEl.style.display = "block";
    } else if (denyEl && stored.lastDenyReason) {
      denyEl.textContent = `Last download not taken: ${stored.lastDenyReason}`;
      denyEl.style.display = "block";
    }
  } catch {
    // Ignore session-storage errors.
  }
}

const EXT_CATS = {
  archives: new Set(["zip", "7z", "rar", "tar", "gz", "tgz", "xz", "bz2", "zst"]),
  installers: new Set(["exe", "msi", "msix", "iso", "img", "dmg", "deb", "rpm", "appimage"]),
  media: new Set(["mp4", "mkv", "webm", "mov", "mp3", "flac", "wav", "ogg", "m4a", "png", "jpg", "jpeg", "webp", "gif", "svg"]),
  docs: new Set(["pdf", "epub", "docx", "xlsx", "pptx", "csv", "txt", "md"]),
};

function matchesCategory(ext, cat) {
  if (cat === "all") return true;
  const set = EXT_CATS[cat];
  return Boolean(set && set.has(ext));
}

function matchesPattern(entry, rawFilter) {
  const q = rawFilter.trim().toLowerCase();
  if (!q) return true;
  const hay = `${entry.label} ${entry.url}`.toLowerCase();
  if (q.startsWith("*.")) {
    return entry.ext === q.slice(2) || entry.url.toLowerCase().includes(q.slice(1));
  }
  return hay.includes(q);
}

// --- Pure status helpers (unit-tested in popup.test.js) ---

const MAX_RENDER_LINKS = 200;

// LG-R18-008: popup-side view of the shared eligibility.js parser. Returns
// { ok:true, value } for a valid entry, or { ok:false, value:null, hint } with the
// visible rejection text. Without eligibility.js loaded (Node tests that only stub
// protocol.js) every input resolves invalid rather than silently becoming 0.
function resolveMinSizeInput(raw) {
  const api = typeof LeanGetEligibility !== "undefined" ? LeanGetEligibility : null;
  const max = api && typeof api.MAX_MIN_SIZE_MB === "number" ? api.MAX_MIN_SIZE_MB : 10240;
  const parsed = api ? api.parseMinSizeMB(raw) : null;
  if (parsed === null) {
    return {
      ok: false,
      value: null,
      hint: `Enter a number from 0 to ${max} MB — keeping the previous value.`,
    };
  }
  return { ok: true, value: parsed, hint: "" };
}

function formatSendLabel(visibleSelected, totalSelected) {
  return visibleSelected === totalSelected
    ? `Send (${totalSelected})`
    : `Send (${visibleSelected} visible · ${totalSelected} total)`;
}

// "Queued X of Y (Z local/private skipped, W over 200 cap skipped)" — the skipped
// parenthetical appears only for the kinds that actually dropped items. Y counts
// everything the send was asked to take (attempted + router-dropped), so the
// denominator stays honest when the router pre-filtered the batch.
function formatQueuedText(accepted, attemptedTotal, resp) {
  const droppedLocal =
    resp && typeof resp.droppedLocal === "number" && resp.droppedLocal > 0 ? resp.droppedLocal : 0;
  const droppedOverCap =
    resp && typeof resp.droppedOverCap === "number" && resp.droppedOverCap > 0
      ? resp.droppedOverCap
      : 0;
  if (droppedLocal === 0 && droppedOverCap === 0) {
    return `Queued ${accepted} of ${attemptedTotal} downloads in LeanGet.`;
  }
  const skipped = [];
  if (droppedLocal > 0) skipped.push(`${droppedLocal} local/private skipped`);
  if (droppedOverCap > 0) skipped.push(`${droppedOverCap} over 200 cap skipped`);
  return `Queued ${accepted} of ${attemptedTotal + droppedLocal + droppedOverCap} (${skipped.join(", ")})`;
}

// UX-012: host-caused send failures read as the protocol.js host text
// ("Update LeanGet" / "Host offline") instead of a bare error string; anything
// else (e.g. "No valid HTTP/HTTPS URLs selected") keeps the caller's fallback.
function hostFailureStatusText(resp, fallback) {
  const error = resp && typeof resp.error === "string" ? resp.error : "";
  const looksHost =
    error.includes("Update LeanGet") ||
    /timed out|native|host|empty response|receiving end|connection/i.test(error);
  if (looksHost && typeof LeanGetProtocol !== "undefined") {
    const hostState = LeanGetProtocol.describeHost(resp);
    if (hostState && hostState.text) {
      // R15 P3: when the error already starts with the host text (e.g. "Update
      // LeanGet to continue"), show it once instead of "Update LeanGet: Update ...".
      if (error.startsWith(hostState.text)) return error;
      return `${hostState.text}: ${error}`;
    }
  }
  return fallback;
}

async function initBatchGrabber(activeTab) {
  const scanBtn = document.getElementById("scan-links");
  const panelEl = document.getElementById("grab-panel");
  const chipsEl = document.getElementById("grab-chips");
  const filterEl = document.getElementById("grab-filter");
  const listEl = document.getElementById("grab-list");
  const statusEl = document.getElementById("grab-status");
  const allBtn = document.getElementById("grab-all");
  const noneBtn = document.getElementById("grab-none");
  const sendBtn = document.getElementById("grab-send");

  let collected = [];
  let selected = new Set();
  let activeCat = "all";
  let sending = false;

  function visibleLinks() {
    const q = filterEl.value || "";
    return collected.filter((l) => matchesCategory(l.ext, activeCat) && matchesPattern(l, q));
  }

  function updateSendLabel() {
    const visibleSelected = visibleLinks().filter((l) => selected.has(l.url)).length;
    sendBtn.textContent = formatSendLabel(visibleSelected, selected.size);
  }

  function renderLinks() {
    listEl.textContent = "";
    const items = visibleLinks();
    const rendered = items.slice(0, MAX_RENDER_LINKS);
    for (const item of rendered) {
      const row = document.createElement("label");
      row.className = "grab-item";
      const cb = document.createElement("input");
      cb.type = "checkbox";
      cb.checked = selected.has(item.url);
      cb.addEventListener("change", () => {
        if (cb.checked) selected.add(item.url);
        else selected.delete(item.url);
        updateSendLabel();
      });
      const text = document.createElement("span");
      text.title = item.url.slice(0, 4096);
      text.textContent = item.label || item.url;
      row.appendChild(cb);
      row.appendChild(text);
      listEl.appendChild(row);
    }
    if (items.length > MAX_RENDER_LINKS) {
      const more = document.createElement("div");
      more.className = "grab-item";
      more.textContent = `+${items.length - MAX_RENDER_LINKS} more`;
      listEl.appendChild(more);
    }
    updateSendLabel();
  }

  chipsEl.addEventListener("click", (e) => {
    const btn = e.target.closest("button[data-cat]");
    if (!btn) return;
    activeCat = btn.getAttribute("data-cat") || "all";
    for (const chip of chipsEl.querySelectorAll("button[data-cat]")) {
      chip.classList.toggle("active", chip === btn);
    }
    renderLinks();
  });

  filterEl.addEventListener("input", renderLinks);

  allBtn.addEventListener("click", () => {
    for (const item of visibleLinks()) selected.add(item.url);
    renderLinks();
  });

  noneBtn.addEventListener("click", () => {
    for (const item of visibleLinks()) selected.delete(item.url);
    renderLinks();
  });

  scanBtn.addEventListener("click", async () => {
    if (!activeTab || typeof activeTab.id !== "number") {
      statusEl.textContent = "Open an HTTP/HTTPS page to scan.";
      return;
    }
    statusEl.className = "status";
    statusEl.textContent = "Scanning page…";
    try {
      const resp = await chrome.tabs.sendMessage(activeTab.id, { type: "collect_links" });
      // The content-script reply is page-influenced input: keep only
      // well-formed, bounded entries (string http(s) URL, capped label/name).
      collected = (Array.isArray(resp?.links) ? resp.links : [])
        .filter(
          (l) =>
            !!l &&
            typeof l === "object" &&
            typeof l.url === "string" &&
            l.url.length <= 32768 &&
            /^https?:\/\//i.test(l.url)
        )
        .slice(0, MAX_RENDER_LINKS)
        .map((l) => ({
          url: l.url,
          label: typeof l.label === "string" ? Array.from(l.label).slice(0, 200).join("") : "",
          ext: typeof l.ext === "string" ? l.ext.slice(0, 16).toLowerCase() : "",
          name: typeof l.name === "string" ? Array.from(l.name).slice(0, 1024).join("") : "",
        }));
      if (collected.length === 0) {
        panelEl.style.display = "none";
        statusEl.textContent = "No downloadable HTTP/HTTPS links found.";
        return;
      }
      selected = new Set(
        collected.filter((l) => EXT_CATS.archives.has(l.ext) || EXT_CATS.installers.has(l.ext)).map((l) => l.url)
      );
      panelEl.style.display = "block";
      statusEl.textContent = `Found ${collected.length} unique links.`;
      renderLinks();
    } catch {
      statusEl.textContent = "Reload the tab or check site access to scan links.";
    }
  });

  sendBtn.addEventListener("click", async () => {
    if (sending || selected.size === 0) return;
    sending = true;
    sendBtn.disabled = true;
    statusEl.className = "status";
    try {
      const chosen = collected
        .filter((l) => selected.has(l.url))
        .map((l) => ({ url: l.url, filename: l.name || null }));
      statusEl.textContent = `Queueing ${chosen.length} downloads…`;
      const resp = await chrome.runtime.sendMessage({
        type: "add_batch",
        items: chosen,
        tabId: activeTab?.id,
        incognito: activeTab?.incognito,
        referrer: activeTab?.url || null,
      });
      // LG-R15-006: name the already-queued share instead of counting it
      // silently as freshly queued. Computed once per handler; both the
      // ok:true and ok:false branches below append the suffix.
      const alreadyQueued =
        typeof resp?.alreadyQueuedCount === "number" && Number.isFinite(resp?.alreadyQueuedCount)
          ? Math.min(chosen.length, Math.max(0, Math.floor(resp.alreadyQueuedCount)))
          : 0;
      const alreadySuffix = alreadyQueued > 0 ? ` (${alreadyQueued} already queued)` : "";
      if (resp && resp.ok === true) {
        const total =
          typeof resp.count === "number" && Number.isFinite(resp.count)
            ? Math.min(chosen.length, Math.max(0, Math.floor(resp.count)))
            : chosen.length;
        const accepted =
          typeof resp.accepted === "number" && Number.isFinite(resp.accepted)
            ? Math.min(total, Math.max(0, Math.floor(resp.accepted)))
            : total;
        const hasDrops =
          (typeof resp.droppedLocal === "number" && resp.droppedLocal > 0) ||
          (typeof resp.droppedOverCap === "number" && resp.droppedOverCap > 0);
        if (accepted < total) {
          statusEl.className = "status err";
          // Mirror the ok:false path: deselect exactly the queued URLs so "Send"
          // again completes only the missing rest instead of re-queueing accepted ones.
          const queued = Array.isArray(resp.queuedUrls) ? resp.queuedUrls : [];
          for (const url of queued) selected.delete(url);
          if (queued.length > 0) renderLinks();
          const base = formatQueuedText(accepted, total, resp);
          statusEl.textContent = `${base}${alreadySuffix}${resp.error ? ` ${resp.error}` : ""}`;
        } else if (alreadyQueued > 0 && alreadyQueued >= accepted && !hasDrops) {
          // LG-R15-006 pure dedup: nothing fresh landed and the router dropped
          // nothing, so name the already-queued outcome neutrally instead of
          // a green "Queued" bump. When drops>0 too, the hasDrops branch
          // below wins (formatQueuedText + already suffix) so the drop
          // counts stay visible rather than hidden behind this sentence.
          statusEl.className = "status";
          statusEl.textContent = `Already queued: ${accepted} download(s) in LeanGet.`;
        } else if (hasDrops) {
          statusEl.className = "status ok";
          statusEl.textContent = formatQueuedText(accepted, total, resp) + alreadySuffix;
        } else {
          statusEl.className = "status ok";
          statusEl.textContent = `Queued ${accepted} downloads in LeanGet.${alreadySuffix}`;
        }
      } else {
        statusEl.className = "status err";
        const queued = Array.isArray(resp?.queuedUrls) ? resp.queuedUrls : [];
        if (queued.length > 0) {
          // Leave only the missing links selected, so "Send" again completes the batch.
          for (const url of queued) selected.delete(url);
          renderLinks();
          const reported =
            typeof resp.accepted === "number" && Number.isFinite(resp.accepted)
              ? Math.min(chosen.length, Math.max(0, Math.floor(resp.accepted)))
              : queued.length;
          const base = formatQueuedText(reported, resp.count, resp);
          statusEl.textContent = `${base}${alreadySuffix}${resp.error ? ` ${resp.error}` : ""} The rest stays selected.`;
        } else {
          statusEl.textContent = hostFailureStatusText(
            resp,
            resp?.error || "Batch send failed."
          );
        }
      }
    } catch (err) {
      statusEl.className = "status err";
      const message = err instanceof Error ? err.message : String(err);
      statusEl.textContent = hostFailureStatusText(
        { ok: false, error: message },
        message || "Batch send failed."
      );
    } finally {
      sending = false;
      sendBtn.disabled = false;
    }
  });
}

if (typeof document !== "undefined") {
  document.addEventListener("DOMContentLoaded", async () => {
    await initPopup();
    try {
      const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
      await initBatchGrabber(tab);
    } catch {
      await initBatchGrabber(null);
    }
  });
}

if (typeof module !== "undefined" && module.exports) {
  module.exports = {
    MAX_RENDER_LINKS,
    formatSendLabel,
    formatQueuedText,
    hostFailureStatusText,
    matchesCategory,
    matchesPattern,
    resolveMinSizeInput,
  };
}

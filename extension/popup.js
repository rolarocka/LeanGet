const DEFAULT_SETTINGS = {
  enabled: true,
  minSizeMB: 1,
  disabledSites: [],
};

function normalizeHost(rawUrl) {
  try {
    const u = new URL(rawUrl);
    if (u.protocol !== "http:" && u.protocol !== "https:") return "";
    return u.hostname.replace(/^www\./i, "").toLowerCase();
  } catch {
    return "";
  }
}

async function initPopup() {
  const enabledEl = document.getElementById("enabled");
  const minSizeEl = document.getElementById("min-size");
  const siteRowEl = document.getElementById("site-row");
  const siteLabelEl = document.getElementById("site-label");
  const siteDisabledEl = document.getElementById("site-disabled");
  const hostStatusEl = document.getElementById("host-status");
  const extIdEl = document.getElementById("ext-id");
  const copyIdBtn = document.getElementById("copy-id");

  try {
    await chrome.action.setBadgeText({ text: "" });
  } catch {
    // Ignore badge clear errors.
  }

  extIdEl.textContent = chrome.runtime.id;

  const settings = await chrome.storage.local.get(DEFAULT_SETTINGS);
  enabledEl.checked = Boolean(settings.enabled);
  minSizeEl.value = String(settings.minSizeMB ?? 1);

  enabledEl.addEventListener("change", async () => {
    await chrome.storage.local.set({ enabled: enabledEl.checked });
  });

  minSizeEl.addEventListener("change", async () => {
    const val = Math.max(0, Number(minSizeEl.value) || 0);
    minSizeEl.value = String(val);
    await chrome.storage.local.set({ minSizeMB: val });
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

  const ping = await chrome.runtime.sendMessage({ type: "ping" });
  if (ping && ping.ok === true) {
    hostStatusEl.textContent = "Connected";
    hostStatusEl.className = "status ok";
  } else {
    hostStatusEl.textContent = "Host offline";
    hostStatusEl.className = "status err";
  }
}

document.addEventListener("DOMContentLoaded", initPopup);

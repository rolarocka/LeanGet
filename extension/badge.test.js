"use strict";

// Node tests for the session badge counter (item 106) and the background wiring
// around it. background.js/popup.js are classic scripts driven by chrome globals,
// so each scenario loads the real files into a vm context with mocked chrome APIs
// and drives the captured listeners. Run: node extension/badge.test.js
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const EXT_DIR = __dirname;
const GREEN = "#16a34a";
const RED = "#dc2626";

async function flush() {
  for (let i = 0; i < 30; i += 1) {
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
}

async function waitFor(predicate) {
  for (let i = 0; i < 200; i += 1) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  throw new Error("timed out waiting for the async response");
}

function storageArea(store) {
  return {
    get: async (keys) => {
      if (keys === null || keys === undefined) return { ...store };
      if (typeof keys === "string") return keys in store ? { [keys]: store[keys] } : {};
      const out = {};
      for (const key of Object.keys(keys)) {
        out[key] = key in store ? store[key] : keys[key];
      }
      return out;
    },
    set: async (obj) => {
      Object.assign(store, obj);
    },
    remove: async (keys) => {
      for (const key of Array.isArray(keys) ? keys : [keys]) {
        delete store[key];
      }
    },
  };
}

async function loadBackground(options = {}) {
  const env = {
    localStore: {
      enabled: true,
      badgeFeedback: true,
      minSizeMB: 1,
      disabledSites: [],
      ...(options.localStore || {}),
    },
    sessionStore: { ...(options.sessionStore || {}) },
    badge: { text: undefined, color: undefined, title: undefined },
    alarms: [],
    nativeCalls: [],
    nativeResponder: options.nativeResponder || (async () => ({ ok: true })),
    pauseCalls: [],
    resumeCalls: [],
    eraseCalls: [],
    searchCalls: [],
    pauseThrows: Boolean(options.pauseThrows),
    actionThrows: Boolean(options.actionThrows),
    searchResult: options.searchResult || [],
    cookieQueries: [],
    listeners: {},
    // LG-R17: optional scripted storage hooks (delay/fail individual calls).
    localGetHook: options.localGetHook || null,
    sessionSetHook: null,
    sessionGetHook: options.sessionGetHook || null,
  };
  const baseLocal = storageArea(env.localStore);
  const baseSession = storageArea(env.sessionStore);
  const chrome = {
    storage: {
      local: {
        get: async (keys) => (env.localGetHook ? env.localGetHook(keys) : baseLocal.get(keys)),
        set: baseLocal.set,
        remove: baseLocal.remove,
      },
      session: {
        get: async (keys) =>
          env.sessionGetHook ? env.sessionGetHook(keys) : baseSession.get(keys),
        set: async (obj) => {
          if (env.sessionSetHook) await env.sessionSetHook(obj);
          return baseSession.set(obj);
        },
        remove: baseSession.remove,
      },
      onChanged: {
        addListener(fn) {
          env.listeners.storageChanged = fn;
        },
      },
    },
    action: {
      setBadgeText: async ({ text }) => {
        env.badge.text = text;
      },
      setBadgeBackgroundColor: async ({ color }) => {
        if (env.actionThrows) throw new Error("action unavailable");
        env.badge.color = color;
      },
      setTitle: async ({ title }) => {
        env.badge.title = title;
      },
    },
    alarms: {
      create: async (name, info) => {
        env.alarms.push({ name, info });
      },
      onAlarm: {
        addListener(fn) {
          env.listeners.alarm = fn;
        },
      },
    },
    runtime: {
      id: "testid",
      getURL: (p) => `chrome-extension://testid/${p}`,
      onInstalled: {
        addListener(fn) {
          env.listeners.installed = fn;
        },
      },
      onMessage: {
        addListener(fn) {
          env.listeners.message = fn;
        },
      },
      sendNativeMessage: async (host, payload) => {
        env.nativeCalls.push({ host, payload });
        return env.nativeResponder(payload);
      },
    },
    downloads: {
      onCreated: {
        addListener(fn) {
          env.listeners.onCreated = fn;
        },
      },
      pause: async (id) => {
        env.pauseCalls.push(id);
        if (env.pauseThrows) throw new Error("already complete");
      },
      resume: async (id) => {
        env.resumeCalls.push(id);
      },
      cancel: async () => {},
      erase: async ({ id }) => {
        env.eraseCalls.push(id);
      },
      search: async (query) => {
        env.searchCalls.push(query);
        return env.searchResult;
      },
    },
    contextMenus: {
      onClicked: {
        addListener(fn) {
          env.listeners.contextClick = fn;
        },
      },
      removeAll: async () => {},
      create: () => {},
    },
    cookies: {
      getAllCookieStores: async () => [],
      getAll: async (query) => {
        env.cookieQueries.push(query);
        return options.cookies || [{ name: "sid", value: "1", secure: false }];
      },
    },
    tabs: {
      get: async () => {
        throw new Error("no such tab");
      },
    },
  };
  const sandbox = {
    console,
    chrome,
    navigator: { userAgent: "UA-test" },
    URL,
    TextEncoder,
    setTimeout,
    clearTimeout,
    importScripts: (...files) => {
      for (const file of files) {
        vm.runInContext(fs.readFileSync(path.join(EXT_DIR, file), "utf8"), sandbox, {
          filename: file,
        });
      }
    },
  };
  vm.createContext(sandbox);
  vm.runInContext(fs.readFileSync(path.join(EXT_DIR, "background.js"), "utf8"), sandbox, {
    filename: "background.js",
  });
  await flush();
  env.chrome = chrome;
  return env;
}

function downloadItem(id) {
  return {
    id,
    url: "https://example.com/a.zip",
    finalUrl: "https://example.com/a.zip",
    filename: "C:\\dl\\a.zip",
    state: "in_progress",
    totalBytes: 3 * 1024 * 1024,
    referrer: "https://example.com/page",
    tabId: 5,
    incognito: false,
  };
}

const contextInfo = {
  menuItemId: "leanget-download-link",
  linkUrl: "https://example.com/b.zip",
  pageUrl: "https://example.com/page",
};
const popupSender = { id: "testid", url: "chrome-extension://testid/popup.html" };

async function loadPopup(options = {}) {
  const env = {
    localStore: {
      enabled: true,
      badgeFeedback: true,
      minSizeMB: 1,
      disabledSites: [],
      ...(options.localStore || {}),
    },
    sessionStore: { ...(options.sessionStore || {}) },
    badge: { text: undefined, color: undefined, title: undefined },
    elements: {},
    domReady: null,
    messages: [],
  };
  function makeEl() {
    return {
      checked: false,
      value: "",
      textContent: "",
      className: "",
      title: "",
      style: {},
      listeners: {},
      addEventListener(type, fn) {
        this.listeners[type] = fn;
      },
      querySelectorAll() {
        return [];
      },
      appendChild() {},
      closest() {
        return null;
      },
      getAttribute() {
        return null;
      },
    };
  }
  const documentMock = {
    addEventListener(type, fn) {
      if (type === "DOMContentLoaded") env.domReady = fn;
    },
    getElementById(id) {
      if (!env.elements[id]) env.elements[id] = makeEl();
      return env.elements[id];
    },
    createElement() {
      return makeEl();
    },
  };
  const chrome = {
    storage: {
      local: storageArea(env.localStore),
      session: storageArea(env.sessionStore),
    },
    action: {
      setBadgeText: async ({ text }) => {
        env.badge.text = text;
      },
      setBadgeBackgroundColor: async ({ color }) => {
        env.badge.color = color;
      },
      setTitle: async ({ title }) => {
        env.badge.title = title;
      },
    },
    runtime: {
      id: "testid",
      sendMessage: async (msg) => {
        env.messages.push(msg);
        if (options.sendMessageImpl) return options.sendMessageImpl(msg, env);
        if (msg && msg.type === "reset_badge") {
          // Emulate the worker handling LG-R17-007's reset inside its chain.
          env.sessionStore.badgeCount = 0;
          env.badge.title = "LeanGet";
          env.badge.text = "";
          return { ok: true };
        }
        return { ok: true, protocol: 1, app_version: "0.5.1" };
      },
    },
    tabs: {
      query: async () => [{ id: 3, url: "https://example.com/page", incognito: false }],
    },
  };
  const sandbox = {
    console,
    document: documentMock,
    chrome,
    navigator: { userAgent: "UA-test", clipboard: { writeText: async () => {} } },
    URL,
    setTimeout,
    clearTimeout,
  };
  vm.createContext(sandbox);
  for (const file of ["protocol.js", "popup.js"]) {
    vm.runInContext(fs.readFileSync(path.join(EXT_DIR, file), "utf8"), sandbox, {
      filename: file,
    });
  }
  assert.ok(env.domReady, "popup.js must register DOMContentLoaded");
  return env;
}

async function main() {
  // Single downloads increment by one each; badge shows the count, title matches.
  {
    const env = await loadBackground();
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.sessionStore.badgeCount, 1);
    assert.strictEqual(env.badge.text, "1");
    assert.strictEqual(env.badge.color, GREEN);
    assert.strictEqual(env.badge.title, "LeanGet – 1 download(s) queued");
    assert.strictEqual(env.nativeCalls[0].payload.cmd, "add_download");
    assert.strictEqual(env.nativeCalls[0].payload.cookies, "sid=1");
    await env.listeners.onCreated(downloadItem(2));
    assert.strictEqual(env.sessionStore.badgeCount, 2);
    assert.strictEqual(env.badge.text, "2");
    assert.strictEqual(env.badge.title, "LeanGet – 2 download(s) queued");
    assert.ok(env.alarms.some((a) => a.name === "leanget-clear-badge"));
  }
  // The badge text caps at "99+" while the stored count (and title) keep the real N.
  {
    const env = await loadBackground({ sessionStore: { badgeCount: 99 } });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.sessionStore.badgeCount, 100);
    assert.strictEqual(env.badge.text, "99+");
    assert.strictEqual(env.badge.title, "LeanGet – 100 download(s) queued");
  }
  // Context-menu success increments; failure flashes ERR without incrementing, and the
  // alarm afterwards restores the counter badge instead of clearing it.
  {
    const env = await loadBackground();
    const tab = { id: 7, incognito: false };
    await env.listeners.contextClick(contextInfo, tab);
    assert.strictEqual(env.badge.text, "1");
    env.nativeResponder = async () => ({ ok: false, error: "host down" });
    await env.listeners.contextClick(contextInfo, tab);
    assert.strictEqual(env.badge.text, "ERR");
    assert.strictEqual(env.badge.color, RED);
    // R16 005: the host-failure title is set inside the badge operation.
    assert.strictEqual(env.badge.title, "LeanGet – Host offline");
    assert.strictEqual(env.sessionStore.badgeCount, 1);
    await env.listeners.alarm({ name: "leanget-clear-badge" });
    assert.strictEqual(env.badge.text, "1");
    assert.strictEqual(env.badge.color, GREEN);
    assert.strictEqual(env.badge.title, "LeanGet – 1 download(s) queued");
  }
  // With no queued downloads the alarm restores an empty badge.
  {
    const env = await loadBackground({
      nativeResponder: async () => ({ ok: false, error: "host down" }),
    });
    await env.listeners.contextClick(contextInfo, { id: 7, incognito: false });
    assert.strictEqual(env.badge.text, "ERR");
    await env.listeners.alarm({ name: "leanget-clear-badge" });
    assert.strictEqual(env.badge.text, "");
    // R16 005: count==0 restore also resets the title to the explicit default.
    assert.strictEqual(env.badge.title, "LeanGet");
    assert.strictEqual(env.sessionStore.badgeCount || 0, 0);
  }
  // Batch success increments by the accepted count; a partial batch increments by the
  // accepted part while flashing ERR, then the alarm restores the counter.
  {
    const env = await loadBackground({
      sessionStore: { lastDenyReason: "stale denial" },
      nativeResponder: async (payload) =>
        payload.cmd === "add_batch"
          ? { ok: true, added: payload.items.length, failed: 0 }
          : { ok: true },
    });
    let response = null;
    env.listeners.message(
      {
        type: "add_batch",
        items: [
          { url: "https://a.test/1.zip", filename: "1.zip" },
          { url: "https://b.test/2.zip", filename: "2.zip" },
        ],
        tabId: 9,
        incognito: false,
        referrer: "https://ref.test/",
      },
      popupSender,
      (value) => {
        response = value;
      }
    );
    await waitFor(() => response !== null);
    assert.strictEqual(response.ok, true);
    assert.strictEqual(response.count, 2);
    // R16 006: batch success clears the recorded denial.
    assert.strictEqual(env.sessionStore.lastDenyReason, undefined);
    assert.strictEqual(env.sessionStore.badgeCount, 2);
    assert.strictEqual(env.badge.text, "2");
    assert.strictEqual(env.badge.color, GREEN);
  }
  {
    const env = await loadBackground({
      nativeResponder: async (payload) =>
        payload.cmd === "add_batch"
          ? { ok: true, added: 1, failed: 1, error: "1 item(s) could not be queued" }
          : { ok: true },
    });
    let response = null;
    env.listeners.message(
      {
        type: "add_batch",
        items: [
          { url: "https://a.test/1.zip", filename: "1.zip" },
          { url: "https://b.test/2.zip", filename: "2.zip" },
        ],
        tabId: 9,
        incognito: false,
        referrer: "https://ref.test/",
      },
      popupSender,
      (value) => {
        response = value;
      }
    );
    await waitFor(() => response !== null);
    assert.strictEqual(response.ok, false);
    assert.strictEqual(response.accepted, 1);
    assert.strictEqual(env.badge.text, "ERR");
    assert.strictEqual(env.sessionStore.badgeCount, 1, "partial batch counts what landed");
    await env.listeners.alarm({ name: "leanget-clear-badge" });
    assert.strictEqual(env.badge.text, "1");
  }
  // badgeFeedback off: the handoff still happens, but no counter and no flash.
  {
    const env = await loadBackground({ localStore: { badgeFeedback: false } });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.nativeCalls.length, 1, "download is still handed off");
    assert.strictEqual(env.badge.text, "", "badge stays empty when feedback is off");
    assert.strictEqual(env.sessionStore.badgeCount, 0);
  }
  // Pause failure: a download Chrome already completed is neither sent nor dropped.
  {
    const env = await loadBackground({
      pauseThrows: true,
      searchResult: [{ id: 1, state: "complete" }],
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.searchCalls.length, 1);
    assert.strictEqual(env.searchCalls[0].id, 1);
    assert.strictEqual(env.nativeCalls.length, 0);
    assert.strictEqual(env.eraseCalls.length, 0);
  }
  {
    const env = await loadBackground({
      pauseThrows: true,
      searchResult: [{ id: 1, state: "in_progress" }],
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.nativeCalls.length, 1, "still-running download proceeds");
    assert.strictEqual(env.sessionStore.badgeCount, 1);
  }
  // Context menu without a tab fails closed on incognito: no cookie-store fallback.
  {
    const env = await loadBackground();
    await env.listeners.contextClick(contextInfo, undefined);
    assert.strictEqual(env.nativeCalls.length, 1);
    assert.strictEqual(env.nativeCalls[0].payload.cookies, null);
    assert.strictEqual(env.cookieQueries.length, 0, "getAll must not run fail-closed");
  }
  // A removed settings key defaults on `onChanged` like `getSettings()` (true, not false).
  {
    const env = await loadBackground();
    env.listeners.storageChanged(
      { enabled: { oldValue: true, newValue: undefined } },
      "local"
    );
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.nativeCalls.length, 1, "removed `enabled` must default to true");
  }
  {
    const env = await loadBackground();
    env.listeners.storageChanged(
      { badgeFeedback: { oldValue: true, newValue: undefined } },
      "local"
    );
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.badge.text, "1", "removed `badgeFeedback` must default to true");
  }
  // Popup open resets the counter/title/badge; toggling feedback off clears live state.
  {
    const env = await loadPopup({ sessionStore: { badgeCount: 7 } });
    env.badge.text = "7";
    await env.domReady();
    assert.strictEqual(env.sessionStore.badgeCount, 0, "popup open resets the counter");
    assert.strictEqual(env.badge.text, "");
    assert.strictEqual(env.badge.title, "LeanGet");
    assert.strictEqual(env.elements["badge-feedback"].checked, true);

    env.sessionStore.badgeCount = 3;
    env.badge.text = "3";
    const toggle = env.elements["badge-feedback"];
    toggle.checked = false;
    await toggle.listeners.change();
    assert.strictEqual(env.localStore.badgeFeedback, false);
    assert.strictEqual(env.sessionStore.badgeCount, 0);
    assert.strictEqual(env.badge.text, "");
    assert.strictEqual(env.badge.title, "LeanGet");
  }
  {
    const env = await loadPopup({ localStore: { badgeFeedback: false } });
    await env.domReady();
    assert.strictEqual(
      env.elements["badge-feedback"].checked,
      false,
      "popup checkbox reflects the stored setting"
    );
  }

  // R16 001: an ambiguous exchange timeout leaves the paused download paused
  // (LeanGet may have queued it) and flashes ERR with the "check LeanGet"
  // title; a definitive host failure resumes Chrome's copy.
  {
    const env = await loadBackground({
      nativeResponder: async () => ({
        ok: false,
        error: "Timed out waiting for LeanGet",
        ambiguous: true,
        exchangeTimeout: true,
      }),
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.deepStrictEqual(env.pauseCalls, [1]);
    assert.deepStrictEqual(env.resumeCalls, [], "ambiguous timeout must not resume");
    assert.strictEqual(env.badge.text, "ERR");
    assert.strictEqual(env.badge.title, "LeanGet – check LeanGet");
  }
  {
    const env = await loadBackground({
      nativeResponder: async () => ({
        ok: false,
        error: "Specified native messaging host not found.",
      }),
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.deepStrictEqual(env.resumeCalls, [1], "definitive failure resumes Chrome");
    assert.strictEqual(env.badge.text, "ERR");
    assert.strictEqual(env.badge.title, "LeanGet – Host offline");
  }
  // R16 006: successful auto/context handoffs clear the recorded denial.
  {
    const env = await loadBackground({ sessionStore: { lastDenyReason: "stale denial" } });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.sessionStore.lastDenyReason, undefined);
    assert.deepStrictEqual(env.resumeCalls, [], "handed-off download is dropped, not resumed");
  }
  {
    const env = await loadBackground({ sessionStore: { lastDenyReason: "stale denial" } });
    await env.listeners.contextClick(contextInfo, { id: 7, incognito: false });
    assert.strictEqual(env.sessionStore.lastDenyReason, undefined);
  }
  // R16 005: the restore alarm is scheduled even when the action calls throw.
  {
    const env = await loadBackground({ actionThrows: true });
    await env.listeners.contextClick(contextInfo, { id: 7, incognito: false });
    assert.ok(
      env.alarms.some((a) => a.name === "leanget-clear-badge"),
      "alarm must be scheduled despite the action throw"
    );
  }
  // R16 006: un-pausing a site in the popup clears the recorded denial.
  {
    const env = await loadPopup({
      localStore: { disabledSites: ["example.com"] },
      sessionStore: { lastDenyReason: "stale denial" },
    });
    await env.domReady();
    const siteToggle = env.elements["site-disabled"];
    assert.strictEqual(siteToggle.checked, true, "site starts paused");
    siteToggle.checked = false;
    await siteToggle.listeners.change();
    assert.ok(!env.localStore.disabledSites.includes("example.com"));
    assert.strictEqual(env.sessionStore.lastDenyReason, undefined);
  }

  // LG-R17-005: alt_bypass persists to session storage and survives an SW
  // restart (fresh vm globals, same session contents); eligibility re-checks
  // tab/url/expiry, so mismatched or expired records do not bypass.
  {
    const env = await loadBackground();
    env.listeners.message(
      { type: "alt_bypass", url: "https://example.com/a.zip" },
      { id: "testid", url: "https://page.test/files", tab: { id: 5, incognito: false } },
      () => {}
    );
    await flush();
    assert.strictEqual(env.sessionStore.altBypass.tabId, 5);
    assert.strictEqual(env.sessionStore.altBypass.url, "https://example.com/a.zip");
    assert.strictEqual(env.sessionStore.altBypass.pageUrl, "https://page.test/files");
    assert.strictEqual(env.sessionStore.altBypass.incognito, false);
    assert.ok(env.sessionStore.altBypass.until > Date.now());
    const restarted = await loadBackground({ sessionStore: env.sessionStore });
    await restarted.listeners.onCreated(downloadItem(1));
    assert.strictEqual(restarted.nativeCalls.length, 0, "persisted bypass honored after restart");
    assert.deepStrictEqual(restarted.pauseCalls, [], "bypassed download is never paused");
    assert.strictEqual(restarted.sessionStore.altBypass, undefined, "bypass is consumed after one use");
    // Second identical download inside the 3 s window is intercepted again.
    await restarted.listeners.onCreated(downloadItem(2));
    assert.strictEqual(restarted.nativeCalls.length, 1, "second download after consume is intercepted");
  }
  // Chromium DownloadItem omits tabId: verify bypass + one-shot consume + origin/incognito gates.
  {
    const chromeItem = (id, overrides = {}) => {
      const item = { ...downloadItem(id), referrer: "https://page.test/", incognito: false, ...overrides };
      delete item.tabId;
      return item;
    };
    const env = await loadBackground();
    env.listeners.message(
      { type: "alt_bypass", url: "https://example.com/a.zip" },
      { id: "testid", url: "https://page.test/dir/index.html", tab: { id: 5, incognito: false } },
      () => {}
    );
    await flush();
    await env.listeners.onCreated(chromeItem(10));
    assert.strictEqual(env.nativeCalls.length, 0, "Chromium item without tabId bypasses");
    assert.deepStrictEqual(env.pauseCalls, [], "Chromium bypassed item is never paused");
    assert.strictEqual(env.sessionStore.altBypass, undefined, "Chromium bypass consumed once");
    await env.listeners.onCreated(chromeItem(11));
    assert.strictEqual(env.nativeCalls.length, 1, "second identical Chromium item is intercepted");

    // Wrong incognito or wrong referrer origin must not bypass.
    for (const [label, overrides] of [
      ["incognito mismatch", { incognito: true }],
      ["referrer origin mismatch", { referrer: "https://other.test/" }],
    ]) {
      const mismatchEnv = await loadBackground({
        sessionStore: {
          altBypass: {
            tabId: 5,
            url: "https://example.com/a.zip",
            pageUrl: "https://page.test/dir/index.html",
            incognito: false,
            until: Date.now() + 3000,
          },
        },
      });
      await mismatchEnv.listeners.onCreated(chromeItem(12, overrides));
      assert.strictEqual(mismatchEnv.nativeCalls.length, 1, `${label} must be intercepted`);
    }
  }
  for (const [label, record] of [
    ["wrong tab", { tabId: 8, url: "https://example.com/a.zip", until: Date.now() + 3000 }],
    ["wrong url", { tabId: 5, url: "https://example.com/b.zip", until: Date.now() + 3000 }],
    ["expired", { tabId: 5, url: "https://example.com/a.zip", until: 1 }],
  ]) {
    const env = await loadBackground({ sessionStore: { altBypass: record } });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.nativeCalls.length, 1, `${label} record must not bypass`);
    if (label === "expired") {
      assert.strictEqual(env.sessionStore.altBypass, undefined, "expired record is dropped");
    }
  }
  // LG-R17-006: cold fallback reads go through the version guard and populate
  // the cache — the badge check then uses that cache (stored false) instead
  // of re-reading storage and defaulting from a later snapshot.
  {
    let getCalls = 0;
    const env = await loadBackground({
      localGetHook: async () => {
        getCalls += 1;
        if (getCalls === 1) throw new Error("cold read fails"); // initial refresh
        if (getCalls === 2) throw new Error("refresh fails"); // post-pause refresh
        if (getCalls === 3) {
          return { enabled: true, badgeFeedback: false, minSizeMB: 1, disabledSites: [] };
        }
        return { enabled: true, badgeFeedback: true, minSizeMB: 1, disabledSites: [] };
      },
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.nativeCalls.length, 1, "guarded fallback read still hands off");
    assert.strictEqual(env.badge.text, "", "cached badgeFeedback=false suppresses the flash");
    assert.strictEqual(env.sessionStore.badgeCount, 0);
    assert.strictEqual(getCalls, 3, "badge check must use the cached fallback read, not re-read");
  }
  // Settings never load (cold worker + storage failure): the download is
  // neither intercepted nor paused — it stays in Chrome untouched instead
  // of being paused defensively on unknown settings.
  {
    const env = await loadBackground({
      localGetHook: async () => {
        throw new Error("storage unavailable");
      },
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.deepStrictEqual(env.pauseCalls, [], "unknown settings must not pause");
    assert.strictEqual(env.nativeCalls.length, 0, "unknown settings must not intercept");
    assert.deepStrictEqual(env.resumeCalls, [], "nothing was paused, nothing to resume");
  }
  // LG-R22: a legacy string "false" for enabled stays off (Boolean("false")
  // would re-enable interception), and the persisted alt-bypass record is
  // read once per worker lifetime, not before every download.
  {
    const env = await loadBackground({ localStore: { enabled: "false" } });
    await env.listeners.onCreated(downloadItem(1));
    assert.deepStrictEqual(env.pauseCalls, [], 'stored "false" must not pause');
    assert.strictEqual(env.nativeCalls.length, 0, 'stored "false" must not intercept');
  }
  {
    let altBypassReads = 0;
    const env = await loadBackground({
      sessionGetHook: async (keys) => {
        if (keys && typeof keys === "object" && "altBypass" in keys) {
          altBypassReads += 1;
        }
        return {};
      },
    });
    await env.listeners.onCreated(downloadItem(1));
    await env.listeners.onCreated(downloadItem(2));
    assert.strictEqual(env.nativeCalls.length, 2, "both downloads handed off");
    assert.strictEqual(altBypassReads, 1, "alt-bypass session record read once");
  }
  // LG-R17-006 lock: a settings change landing during the pause (version
  // moved) is picked up before the post-pause decision.
  {
    const env = await loadBackground();
    env.chrome.downloads.pause = async (id) => {
      env.pauseCalls.push(id);
      env.localStore.enabled = false;
      env.listeners.storageChanged(
        { enabled: { oldValue: true, newValue: false } },
        "local"
      );
    };
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.nativeCalls.length, 0, "toggle-off during pause blocks the handoff");
    assert.deepStrictEqual(env.resumeCalls, [1]);
  }
  // LG-R17-007: a reset_badge message queued while a flash RMW is paused runs
  // after that flash on the same chain — final state is the reset (0).
  {
    const env = await loadBackground();
    let release;
    const gate = new Promise((resolve) => {
      release = resolve;
    });
    let armed = true;
    let entered = false;
    env.sessionSetHook = async (obj) => {
      if (armed && "badgeCount" in obj) {
        armed = false;
        entered = true;
        await gate;
      }
    };
    const flashDone = env.listeners.contextClick(contextInfo, { id: 7, incognito: false });
    await waitFor(() => entered);
    let response = null;
    env.listeners.message({ type: "reset_badge" }, popupSender, (value) => {
      response = value;
    });
    await flush();
    assert.strictEqual(response, null, "reset waits behind the in-flight flash");
    release();
    await flashDone;
    await waitFor(() => response !== null);
    assert.strictEqual(response.ok, true);
    assert.strictEqual(env.sessionStore.badgeCount, 0, "reset lands after the flash, not before");
    assert.strictEqual(env.badge.text, "");
    assert.strictEqual(env.badge.title, "LeanGet");
  }
  // LG-R17-007 popup side: reset goes via message; direct writes are only the
  // sendMessage-failure fallback.
  {
    const env = await loadPopup({ sessionStore: { badgeCount: 7 } });
    env.badge.text = "7";
    await env.domReady();
    assert.ok(
      env.messages.some((m) => m && m.type === "reset_badge"),
      "popup must reset via the reset_badge message"
    );
    assert.strictEqual(env.sessionStore.badgeCount, 0);
  }
  {
    const env = await loadPopup({
      sessionStore: { badgeCount: 7 },
      sendMessageImpl: async (msg) => {
        if (msg && msg.type === "reset_badge") throw new Error("worker unreachable");
        return { ok: true, protocol: 1, app_version: "0.5.1" };
      },
    });
    env.badge.text = "7";
    await env.domReady();
    assert.strictEqual(env.sessionStore.badgeCount, 0, "fallback direct write still resets");
    assert.strictEqual(env.badge.text, "");
    assert.strictEqual(env.badge.title, "LeanGet");
  }
  // LG-R17-009: deny-reason writes share the session-op chain — a clear queued
  // behind a paused remember wins, instead of the paused write resurrecting it.
  {
    const env = await loadBackground({ localStore: { disabledSites: ["example.com"] } });
    let release;
    const gate = new Promise((resolve) => {
      release = resolve;
    });
    let armed = true;
    let entered = false;
    env.sessionSetHook = async (obj) => {
      if (armed && "lastDenyReason" in obj) {
        armed = false;
        entered = true;
        await gate;
      }
    };
    await env.listeners.onCreated(downloadItem(1)); // site-paused denial
    await waitFor(() => entered);
    env.listeners.storageChanged(
      { disabledSites: { oldValue: ["example.com"], newValue: [] } },
      "local"
    );
    const second = env.listeners.onCreated(downloadItem(2)); // success clears the denial
    await flush();
    release();
    await second;
    await flush();
    assert.strictEqual(env.nativeCalls.length, 1, "only the second download is handed off");
    assert.strictEqual(
      env.sessionStore.lastDenyReason,
      undefined,
      "later clear wins over the paused remember write"
    );
  }
  // LG-011: gatherCookies forwards only what Chrome would send for the initiator.
  // Cross-site page: SameSite=Strict/Lax (and unspecified) are omitted, Secure None kept.
  {
    const env = await loadBackground({
      cookies: [
        { name: "strict", value: "1", sameSite: "strict", secure: true },
        { name: "lax", value: "2", sameSite: "lax", secure: true },
        { name: "unspecified", value: "9", sameSite: "unspecified", secure: false },
        { name: "none", value: "3", sameSite: "no_restriction", secure: true },
      ],
    });
    await env.listeners.onCreated({
      ...downloadItem(1),
      referrer: "https://attacker.test/page",
    });
    assert.strictEqual(env.nativeCalls.length, 1);
    assert.strictEqual(env.nativeCalls[0].payload.cookies, "none=3");
  }
  // Same-site page: Strict/Lax cookies are forwarded.
  {
    const env = await loadBackground({
      cookies: [
        { name: "strict", value: "1", sameSite: "strict", secure: true },
        { name: "lax", value: "2", sameSite: "lax", secure: true },
        { name: "none", value: "3", sameSite: "no_restriction", secure: true },
      ],
    });
    await env.listeners.onCreated(downloadItem(1)); // referrer https://example.com/page
    assert.strictEqual(env.nativeCalls[0].payload.cookies, "strict=1; lax=2; none=3");
  }
  // LG-046: an uppercase-scheme download URL is still intercepted.
  {
    const env = await loadBackground();
    await env.listeners.onCreated({
      ...downloadItem(1),
      url: "HTTPS://EXAMPLE.COM/A.ZIP",
      finalUrl: "HTTPS://EXAMPLE.COM/A.ZIP",
    });
    assert.strictEqual(env.nativeCalls.length, 1, "HTTPS:// must be recognised as http(s)");
    assert.strictEqual(env.nativeCalls[0].payload.cookies, "sid=1");
  }
  // LG-012: a newer app protocol is not acted on — the download stays in Chrome
  // (resumed, never erased) and a ping reports the failure with its protocol kept.
  {
    const env = await loadBackground({
      nativeResponder: async () => ({ ok: true, protocol: 2 }),
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.nativeCalls.length, 1, "the attempt itself still happens");
    assert.strictEqual(env.eraseCalls.length, 0, "must not drop the browser download");
    assert.deepStrictEqual(env.resumeCalls, [1], "Chrome download is resumed");
    assert.strictEqual(env.badge.text, "ERR");
    assert.strictEqual(env.sessionStore.badgeCount || 0, 0);

    let pingResponse = null;
    env.listeners.message({ type: "ping" }, popupSender, (value) => {
      pingResponse = value;
    });
    await waitFor(() => pingResponse !== null);
    assert.strictEqual(pingResponse.ok, false);
    assert.strictEqual(pingResponse.protocol, 2);
    assert.match(pingResponse.error, /update the browser extension/);
  }

  // An invalid protocol field (string here; float/0/negative are covered
  // in protocol.test.js) is rejected like a too-new one: the download
  // stays in Chrome and is resumed, never erased as handed off.
  for (const badProtocol of ["1", 1.5, 0, -1]) {
    const env = await loadBackground({
      nativeResponder: async () => ({ ok: true, protocol: badProtocol }),
    });
    await env.listeners.onCreated(downloadItem(1));
    assert.strictEqual(env.eraseCalls.length, 0, `protocol ${String(badProtocol)} must not drop the browser download`);
    assert.deepStrictEqual(env.resumeCalls, [1], `protocol ${String(badProtocol)} resumes Chrome`);
    assert.strictEqual(env.badge.text, "ERR");
  }

  console.log("badge.test.js: ok");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});

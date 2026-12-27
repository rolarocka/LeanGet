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
  };
  const chrome = {
    storage: {
      local: storageArea(env.localStore),
      session: storageArea(env.sessionStore),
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
        return [{ name: "sid", value: "1", secure: false }];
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
      sendMessage: async () => ({ ok: true, protocol: 1, app_version: "0.5.1" }),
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

  console.log("badge.test.js: ok");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});

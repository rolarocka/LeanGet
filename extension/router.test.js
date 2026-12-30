"use strict";

// Node tests for the MV3 service-worker message gate (RB-33): only the popup
// (an extension page without a tab) may ping or queue batches; the content
// script may only send alt_bypass for its own tab and http(s) URLs.
const assert = require("node:assert");

const { createRouter } = require("./router.js");
const LeanGetSender = require("./sender.js");
const { isLocalOrPrivateHost } = require("./eligibility.js");
const batchApi = require("./batch.js");

const ID = "abcdefghijklmnopabcdefghijklmnop";
const BASE = `chrome-extension://${ID}/`;
// Mirrors background.js `isHttpUrl` (LG-046): parse the URL so scheme case is irrelevant.
const isHttpUrl = (u) => {
  if (typeof u !== "string") return false;
  try {
    const p = new URL(u).protocol;
    return p === "http:" || p === "https:";
  } catch {
    return false;
  }
};

function buildRouter(overrides = {}) {
  const calls = { gather: [], native: [], badges: [], alt: [] };
  const router = createRouter({
    runtimeId: ID,
    extensionBaseUrl: BASE,
    isHttpUrl,
    isLocalOrPrivateHost,
    senderApi: LeanGetSender,
    gatherCookies: async (url, ctx) => {
      calls.gather.push({ url, ctx });
      return `c=${url}`;
    },
    sendNative: async (payload, timeout) => {
      calls.native.push({ payload, timeout });
      return { ok: true, protocol: 1 };
    },
    flashBadge: async (text, color, accepted) => {
      calls.badges.push({ text, color, accepted });
    },
    setAltBypass: (value) => {
      calls.alt.push(value);
    },
    pingTimeoutMs: 1234,
    userAgent: "UA/1",
    now: () => 1000,
    batchApi,
    ...overrides,
  });
  return { router, calls };
}

function invoke(router, message, sender) {
  let called = false;
  let response = null;
  const returned = router(message, sender, (value) => {
    called = true;
    response = value;
  });
  return {
    returned,
    get called() {
      return called;
    },
    get response() {
      return response;
    },
  };
}

async function waitFor(predicate) {
  for (let i = 0; i < 200; i += 1) {
    if (predicate()) return;
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  throw new Error("timed out waiting for the async response");
}

const popup = { id: ID, url: `${BASE}popup.html` };
const contentScript = { id: ID, url: "https://page.test/", tab: { id: 7 } };
const foreign = { id: "other-extension-id", url: "https://page.test/", tab: { id: 7 } };

async function main() {
  // --- alt_bypass ---
  {
    const { router, calls } = buildRouter();
    const r = invoke(router, { type: "alt_bypass", url: "https://example.com/f.zip" }, contentScript);
    assert.strictEqual(r.returned, false);
    assert.deepStrictEqual(calls.alt, [
      { tabId: 7, url: "https://example.com/f.zip", pageUrl: "https://page.test/", incognito: false, until: 4000 },
    ]);
  }
  {
    const { router, calls } = buildRouter();
    invoke(
      router,
      { type: "alt_bypass", url: "https://example.com/f.zip" },
      { id: ID, tab: { id: 9, incognito: true } }
    );
    assert.deepStrictEqual(calls.alt, [
      { tabId: 9, url: "https://example.com/f.zip", pageUrl: null, incognito: true, until: 4000 },
    ]);
  }
  {
    const { router, calls } = buildRouter();
    invoke(router, { type: "alt_bypass", url: "https://example.com/f.zip" }, foreign);
    assert.strictEqual(calls.alt.length, 0, "a foreign extension must not set alt_bypass");
  }
  {
    const { router, calls } = buildRouter();
    invoke(router, { type: "alt_bypass", url: "ftp://example.com/f.zip" }, contentScript);
    assert.strictEqual(calls.alt.length, 0, "non-http(s) bypass targets must be ignored");
  }
  {
    // LG-046: scheme case must not matter for the bypass gate either.
    const { router, calls } = buildRouter();
    invoke(router, { type: "alt_bypass", url: "HTTPS://example.com/f.zip" }, contentScript);
    assert.deepStrictEqual(calls.alt, [
      { tabId: 7, url: "HTTPS://example.com/f.zip", pageUrl: "https://page.test/", incognito: false, until: 4000 },
    ]);
  }

  // --- ping ---
  {
    const { router, calls } = buildRouter();
    const r = invoke(router, { type: "ping" }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(calls.native, [{ payload: { cmd: "ping" }, timeout: 1234 }]);
    assert.deepStrictEqual(r.response, { ok: true, protocol: 1 });
  }
  {
    const { router, calls } = buildRouter();
    const r = invoke(router, { type: "ping" }, contentScript);
    assert.strictEqual(r.returned, false, "a content script must not ping the native host");
    assert.strictEqual(calls.native.length, 0);
  }
  {
    const { router, calls } = buildRouter();
    const r = invoke(router, { type: "ping" }, { id: "other-extension-id", url: `${BASE}popup.html` });
    assert.strictEqual(r.returned, false, "a foreign extension must not ping");
    assert.strictEqual(calls.native.length, 0);
  }

  // --- add_batch ---
  {
    const { router, calls } = buildRouter();
    const items = [
      { url: "https://a.test/1.zip", filename: "1.zip" },
      { url: "ftp://bad/2.zip" },
      { url: "https://b.test/3.zip", filename: "3.zip" },
    ];
    const r = invoke(
      router,
      { type: "add_batch", items, tabId: 9, incognito: true, referrer: "https://ref.test/" },
      popup
    );
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(calls.gather, [
      { url: "https://a.test/1.zip", ctx: { tabId: 9, incognito: true } },
      { url: "https://b.test/3.zip", ctx: { tabId: 9, incognito: true } },
    ]);
    const add = calls.native.find((entry) => entry.payload.cmd === "add_batch");
    assert.ok(add, "the batch must be sent to the native host");
    assert.strictEqual(add.payload.items.length, 2);
    assert.deepStrictEqual(add.payload.items[0], {
      url: "https://a.test/1.zip",
      filename: "1.zip",
      referrer: "https://ref.test/",
      user_agent: "UA/1",
      cookies: "c=https://a.test/1.zip",
    });
    assert.strictEqual(r.response.ok, true);
    assert.strictEqual(r.response.count, 2);
    assert.deepStrictEqual(calls.badges, [{ text: "↓", color: "#16a34a", accepted: 2 }]);
  }
  {
    const { router, calls } = buildRouter();
    const r = invoke(router, { type: "add_batch", items: [{ url: "ftp://bad/x" }] }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(r.response, {
      ok: false,
      error: "No valid HTTP/HTTPS URLs selected",
      droppedLocal: 0,
      droppedOverCap: 0,
    });
    assert.strictEqual(calls.gather.length, 0);
    assert.strictEqual(calls.native.length, 0);
  }
  {
    const { router, calls } = buildRouter();
    const r = invoke(
      router,
      { type: "add_batch", items: [{ url: "https://a.test/1.zip" }] },
      contentScript
    );
    assert.strictEqual(r.returned, false, "a content script must not queue batches");
    assert.strictEqual(calls.gather.length, 0);
    assert.strictEqual(calls.native.length, 0);
  }
  {
    const { router, calls } = buildRouter();
    const items = Array.from({ length: 250 }, (_, i) => ({ url: `https://example.test/${i}.bin` }));
    const r = invoke(router, { type: "add_batch", items }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.strictEqual(calls.gather.length, batchApi.MAX_BATCH_ITEMS);
    const sent = calls.native
      .filter((entry) => entry.payload.cmd === "add_batch")
      .reduce((sum, entry) => sum + entry.payload.items.length, 0);
    assert.strictEqual(sent, batchApi.MAX_BATCH_ITEMS);
    assert.strictEqual(r.response.count, batchApi.MAX_BATCH_ITEMS);
    assert.strictEqual(r.response.droppedOverCap, 250 - batchApi.MAX_BATCH_ITEMS);
    assert.strictEqual(r.response.droppedLocal, 0);
  }
  // LG-005: PNA parity — public pages must not route loopback/LAN URLs through add_batch.
  // SEC-003: locality comes from the LIVE tab URL (getTabUrl dep), asserted here.
  {
    const { router, calls } = buildRouter({
      getTabUrl: async (tabId) => {
        assert.strictEqual(tabId, 3);
        return `https://${"public.example"}/page`;
      },
    });
    const loopbackUrl = `http://${"127.0.0.1"}:8080/secret.zip`;
    const lanUrl = `http://${"192.168.1.10"}/lan.zip`;
    const publicUrl = `https://${"public.example"}/ok.zip`;
    const items = [
      { url: loopbackUrl, filename: "secret.zip" },
      { url: lanUrl, filename: "lan.zip" },
      { url: publicUrl, filename: "ok.zip" },
    ];
    const r = invoke(
      router,
      { type: "add_batch", items, tabId: 3, incognito: false, referrer: `https://${"public.example"}/page` },
      popup
    );
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(
      calls.gather.map((c) => c.url),
      [publicUrl],
      "public page must not gather cookies or queue loopback/LAN targets"
    );
    const add = calls.native.find((entry) => entry.payload.cmd === "add_batch");
    assert.strictEqual(add.payload.items.length, 1);
    assert.strictEqual(add.payload.items[0].url, publicUrl);
    assert.strictEqual(r.response.count, 1);
    assert.strictEqual(r.response.droppedLocal, 2, "both private targets counted as droppedLocal");
    assert.strictEqual(r.response.droppedOverCap, 0);
  }
  // SEC-003: a popup-supplied private message.referrer must NOT rescue private targets
  // when the live tab is public; the referrer survives only as the payload log field.
  {
    const { router, calls } = buildRouter({
      getTabUrl: async () => `https://${"public.example"}/page`,
    });
    const localTarget = `http://${"127.0.0.1"}:8080/local.zip`;
    const publicUrl = `https://${"public.example"}/ok.zip`;
    const r = invoke(
      router,
      {
        type: "add_batch",
        items: [
          { url: localTarget, filename: "local.zip" },
          { url: publicUrl, filename: "ok.zip" },
        ],
        tabId: 5,
        incognito: false,
        referrer: `http://${"127.0.0.1"}:3000/`,
      },
      popup
    );
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(
      calls.gather.map((c) => c.url),
      [publicUrl],
      "spoofed private message.referrer must be dropped when the live tab is public"
    );
    assert.strictEqual(r.response.droppedLocal, 1);
    const add = calls.native.find((entry) => entry.payload.cmd === "add_batch");
    assert.strictEqual(
      add.payload.items[0].referrer,
      `http://${"127.0.0.1"}:3000/`,
      "message.referrer stays as the legacy payload/log field only"
    );
  }
  // SEC-003: live lookup throwing (tab closed) fails closed to public.
  {
    const { router, calls } = buildRouter({
      getTabUrl: async () => {
        throw new Error("tab gone");
      },
    });
    const localTarget = `http://${"192.168.1.10"}/lan.zip`;
    const r = invoke(
      router,
      {
        type: "add_batch",
        items: [{ url: localTarget, filename: "lan.zip" }],
        tabId: 6,
        incognito: false,
        referrer: `http://${"192.168.1.10"}/`,
      },
      popup
    );
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(r.response, {
      ok: false,
      error: "No valid HTTP/HTTPS URLs selected",
      droppedLocal: 1,
      droppedOverCap: 0,
    });
    assert.strictEqual(calls.native.length, 0, "nothing may be sent when the live lookup throws");
  }
  {
    const { router, calls } = buildRouter({
      getTabUrl: async (tabId) => {
        assert.strictEqual(tabId, 4);
        return `http://${"127.0.0.1"}:3000/`;
      },
    });
    const localTarget = `http://${"127.0.0.1"}:8080/local.zip`;
    const items = [{ url: localTarget, filename: "local.zip" }];
    const r = invoke(
      router,
      { type: "add_batch", items, tabId: 4, incognito: false, referrer: `http://${"127.0.0.1"}:3000/` },
      popup
    );
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(
      calls.gather.map((c) => c.url),
      [localTarget],
      "same-zone local referrer may batch-download local targets"
    );
    assert.strictEqual(r.response.ok, true);
    assert.strictEqual(r.response.count, 1);
    assert.strictEqual(r.response.droppedLocal, 0, "live private tab keeps same-zone targets");
  }
  // Cookie store resolution runs once per batch, not once per item.
  {
    let resolveCalls = 0;
    const { router, calls } = buildRouter({
      resolveCookieStoreId: async (ctx) => {
        resolveCalls += 1;
        assert.deepStrictEqual(ctx, { tabId: 12, incognito: false });
        return "store-12";
      },
    });
    const items = [
      { url: "https://a.test/1.zip", filename: "1.zip" },
      { url: "https://b.test/2.zip", filename: "2.zip" },
      { url: "https://c.test/3.zip", filename: "3.zip" },
    ];
    const r = invoke(
      router,
      { type: "add_batch", items, tabId: 12, incognito: false, referrer: "https://ref.test/" },
      popup
    );
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.strictEqual(resolveCalls, 1, "resolveCookieStoreId must be called once per batch");
    assert.strictEqual(calls.gather.length, 3);
    for (const g of calls.gather) {
      assert.strictEqual(g.ctx.hasResolvedStoreId, true);
      assert.strictEqual(g.ctx.storeId, "store-12");
    }
    assert.strictEqual(r.response.ok, true);
    assert.strictEqual(r.response.count, 3);
  }

  // Partial batch: the accepted part still counts towards the badge, the error
  // flash takes display precedence (background restores the counter on alarm).
  {
    const { router, calls } = buildRouter({
      sendNative: async (payload) => {
        calls.native.push({ payload });
        return { ok: true, added: 1, failed: 1, error: "1 item(s) could not be queued" };
      },
    });
    const items = [
      { url: "https://a.test/1.zip", filename: "1.zip" },
      { url: "https://b.test/2.zip", filename: "2.zip" },
    ];
    const r = invoke(router, { type: "add_batch", items, referrer: "https://ref.test/" }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.strictEqual(r.response.ok, false);
    assert.strictEqual(r.response.accepted, 1);
    assert.strictEqual(r.response.count, 2);
    assert.deepStrictEqual(calls.badges, [{ text: "ERR", color: "#dc2626", accepted: 1 }]);
  }
  // R15 P3: mixed batch (1 newly added + 2 already queued) bumps the badge only by
  // the fresh item, not by the full accepted count including deduped URLs.
  {
    const { router, calls } = buildRouter({
      sendNative: async (payload) => {
        calls.native.push({ payload });
        return {
          ok: true,
          added: 1,
          already_queued_count: 2,
          failed: 0,
          queued_urls: [
            "https://a.test/1.zip",
            "https://b.test/2.zip",
            "https://c.test/3.zip",
          ],
        };
      },
    });
    const items = [
      { url: "https://a.test/1.zip", filename: "1.zip" },
      { url: "https://b.test/2.zip", filename: "2.zip" },
      { url: "https://c.test/3.zip", filename: "3.zip" },
    ];
    const r = invoke(router, { type: "add_batch", items, referrer: "https://ref.test/" }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.strictEqual(r.response.ok, true);
    assert.strictEqual(r.response.accepted, 3);
    assert.strictEqual(r.response.alreadyQueuedCount, 2);
    assert.deepStrictEqual(calls.badges, [{ text: "↓", color: "#16a34a", accepted: 1 }]);
  }
  // Oversize items skipped by the splitter are not "attempted": count excludes them.
  {
    const { router, calls } = buildRouter({
      gatherCookies: async (url) =>
        url.includes("big") ? "x".repeat(200 * 1024) : `c=${url}`,
    });
    const items = [
      { url: "https://a.test/1.zip", filename: "1.zip" },
      { url: "https://big.test/2.zip", filename: "2.zip" },
      { url: "https://b.test/3.zip", filename: "3.zip" },
    ];
    const r = invoke(router, { type: "add_batch", items, referrer: "https://ref.test/" }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.strictEqual(r.response.count, 2, "oversize-skipped item must not inflate count");
    const add = calls.native.find((entry) => entry.payload.cmd === "add_batch");
    assert.ok(add, "the attempted items must be sent");
    assert.strictEqual(add.payload.items.length, 2);
  }
  // A throwing dependency must answer instead of leaving the popup hanging.
  {
    const { router } = buildRouter({
      gatherCookies: async () => {
        throw new Error("cookies boom");
      },
    });
    const r = invoke(
      router,
      { type: "add_batch", items: [{ url: "https://a.test/1.zip" }], referrer: "https://ref.test/" },
      popup
    );
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(r.response, { ok: false, error: "cookies boom" });
  }

  // --- reset_badge (LG-R17-007): popup-only, handled by the worker dep ---
  {
    let resets = 0;
    const { router } = buildRouter({
      resetBadge: async () => {
        resets += 1;
      },
    });
    const r = invoke(router, { type: "reset_badge" }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.strictEqual(resets, 1);
    assert.deepStrictEqual(r.response, { ok: true });
    const fromContent = invoke(router, { type: "reset_badge" }, contentScript);
    assert.strictEqual(fromContent.returned, false, "a content script must not reset the badge");
    const fromForeign = invoke(
      router,
      { type: "reset_badge" },
      { id: "other-extension-id", url: `${BASE}popup.html` }
    );
    assert.strictEqual(fromForeign.returned, false, "a foreign extension must not reset the badge");
    assert.strictEqual(resets, 1);
  }
  {
    const { router } = buildRouter({
      resetBadge: async () => {
        throw new Error("badge boom");
      },
    });
    const r = invoke(router, { type: "reset_badge" }, popup);
    assert.strictEqual(r.returned, true);
    await waitFor(() => r.called);
    assert.deepStrictEqual(r.response, { ok: false, error: "badge boom" });
  }

  console.log("router.test.js: ok");
}

main().catch((err) => {
  console.error(err);
  process.exit(1);
});

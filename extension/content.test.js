"use strict";

// Node tests for the Batch Link Grabber content script. content.js is a classic
// content script (document/chrome globals, no exports), so it is loaded into a vm
// context with mocked document/chrome and driven through its captured listener.
// Run: node extension/content.test.js
const assert = require("node:assert");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const source = fs.readFileSync(path.join(__dirname, "content.js"), "utf8");
const RUNTIME_ID = "test-extension-id";
let currentElements = [];
let messageListener = null;
let clickListener = null;
let sentMessages = [];

const sandbox = {
  console,
  URL,
  document: {
    addEventListener(type, fn) {
      if (type === "click") clickListener = fn;
    },
    querySelectorAll() {
      return currentElements;
    },
  },
  chrome: {
    runtime: {
      id: RUNTIME_ID,
      onMessage: {
        addListener(fn) {
          messageListener = fn;
        },
      },
      sendMessage(msg) {
        // Rebuild in the host realm: vm-created objects fail deepStrictEqual's
        // prototype check (same reason `collect` rebuilds link objects below).
        sentMessages.push({ type: msg && msg.type, url: msg && msg.url });
      },
    },
  },
};
vm.createContext(sandbox);
vm.runInContext(source, sandbox, { filename: "content.js" });
assert.ok(messageListener, "content.js must register a runtime message listener");
assert.ok(clickListener, "content.js must register the Alt+Click document listener (LG-049)");

function makeEl({ href = "", src = "", download = null, text = "file" } = {}) {
  const el = {
    href,
    src,
    textReads: 0,
    getAttribute(name) {
      return name === "download" ? download || "" : "";
    },
    hasAttribute(name) {
      return name === "download" && download !== null;
    },
  };
  Object.defineProperty(el, "textContent", {
    get() {
      el.textReads += 1;
      return text;
    },
  });
  return el;
}

function collect(elements, sender) {
  currentElements = elements;
  let called = false;
  let response = null;
  const ret = messageListener({ type: "collect_links" }, sender, (value) => {
    called = true;
    response = value;
  });
  // Rebuild plain host-realm objects for deepStrictEqual (vm objects have a
  // different Object.prototype).
  const links = response
    ? Array.from(response.links, (l) => ({ url: l.url, label: l.label, ext: l.ext, name: l.name }))
    : null;
  return { ret, called, links };
}

const ownSender = { id: RUNTIME_ID };

// --- Sender gate unchanged ---
{
  const el = makeEl({ href: "https://ex.test/file.zip", text: "Zip" });
  const foreign = collect([el], { id: "some-other-extension" });
  assert.strictEqual(foreign.ret, false);
  assert.strictEqual(foreign.called, false, "a foreign extension must get no response");
  const noSender = collect([el], null);
  assert.strictEqual(noSender.ret, false);
  assert.strictEqual(noSender.called, false, "a missing sender must get no response");
}

// --- Priority/plain order, dedup, non-http skip, label fallback chain ---
{
  const zip = makeEl({ href: "https://ex.test/file.zip", text: "Zip file" });
  const dup = makeEl({ href: "https://ex.test/file.zip#frag", text: "Duplicate" });
  const about = makeEl({ href: "https://ex.test/about", text: "  About   us " });
  const mail = makeEl({ href: "mailto:a@example.test", text: "Mail" });
  const { links } = collect([about, zip, dup, mail], ownSender);
  assert.deepStrictEqual(links, [
    { url: "https://ex.test/file.zip", label: "Zip file", ext: "zip", name: "file.zip" },
    { url: "https://ex.test/about", label: "About us", ext: "", name: "about" },
  ]);
}
{
  const named = makeEl({
    href: "https://ex.test/path/file.bin",
    download: "My Download.bin",
    text: "Ignored Text",
  });
  const pathOnly = makeEl({ href: "https://ex.test/only-path.txt", text: "" });
  const root = makeEl({ href: "https://ex.test/", text: "" });
  const { links } = collect([named, pathOnly, root], ownSender);
  assert.deepStrictEqual(links[0], {
    url: "https://ex.test/path/file.bin",
    label: "My Download.bin",
    ext: "bin",
    name: "My Download.bin",
  });
  assert.strictEqual(links[1].label, "only-path.txt");
  assert.strictEqual(links[2].label, "ex.test");
  assert.strictEqual(links[2].name, "");
}

// --- Label deferral: textContent is read only for the kept (<=200) entries ---
{
  const els = [];
  for (let i = 0; i < 250; i += 1) {
    els.push(makeEl({ href: `https://ex.test/p${i}.zip`, text: `Link ${i}` }));
  }
  const plain = makeEl({ href: "https://ex.test/plain", text: "Plain (dropped)" });
  els.push(plain);
  const { links } = collect(els, ownSender);
  assert.strictEqual(links.length, 200);
  assert.strictEqual(links[0].label, "Link 0");
  assert.strictEqual(links[199].label, "Link 199");
  assert.strictEqual(els[0].textReads, 1, "kept entry reads its label once");
  assert.strictEqual(els[199].textReads, 1, "last kept entry reads its label once");
  assert.strictEqual(els[200].textReads, 0, "entries beyond the cap must not read textContent");
  assert.strictEqual(plain.textReads, 0, "dropped plain entries must not read textContent");
}

// --- download-name cleaning (extension hygiene; app sanitizer stays authoritative) ---
{
  const bidi = String.fromCharCode(0x202e);
  const alm = String.fromCharCode(0x061c);
  const zwsp = String.fromCharCode(0x200b);
  const bom = String.fromCharCode(0xfeff);
  const ctrl = String.fromCharCode(0x0001);
  const sup1 = String.fromCharCode(0x00b9);
  const cases = [
    [`evil${bidi}name.zip`, "evilname.zip", "zip"],
    [`a${alm}b.zip`, "ab.zip", "zip"],
    [`${zwsp}file${bom}.zip`, "file.zip", "zip"],
    [`a${ctrl}b.zip`, "ab.zip", "zip"],
    ["a:b.zip", "a_b.zip", "zip"],
    ['a<>:"|?*b.zip', "a_______b.zip", "zip"],
    ["trailing.zip...", "trailing.zip", "zip"],
    ["trailing.zip   ", "trailing.zip", "zip"],
    ["...leading.zip", "leading.zip", "zip"],
    ["CON.zip", "_CON.zip", "zip"],
    ["con", "_con", ""],
    ["COM1.txt", "_COM1.txt", "txt"],
    [`com${sup1}.zip`, `_com${sup1}.zip`, "zip"],
    ["lpt9.tar.gz", "_lpt9.tar.gz", "gz"],
    ["CONIN$.txt", "_CONIN$.txt", "txt"],
    ["conout$", "_conout$", ""],
    ["conin$ .txt", "_conin$ .txt", "txt"],
    ["CONIN$X.txt", "CONIN$X.txt", "txt"],
    ["CON .txt", "_CON .txt", "txt"],
    ["prn .bin", "_prn .bin", "bin"],
    ["nul ", "_nul", ""],
    ["console.zip", "console.zip", "zip"],
    ["COM0.zip", "COM0.zip", "zip"],
    ["COM10.zip", "COM10.zip", "zip"],
    ["normal name.zip", "normal name.zip", "zip"],
    ["dir/sub\\actual.zip", "actual.zip", "zip"],
  ];
  for (const [raw, expectedName, expectedExt] of cases) {
    const el = makeEl({
      href: "https://cdn.test/download",
      download: raw,
      text: "Text label",
    });
    const { links } = collect([el], ownSender);
    assert.strictEqual(links.length, 1, raw);
    assert.strictEqual(links[0].name, expectedName, `clean ${JSON.stringify(raw)}`);
    assert.strictEqual(links[0].label, expectedName, `label for ${JSON.stringify(raw)}`);
    assert.strictEqual(links[0].ext, expectedExt, `ext for ${JSON.stringify(raw)}`);
  }
  // A download name that cleans away entirely falls back to the URL path segment.
  const el = makeEl({ href: "https://cdn.test/download", download: "...", text: "Text label" });
  const { links } = collect([el], ownSender);
  assert.strictEqual(links[0].name, "download");
  assert.strictEqual(links[0].label, "Text label");
}

// --- SEC-004: label fallback strips bidi/control chars like cleanDownloadName ---
{
  const bidi = String.fromCharCode(0x202e);
  const alm = String.fromCharCode(0x061c);
  const zwsp = String.fromCharCode(0x200b);
  const el = makeEl({
    href: "https://ex.test/file.zip",
    text: `Rea${bidi}dy${alm} file${zwsp}.zip`,
  });
  const { links } = collect([el], ownSender);
  assert.strictEqual(links[0].label, "Ready file.zip");
  for (const bad of [bidi, alm, zwsp]) {
    assert.ok(!links[0].label.includes(bad), `label must not contain U+${bad.codePointAt(0).toString(16)}`);
  }
  // Empty text falls back to lastSeg; encoded controls never reach the label either.
  const bare = makeEl({ href: "https://ex.test/plain.zip", text: "" });
  assert.strictEqual(collect([bare], ownSender).links[0].label, "plain.zip");
}

// --- LG-R19-001: oversize URLs/names are skipped; long-but-legit URLs survive ---
{
  const huge = makeEl({
    href: `https://ex.test/${"a".repeat(100000)}.zip`,
    text: "Huge",
  });
  const hugeResult = collect([huge], ownSender);
  assert.strictEqual(hugeResult.links.length, 0, "100k-char href path must yield no entry");
  assert.strictEqual(huge.textReads, 0, "skipped oversize entry must not read textContent");

  const longName = makeEl({
    href: "https://ex.test/file.zip",
    download: `${"n".repeat(2000)}.zip`,
    text: "Long name",
  });
  const longNameResult = collect([longName], ownSender);
  assert.strictEqual(longNameResult.links.length, 1, "oversize name is truncated, link kept");
  assert.ok(longNameResult.links[0].name.length <= 1024, longNameResult.links[0].name.length);
  assert.ok(longNameResult.links[0].name.endsWith(".zip"), "extension preserved");

  const legitLong = makeEl({
    // Long signed query (URL < 32 KiB) with a short filename segment.
    href: `https://ex.test/file.zip?sig=${"b".repeat(10000)}`,
    text: "Legit long",
  });
  const legitResult = collect([legitLong], ownSender);
  assert.strictEqual(legitResult.links.length, 1, "long URL under 32 KiB must be unaffected");
  assert.strictEqual(legitResult.links[0].label, "Legit long");
}
// --- Alt+Click bypass handler (LG-049): only a trusted Alt+click on a link reports ---
{
  const link = { href: "https://ex.test/file.zip" };
  const clickOn = (event) => clickListener(event);
  const reset = () => {
    sentMessages = [];
  };

  reset();
  clickOn({
    isTrusted: true,
    altKey: true,
    target: { closest: (sel) => (sel === "a[href], area[href]" ? link : null) },
  });
  assert.deepStrictEqual(sentMessages, [{ type: "alt_bypass", url: "https://ex.test/file.zip" }]);

  // A page script's synthetic (untrusted) click must not open the bypass.
  reset();
  clickOn({ isTrusted: false, altKey: true, target: { closest: () => link } });
  assert.deepStrictEqual(sentMessages, []);

  // No Alt key: ordinary clicks are untouched.
  reset();
  clickOn({ isTrusted: true, altKey: false, target: { closest: () => link } });
  assert.deepStrictEqual(sentMessages, []);

  // Clicks off a link (or without a usable target) report nothing.
  reset();
  clickOn({ isTrusted: true, altKey: true, target: { closest: () => null } });
  clickOn({ isTrusted: true, altKey: true, target: {} });
  clickOn({ isTrusted: true, altKey: true, target: null });
  assert.deepStrictEqual(sentMessages, []);
}

// --- Case-insensitive scheme (LG-046): an uppercase-scheme href is still collected ---
{
  const el = makeEl({ href: "HTTP://EX.TEST/UPPER.ZIP", text: "Upper" });
  const { links } = collect([el], ownSender);
  assert.deepStrictEqual(links, [
    { url: "http://ex.test/UPPER.ZIP", label: "Upper", ext: "zip", name: "UPPER.ZIP" },
  ]);
}

console.log("content.test.js: ok");

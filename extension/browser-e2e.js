"use strict";

// Headless real-browser smoke test for the unpacked Manifest V3 extension.
// Uses Node's built-in WebSocket + Chrome DevTools Protocol; no npm dependencies.

const assert = require("node:assert/strict");
const { spawn, execFileSync } = require("node:child_process");
const fs = require("node:fs");
const fsp = require("node:fs/promises");
const http = require("node:http");
const os = require("node:os");
const path = require("node:path");

const ROOT = path.resolve(__dirname, "..");
const EXT = path.join(ROOT, "extension");
const manifest = JSON.parse(fs.readFileSync(path.join(EXT, "manifest.json"), "utf8"));
function extensionIdFromKey(key) {
  assert.equal(typeof key, "string", "manifest public key missing");
  const publicKey = Buffer.from(key, "base64");
  assert.ok(publicKey.length > 0, "manifest public key is invalid");
  const digest = require("node:crypto").createHash("sha256").update(publicKey).digest();
  return Array.from(digest.subarray(0, 16), (byte) =>
    String.fromCharCode(97 + (byte >> 4), 97 + (byte & 0x0f))
  ).join("");
}
const EXPECTED_ID = extensionIdFromKey(manifest.key);
const PAGE_PATH = "/leanget-browser-e2e";

function sleep(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

async function until(label, probe, timeoutMs = 15000) {
  const end = Date.now() + timeoutMs;
  let lastError;
  while (Date.now() < end) {
    try {
      const result = await probe();
      if (result) return result;
    } catch (error) {
      lastError = error;
    }
    await sleep(100);
  }
  throw new Error("Timed out waiting for " + label +
    (lastError ? ": " + lastError.message : ""));
}

class Cdp {
  constructor(socket) {
    this.socket = socket;
    this.nextId = 1;
    this.pending = new Map();
    socket.addEventListener("message", (event) => {
      let message;
      try {
        message = JSON.parse(String(event.data));
      } catch {
        return;
      }
      const pending = this.pending.get(message.id);
      if (!pending) return;
      clearTimeout(pending.timer);
      this.pending.delete(message.id);
      if (message.error) {
        pending.reject(new Error(pending.method + ": " + message.error.message));
      } else {
        pending.resolve(message.result || {});
      }
    });
    const failPending = () => {
      for (const pending of this.pending.values()) {
        clearTimeout(pending.timer);
        pending.reject(new Error("DevTools WebSocket closed"));
      }
      this.pending.clear();
    };
    socket.addEventListener("close", failPending);
    socket.addEventListener("error", failPending);
  }

  static async connect(url) {
    if (typeof WebSocket !== "function") {
      throw new Error("Node " + process.version + " lacks the built-in WebSocket API");
    }
    const socket = new WebSocket(url);
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error("DevTools WebSocket timed out")), 10000);
      socket.addEventListener("open", () => {
        clearTimeout(timer);
        resolve();
      }, { once: true });
      socket.addEventListener("error", () => {
        clearTimeout(timer);
        reject(new Error("Cannot connect to DevTools WebSocket"));
      }, { once: true });
    });
    return new Cdp(socket);
  }

  send(method, params = {}, sessionId) {
    const id = this.nextId++;
    const message = { id, method, params };
    if (sessionId) message.sessionId = sessionId;
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id);
        reject(new Error(method + " timed out"));
      }, 10000);
      this.pending.set(id, { method, resolve, reject, timer });
      try {
        this.socket.send(JSON.stringify(message));
      } catch (error) {
        clearTimeout(timer);
        this.pending.delete(id);
        reject(error);
      }
    });
  }

  async evaluate(sessionId, expression) {
    const result = await this.send("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
      userGesture: true,
    }, sessionId);
    if (result.exceptionDetails) {
      throw new Error(result.exceptionDetails.exception?.description ||
        result.exceptionDetails.text || "Browser JavaScript evaluation failed");
    }
    return result.result?.value;
  }

  close() {
    try { this.socket.close(); } catch { /* already closed */ }
  }
}

function browserPath(kind) {
  const env = process.env[kind === "chrome" ? "LEANGET_CHROME_PATH" : "LEANGET_EDGE_PATH"];
  const pf = process.env.ProgramFiles || "C:\\Program Files";
  const pf86 = process.env["ProgramFiles(x86)"] || "C:\\Program Files (x86)";
  const local = process.env.LOCALAPPDATA || "";
  const candidates = [
    env,
    kind === "chrome" ? path.join(pf, "Google", "Chrome", "Application", "chrome.exe") : null,
    kind === "chrome" ? path.join(pf86, "Google", "Chrome", "Application", "chrome.exe") : null,
    kind === "chrome" && local ? path.join(local, "Google", "Chrome", "Application", "chrome.exe") : null,
    kind === "edge" ? path.join(pf, "Microsoft", "Edge", "Application", "msedge.exe") : null,
    kind === "edge" ? path.join(pf86, "Microsoft", "Edge", "Application", "msedge.exe") : null,
    kind === "edge" && local ? path.join(local, "Microsoft", "Edge", "Application", "msedge.exe") : null,
  ].filter(Boolean);
  for (const candidate of candidates) {
    try {
      if (fs.statSync(candidate).isFile()) return candidate;
    } catch {
      // Continue through the known runner locations.
    }
  }
  throw new Error(kind + " executable not found; checked " + candidates.join("; "));
}

async function createPageServer() {
  const html = [
    "<!doctype html><html><head><meta charset=utf-8><title>LeanGet E2E</title></head><body>",
    '<a href="/release.zip#first">Release archive</a>',
    '<a href="/release.zip#duplicate">Duplicate archive</a>',
    '<a href="/generated-file" download="CON.txt">Reserved filename</a>',
    '<a href="/guide.html">Guide</a>',
    '<a href="javascript:void(0)">JavaScript link</a>',
    '<a href="data:text/plain,not-a-network-link">Data link</a>',
    "</body></html>",
  ].join("");
  const server = http.createServer((request, response) => {
    if (request.url === PAGE_PATH || request.url === PAGE_PATH + "/") {
      response.writeHead(200, {
        "content-type": "text/html; charset=utf-8",
        "cache-control": "no-store",
        "content-security-policy": "default-src 'self'; object-src 'none'; base-uri 'none'",
      });
      response.end(html);
    } else {
      response.writeHead(404);
      response.end("not found");
    }
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const port = server.address().port;
  return { server, url: "http://127.0.0.1:" + port + PAGE_PATH };
}

async function stopBrowser(child, profile) {
  if (child?.pid && process.platform === "win32") {
    try {
      execFileSync("taskkill", ["/PID", String(child.pid), "/T", "/F"], {
        stdio: "ignore",
        windowsHide: true,
      });
    } catch {
      // Process tree may already be gone.
    }
  } else if (child && !child.killed) {
    child.kill("SIGTERM");
  }
  if (profile) await fsp.rm(profile, { recursive: true, force: true }).catch(() => {});
}

async function launchBrowser(kind, executable) {
  const profile = await fsp.mkdtemp(path.join(os.tmpdir(), "leanget-" + kind + "-"));
  const args = [
    "--headless=new",
    "--disable-gpu",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-sync",
    "--disable-translate",
    "--metrics-recording-only",
    "--window-size=1280,800",
    "--user-data-dir=" + profile,
    "--disable-extensions-except=" + EXT,
    "--load-extension=" + EXT,
    "--remote-debugging-port=0",
    "about:blank",
  ];
  const child = spawn(executable, args, {
    stdio: ["ignore", "ignore", "pipe"],
    windowsHide: true,
  });
  let stderr = "";
  child.stderr.setEncoding("utf8");
  child.stderr.on("data", (chunk) => { stderr = (stderr + chunk).slice(-10000); });
  try {
    const portFile = path.join(profile, "DevToolsActivePort");
    const active = await until(kind + " DevToolsActivePort", async () => {
      if (child.exitCode !== null) throw new Error("browser exited " + child.exitCode + ": " + stderr);
      try {
        const lines = (await fsp.readFile(portFile, "utf8")).trim().split(/\r?\n/);
        const port = Number(lines[0]);
        if (port > 0) return { port };
      } catch {
        // Browser has not written the port file yet.
      }
      return null;
    }, 20000);
    const version = await until(kind + " DevTools version endpoint", async () => {
      const response = await fetch("http://127.0.0.1:" + active.port + "/json/version");
      return response.ok ? response.json() : null;
    });
    const cdp = await Cdp.connect(version.webSocketDebuggerUrl);
    await cdp.send("Target.setDiscoverTargets", { discover: true });
    return { child, profile, cdp, version, stderr };
  } catch (error) {
    await stopBrowser(child, profile);
    throw new Error(kind + " launch failed: " + error.message + "\n" + stderr);
  }
}

async function attach(cdp, targetId) {
  const target = await cdp.send("Target.attachToTarget", { targetId, flatten: true });
  await cdp.send("Runtime.enable", {}, target.sessionId);
  return target.sessionId;
}

async function extensionWorker(cdp, expectedId) {
  const expectedUrl = "chrome-extension://" + expectedId + "/background.js";
  let observed = [];
  try {
    return await until("LeanGet service worker", async () => {
      const targets = await cdp.send("Target.getTargets");
      observed = targets.targetInfos
        .filter((target) =>
          target.type === "service_worker" &&
          target.url.startsWith("chrome-extension://") &&
          target.url.endsWith("/background.js")
        )
        .map((target) => target.url);
      return targets.targetInfos.find((target) =>
        target.type === "service_worker" &&
        target.url === expectedUrl
      ) || null;
    }, 20000);
  } catch (error) {
    throw new Error(error.message + "; expected " + expectedUrl +
      "; observed extension workers: " + (observed.join(", ") || "(none)"));
  }
}

async function testOneBrowser(kind, executable, page) {
  const name = kind === "chrome" ? "Chrome for Testing" : "Edge";
  let browser;
  let pageTarget;
  let popupTarget;
  try {
    browser = await launchBrowser(kind, executable);
    const worker = await extensionWorker(browser.cdp, EXPECTED_ID);
    const extensionId = new URL(worker.url).hostname;
    assert.equal(extensionId, EXPECTED_ID, name + ": extension ID changed");
    const workerSession = await attach(browser.cdp, worker.targetId);

    pageTarget = (await browser.cdp.send("Target.createTarget", { url: page.url })).targetId;
    const pageSession = await attach(browser.cdp, pageTarget);
    await until(name + " page load", async () =>
      (await browser.cdp.evaluate(pageSession, "document.readyState")) === "complete"
    );

    const collect = "(async () => {" +
      "const tabs = await chrome.tabs.query({url: 'http://127.0.0.1/*'});" +
      "const tab = tabs.find((candidate) => candidate.url === " + JSON.stringify(page.url) + ");" +
      "if (!tab) throw new Error('HTTP host permission did not expose the matching Tab.url');" +
      "const response = await chrome.tabs.sendMessage(tab.id, {type: 'collect_links'});" +
      "return {tabUrl: tab.url, links: response?.links || null};" +
      "})()";

    const scan = await until(name + " content-script response", async () => {
      try {
        return await browser.cdp.evaluate(workerSession, collect);
      } catch (error) {
        if (/Could not establish connection|Receiving end does not exist/i.test(error.message)) return null;
        throw error;
      }
    }, 15000);
    assert.equal(scan.tabUrl, page.url);
    assert.ok(Array.isArray(scan.links));
    assert.deepEqual(
      scan.links.map((item) => new URL(item.url).pathname),
      ["/release.zip", "/generated-file", "/guide.html"],
      name + ": expected unique HTTP(S) links in download-priority order"
    );
    assert.equal(scan.links[0].ext, "zip");
    assert.equal(scan.links[1].name, "_CON.txt");
    assert.equal(scan.links[2].ext, "html");

    popupTarget = (await browser.cdp.send("Target.createTarget", {
      url: "chrome-extension://" + extensionId + "/popup.html",
    })).targetId;
    const popupSession = await attach(browser.cdp, popupTarget);
    const popup = await until(name + " popup initialization", async () => {
      return await browser.cdp.evaluate(popupSession, "(() => {" +
        "const id = document.querySelector('#ext-id')?.textContent?.trim() || '';" +
        "const status = document.querySelector('#host-status')?.textContent?.trim() || '';" +
        "if (!id || !status || status === 'Checking…') return null;" +
        "return {id, enabled: document.querySelector('#enabled')?.checked," +
        "badge: document.querySelector('#badge-feedback')?.checked," +
        "minSize: document.querySelector('#min-size')?.value};" +
      "})()");
    });
    assert.equal(popup.id, extensionId);
    assert.equal(popup.enabled, true);
    assert.equal(popup.badge, true);
    assert.equal(popup.minSize, "1");

    await browser.cdp.evaluate(popupSession, "(() => {" +
      "const input = document.querySelector('#enabled');" +
      "if (!input || !input.checked) throw new Error('enabled checkbox was not initialized');" +
      // Use the browser's native activation path so both input and change events fire.
      "input.click();" +
      "return input.checked;" +
    "})()");
    const setting = await until(name + " popup storage update", async () => {
      const popupEnabled = await browser.cdp.evaluate(popupSession,
        "chrome.storage.local.get({enabled: true}).then((value) => value.enabled)");
      const workerEnabled = await browser.cdp.evaluate(workerSession,
        "chrome.storage.local.get({enabled: true}).then((value) => value.enabled)");
      return popupEnabled === false && workerEnabled === false
        ? { popupEnabled, workerEnabled }
        : null;
    }, 10000);
    assert.deepEqual(setting, { popupEnabled: false, workerEnabled: false });

    const version = await browser.cdp.send("Browser.getVersion");
    console.log(name + " " + version.product +
      ": service worker, host permission, content script, popup and storage PASS");
  } catch (error) {
    const stderr = browser?.stderr ? "\nBrowser stderr:\n" + browser.stderr : "";
    throw new Error(name + " E2E failed: " + error.message + stderr);
  } finally {
    if (browser) {
      if (popupTarget) await browser.cdp.send("Target.closeTarget", { targetId: popupTarget }).catch(() => {});
      if (pageTarget) await browser.cdp.send("Target.closeTarget", { targetId: pageTarget }).catch(() => {});
      browser.cdp.close();
      await stopBrowser(browser.child, browser.profile);
    }
  }
}

async function main() {
  assert.equal(process.platform, "win32", "browser E2E is a Windows CI gate");
  assert.ok(fs.existsSync(path.join(EXT, "manifest.json")), "extension manifest missing");
  const page = await createPageServer();
  try {
    await testOneBrowser("chrome", browserPath("chrome"), page);
    await testOneBrowser("edge", browserPath("edge"), page);
  } finally {
    await new Promise((resolve) => page.server.close(resolve));
  }
  console.log("browser-e2e.js: Chrome for Testing + Edge passed");
}

main().catch((error) => {
  console.error(error.stack || error.message || String(error));
  process.exitCode = 1;
});

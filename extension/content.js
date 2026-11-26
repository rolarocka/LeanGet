// Holding Alt while clicking a download link lets the browser handle that one click directly.
document.addEventListener(
  "click",
  (event) => {
    if (!event.altKey) return;
    const link = event.target && event.target.closest ? event.target.closest("a[href], area[href]") : null;
    if (!link) return;
    try {
      chrome.runtime.sendMessage({ type: "alt_bypass" });
    } catch {
      // Extension context may be reloading.
    }
  },
  true
);

chrome.runtime.onMessage.addListener((message, _sender, sendResponse) => {
  if (!message || message.type !== "collect_links") {
    return false;
  }
  const seen = new Set();
  const links = [];
  const elements = document.querySelectorAll("a[href], area[href], video[src], audio[src], source[src]");
  for (const el of elements) {
    if (links.length >= 200) break;
    const rawUrl = el.href || el.src || "";
    if (!rawUrl.startsWith("http://") && !rawUrl.startsWith("https://")) continue;
    let parsed;
    try {
      parsed = new URL(rawUrl);
    } catch {
      continue;
    }
    parsed.hash = "";
    const normalized = parsed.toString();
    if (seen.has(normalized)) continue;
    seen.add(normalized);

    const lastSeg = parsed.pathname.split("/").filter(Boolean).pop() || "";
    const extMatch = lastSeg.match(/\.([a-z0-9]{1,8})$/i);
    const ext = extMatch ? extMatch[1].toLowerCase() : "";
    const label = (el.getAttribute("download") || el.textContent || lastSeg || parsed.hostname)
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 72);
    links.push({ url: normalized, label, ext, name: lastSeg });
  }
  sendResponse({ links });
  return false;
});

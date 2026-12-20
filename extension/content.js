// Holding Alt while clicking a download link lets the browser handle that one click directly.
document.addEventListener(
  "click",
  (event) => {
    // A page script can dispatch synthetic clicks; only a real, trusted user click may bypass.
    if (!event.isTrusted || !event.altKey) return;
    const link = event.target && event.target.closest ? event.target.closest("a[href], area[href]") : null;
    if (!link) return;
    try {
      chrome.runtime.sendMessage({ type: "alt_bypass", url: link.href });
    } catch {
      // Extension context may be reloading.
    }
  },
  true
);

// Buckets used by the Batch Link Grabber: download-attributed or known file links come first so a
// page with hundreds of navigation links still surfaces its actual files.
const DOWNLOAD_EXTS = new Set([
  "zip", "7z", "rar", "tar", "gz", "tgz", "xz", "bz2", "zst",
  "exe", "msi", "msix", "iso", "img", "dmg", "deb", "rpm", "appimage",
  "mp4", "mkv", "webm", "mov", "mp3", "flac", "wav", "ogg", "m4a",
  "pdf", "epub", "docx", "xlsx", "pptx", "csv", "txt", "md",
  "png", "jpg", "jpeg", "webp", "gif", "svg",
]);
const MAX_SCAN_ELEMENTS = 2000;
const MAX_RESULT_LINKS = 200;

function isDownloadLink(el, ext) {
  return (el.hasAttribute && el.hasAttribute("download")) || DOWNLOAD_EXTS.has(ext);
}

chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  if (!message || message.type !== "collect_links") {
    return false;
  }
  // Only our own extension (the popup, via tabs.sendMessage) may harvest page links; another
  // extension messaging this content script gets no response.
  if (!sender || sender.id !== chrome.runtime.id) {
    return false;
  }
  const seen = new Set();
  const priority = [];
  const plain = [];
  const elements = document.querySelectorAll("a[href], area[href], video[src], audio[src], source[src]");
  let scanned = 0;
  for (const el of elements) {
    if (scanned >= MAX_SCAN_ELEMENTS) break;
    scanned += 1;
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
    const rawDownload = el.getAttribute ? el.getAttribute("download") || "" : "";
    const downloadName = rawDownload
      .split(/[/\\]/)
      .pop()
      .replace(/[\u0000-\u001f\u007f]/g, "")
      .trim();
    const effectiveName =
      downloadName && downloadName !== "." && downloadName !== ".."
        ? downloadName
        : lastSeg;
    const downloadExtMatch = downloadName.match(/\.([a-z0-9]{1,8})$/i);
    const pathExtMatch = lastSeg.match(/\.([a-z0-9]{1,8})$/i);
    const extMatch = downloadExtMatch || pathExtMatch;
    const ext = extMatch ? extMatch[1].toLowerCase() : "";
    const label = (downloadName || el.textContent || lastSeg || parsed.hostname)
      .replace(/\s+/g, " ")
      .trim()
      .slice(0, 72);
    const entry = { url: normalized, label, ext, name: effectiveName };
    if (isDownloadLink(el, ext)) {
      priority.push(entry);
    } else {
      plain.push(entry);
    }
  }
  const links = priority.concat(plain).slice(0, MAX_RESULT_LINKS);
  sendResponse({ links });
  return false;
});

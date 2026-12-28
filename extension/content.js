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
// LG-R19-001: bound page-supplied URL/name sizes before they enter the popup
// (legit signed URLs are well under 32 KiB); oversize entries are skipped
// silently — `collect_links` has no dropped-counter channel back to the popup.
const MAX_URL_CHARS = 32768;
const MAX_NAME_CHARS = 1024;

function isDownloadLink(el, ext) {
  return (el.hasAttribute && el.hasAttribute("download")) || DOWNLOAD_EXTS.has(ext);
}

// Extension-side hygiene for the `download` attribute only (the app-side sanitizer in
// `src/core/filename.rs` remains the authority): strip bidi/zero-width controls, map
// Windows-illegal filename characters to `_`, trim trailing dots/spaces and leading dots,
// and prefix reserved device names so a hinted filename can never be a device name.
function cleanDownloadName(rawDownload) {
  // Bound page-supplied input before any regex work: only the tail can
  // survive the name cap anyway (basename is at the end).
  const bounded = typeof rawDownload === "string" ? rawDownload.slice(-4096) : "";
  let name = bounded
    .split(/[/\\]/)
    .pop()
    .replace(/[\u0000-\u001f\u007f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g, "")
    .replace(/[<>:"|?*]/g, "_")
    .trim()
    .replace(/[. ]+$/, "")
    .replace(/^\.+/, "");
  // Superscript digits (¹²³) are treated as their ASCII equivalents by Windows for
  // device names; folding them here keeps `COM¹` from slipping past the check.
  // Windows ignores trailing spaces/dots on the stem, so `CON .txt` still hits the
  // device (mirrors `trim_name_end` on the app side): compare after trimming them.
  const stem = (name.split(".")[0] || "")
    .replace(/[¹²³]/g, (digit) => (digit === "¹" ? "1" : digit === "²" ? "2" : "3"))
    .replace(/[. ]+$/, "");
  if (/^(con|prn|aux|nul|conin[$]|conout[$]|com[1-9]|lpt[1-9])$/i.test(stem)) {
    name = `_${name}`;
  }
  return name;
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
    // Parse first and check the (normalised) scheme: URL schemes are case-insensitive,
    // so "HTTP://…" must not be skipped by a case-sensitive prefix check (LG-046).
    let parsed;
    try {
      parsed = new URL(rawUrl);
    } catch {
      continue;
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") continue;
    parsed.hash = "";
    const normalized = parsed.toString();
    if (normalized.length > MAX_URL_CHARS) continue;
    if (seen.has(normalized)) continue;
    seen.add(normalized);

    const lastSeg = parsed.pathname.split("/").filter(Boolean).pop() || "";
    const rawDownload = el.getAttribute ? el.getAttribute("download") || "" : "";
    const downloadName = cleanDownloadName(rawDownload);
    // Oversize names are truncated (extension preserved), not dropped:
    // losing the whole link over a long path segment is worse than a
    // shortened suggested filename the app sanitizes again anyway.
    let effectiveName = downloadName ? downloadName : lastSeg;
    if (effectiveName.length > MAX_NAME_CHARS) {
      const extMatch = effectiveName.match(/\.[a-z0-9]{1,8}$/i);
      const ext = extMatch ? extMatch[0] : "";
      effectiveName =
        Array.from(effectiveName.slice(0, effectiveName.length - ext.length))
          .slice(0, MAX_NAME_CHARS - ext.length)
          .join("") + ext;
    }
    const downloadExtMatch = downloadName.match(/\.([a-z0-9]{1,8})$/i);
    const pathExtMatch = lastSeg.match(/\.([a-z0-9]{1,8})$/i);
    const extMatch = downloadExtMatch || pathExtMatch;
    const ext = extMatch ? extMatch[1].toLowerCase() : "";
    // First pass only: `textContent` is deferred to the kept entries below, so a page with
    // hundreds of links never pays for (or triggers getters/layout of) dropped labels.
    const entry = {
      url: normalized,
      ext,
      name: effectiveName,
      downloadName,
      lastSeg,
      hostname: parsed.hostname,
      el,
    };
    if (isDownloadLink(el, ext)) {
      priority.push(entry);
    } else {
      plain.push(entry);
    }
  }
  const links = priority
    .concat(plain)
    .slice(0, MAX_RESULT_LINKS)
    .map((entry) => {
      // Same bidi/control strip as cleanDownloadName: page-controlled `textContent`
      // (and a raw path segment) must not smuggle RTL-override/zero-width controls
      // into the popup label that later becomes a suggested filename.
      // Truncate the raw label before regex work (a page can carry
      // megabytes of textContent) and by code point, so a surrogate pair
      // is never split at the cap.
      const rawLabel = String(
        entry.downloadName || entry.el.textContent || entry.lastSeg || entry.hostname || ""
      ).slice(0, 512);
      const label = Array.from(
        rawLabel
          .replace(/[\u0000-\u001f\u007f\u061c\u200b-\u200f\u202a-\u202e\u2066-\u2069\ufeff]/g, "")
          .replace(/\s+/g, " ")
          .trim()
      )
        .slice(0, 72)
        .join("");
      return { url: entry.url, label, ext: entry.ext, name: entry.name };
    });
  sendResponse({ links });
  return false;
});

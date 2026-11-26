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

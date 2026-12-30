# Browser Permissions Audit

Date: 2026-12-30
Scope: Manifest V3 permissions, host access, content-script injection, cookie flow, and extension message boundaries.

## Result

The audit found one safely removable permission: **`tabs`**. LeanGet already requests HTTP/HTTPS host permissions, which grant access to the sensitive `Tab` fields needed on matching web pages. The separate `tabs` permission therefore widened access to unrelated schemes (including browser-internal pages) without adding functionality for LeanGet's supported HTTP/HTTPS workflows.

The manifest no longer requests `tabs`. Source inspection found these relevant calls: `popup.js` uses `tabs.query({ active: true, currentWindow: true })` and reads `tab.url`; `background.js` uses `tabs.get()` and reads `tab.url` / `tab.incognito`; `popup.js` uses `tabs.sendMessage()` for Batch Grabber; and the batch router resolves the live tab through `tabs.get()`. These methods do not themselves require the `tabs` permission. The only sensitive tab field read by LeanGet is `url`; the non-sensitive `incognito` property is also used. The existing HTTP/HTTPS host permissions authorize `url` for matching web tabs. On browser-internal pages, `tab.url` may be unavailable, and the popup already handles that by not showing the per-site control.

## Permission and access map

| Grant | Actual use | Decision |
|---|---|---|
| `downloads` | `downloads.onCreated`, `pause`, `search`, `resume`, `cancel`, and `erase` for eligible handoffs and safe fallback. | Keep. Core interception path. |
| `cookies` | `cookies.getAllCookieStores()` and `cookies.getAll({ url, storeId })`; cookies are filtered for same-site and secure transport before handoff. | Keep. Required for authenticated downloads. |
| `host_permissions` for HTTP/HTTPS | Cookie access for arbitrary download origins; also exposes matching HTTP(S) tab URL fields. | Keep for now. This is an explicit product decision, not an accidental leftover. |
| `contextMenus` | Create the link context menu and handle its click. | Keep. Core user-initiated entry point. |
| `nativeMessaging` | `runtime.sendNativeMessage()` to the local LeanGet host. | Keep. Core app bridge. |
| `storage` | Local settings plus session-scoped Alt+Click bypass, badge count, and last-denial notice. | Keep. |
| `alarms` | Restore/clear the temporary badge after its display interval. | Keep. |
| `tabs` | Previously declared alongside broad HTTP/HTTPS host access. | Removed as redundant for the fields LeanGet reads. |

The extension also declares a static content script for all HTTP/HTTPS pages. It installs a small trusted Alt+Click listener; page links are collected only after the user opens the popup and presses **Grab Links**. This broad page coverage is a separate capability from the `tabs` API permission.

## Data-flow and trust boundaries checked

- Automatic interception starts at `chrome.downloads.onCreated`; the worker checks eligibility before pausing a browser download.
- Cookie collection is URL-scoped and uses the matching cookie store. Incognito downloads fail closed if the incognito store cannot be resolved.
- The context-menu path is explicitly user initiated.
- Batch collection is initiated by the popup. `content.js` accepts `collect_links` only from this extension, and the worker's `sender.js` gate accepts cookie/batch/ping requests only from `popup.html`.
- The content script can send only the Alt+Click bypass signal; it cannot ask the worker for cookies or queue downloads. Because Chromium omits `DownloadItem.tabId`, the bypass binds to `tabId` where present and otherwise to expiry, exact hash-stripped URL, `incognito`, and `pageUrl`/`referrer` origin (keeping empty `no-referrer` allowed), with one-shot consume on use. `all_frames: true` remains intentionally disabled so `collect_links` is not exposed in iframes (`Alt+Click` inside iframes is a known limit).
- Cookies are forwarded to the native app for the selected download, remain memory-only in the app, and are not persisted with queue or resume metadata (see `PRIVACY.md`).

## Why the broad HTTP/HTTPS grants remain

The existing product decision is to support authenticated downloads from arbitrary HTTP/HTTPS sites without asking for per-site permission at interception time. The same broad content-script match coverage preserves Alt+Click on arbitrary web pages. Replacing these with optional host permissions would change user-visible behavior and requires a separate product decision and a complete browser matrix (Chrome, Edge, Brave), including automatic interception, context-menu downloads, Alt+Click, Batch Link Grabber, cookie isolation, and permission revocation.

No attempt was made to silently trade away those features. A narrower opt-in model remains a possible future product mode, not a safe manifest-only cleanup.

## Regression guard and verification

- Added `extension/permissions.test.js` as a manifest-level regression guard. It asserts that the `tabs` grant stays absent while `cookies`, HTTP/HTTPS host access, and HTTP/HTTPS content-script matches remain present. It does **not** simulate Chromium permission enforcement or prove runtime behavior.
- Added the test to the pinned Node test set in CI and `scripts/verify.ps1`, and to the RUNBOOK command list.
- The manifest test and the full pinned Node suite passed in Windows PR-CI #182 on exact head `2b980b6cdc141c0492c238db85901109aed66599`. The same run passed the headless Chrome for Testing extension runtime smoke test. The opt-in live DNS-rebinding job was skipped. These CI results do not simulate Chromium permission enforcement across every browser version or prove interactive behavior in an existing user profile; Chrome/Edge/Brave profile installation, permission revocation, and native-host behavior still need a Windows-host matrix.

## References

- Chromium Tabs API permissions: https://developer.chrome.com/docs/extensions/reference/api/tabs
- Declaring host and optional permissions: https://developer.chrome.com/docs/extensions/develop/concepts/declare-permissions
- Chrome Web Store excessive-permission guidance: https://developer.chrome.com/docs/webstore/troubleshooting

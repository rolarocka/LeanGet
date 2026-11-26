# Privacy Policy for LeanGet

_Last updated: 2026-11-26_

LeanGet is an open-source, local-first Windows 11 download manager and companion Chromium Manifest V3 extension. It is built to perform transfers directly on your machine without accounts, telemetry, or third-party tracking.

## 1. No Telemetry, Analytics, or Accounts

- LeanGet collects **zero telemetry, usage analytics, crash reports, advertising identifiers, or device fingerprints**.
- LeanGet requires **no user account, login, or license server** and makes **no background phone-home or update-check network requests**.

## 2. Network Requests

- **`leanget.exe`** connects only to:
  - The download URLs you explicitly submit (via the UI, drag-and-drop `.url` shortcuts, CLI/single-instance launch, or the browser extension).
  - An **HTTP proxy** only if you explicitly configure one in **Settings → HTTP Proxy**.
- **`leanget-host.exe`** makes **no network connections**; it bridges JSON messages locally between your browser and `leanget.exe` over the Windows Named Pipe `\\.\pipe\LeanGet.IPC`.
- TLS connections use `rustls` with Windows native certificate roots (`rustls-native-certs`).

## 3. Browser Extension Permissions & Data Handling (`extension/`)

The companion Chromium MV3 extension (`LeanGet`) requests the following permissions solely to hand downloads off to `leanget.exe`:

| Permission | Purpose |
|---|---|
| `downloads` | Detect newly created browser downloads above the configured size threshold, pause them while checking handoff eligibility, cancel/erase the duplicate browser item after confirmed handoff, or resume if skipped. |
| `cookies` & `host_permissions` (`http://*/*`, `https://*/*`) | Read cookies for the specific URL being downloaded so authenticated sessions work in LeanGet. Incognito downloads query only the matching incognito cookie store and return `null` rather than falling back to the regular profile store. |
| `contextMenus` | Provide the *"Download with LeanGet"* right-click menu on links. |
| `nativeMessaging` | Communicate with the local `dev.rolarocka.leanget` native messaging host (`leanget-host.exe`). |
| `storage` | Store extension settings (`enabled`, `minSizeMB`, `disabledSites`) locally in `chrome.storage.local`. |
| `alarms` | Clear the temporary extension badge indicator (`↓` / `ERR`). |
| `tabs` | Identify the active tab's hostname for the per-site pause toggle in the popup and resolve the matching cookie store. |
| Content script (`extension/content.js`) | Listens locally for `Alt+Click` on links (`<a>` / `<area>`) so you can bypass LeanGet interception for a single click. It reads no page text, form inputs, or browsing history. |

## 4. Credential & Token Hygiene

- **Cookies stay in memory**: Forwarded session cookies are tagged `#[serde(skip_serializing)]` in `src/core/model.rs` and are **never written to disk** (`state.toml`, `config.toml`, or `.leanget.meta`). Only a boolean `had_cookies` flag is saved so expired cookie-gated downloads do not wipe partial data after restart.
- **URL token redaction**: Error messages and persisted failure strings run through `src/core/log_redact.rs` (`redact_log_text`) to mask signed query parameters and tokens (`token`, `sig`, `signature`, `x-amz-*`, `x-goog-*`, Azure SAS parameters `sv`/`se`/`sp`/`sr`/`st`, `auth`, `key`, `hdnea`).

## 5. Local Files, Clipboard, and Registry Storage

Everything LeanGet persists stays locally under your Windows user profile:

- **Settings**: `%APPDATA%\LeanGet\config.toml` (download folder, theme/appearance, proxy URL, mini-view position/transparency, auto-extract preference, limits).
- **Transfer queue state**: `%APPDATA%\LeanGet\state.toml` (queue items, filenames, source URLs, byte counts, failure reasons, timestamps; corrupted files are rotated to `.corrupt` backups locally).
- **In-progress download artifacts**: `<target>.leanget.part` and `<target>.leanget.meta` inside your chosen download folder until finalized.
- **Native Messaging registration (optional)**: Clicking **Register Native Host** in Settings writes `%APPDATA%\LeanGet\leanget-host.json` and `HKCU\Software\{Google\Chrome,BraveSoftware\Brave-Browser,Microsoft\Edge}\NativeMessagingHosts\dev.rolarocka.leanget`.
- **Autostart (optional)**: Toggling **Start with Windows** manages `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\LeanGet`.
- **Clipboard monitor (Full Window only)**: While the main window is open, LeanGet checks clipboard text locally to pre-fill direct HTTP/HTTPS download URLs or match SHA-256 digests during hash verification. Clipboard contents are never transmitted anywhere.

## 6. Deleting Your Data

You can remove all locally stored LeanGet data at any time by:

1. Removing individual items or deleting downloaded files from the UI (`Shift+Click` delete removes the file from disk as well).
2. Unregistering the extension host / autostart from **Settings** (or removing `%APPDATA%\LeanGet\`).
3. Removing the browser extension from `chrome://extensions` (`brave://extensions`, `edge://extensions`), which clears `chrome.storage.local`.

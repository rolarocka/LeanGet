# Privacy Policy for LeanGet

_Last updated: 2026-12-30_

LeanGet is a local-first Windows 11 download manager and companion Chromium Manifest V3 extension, licensed under GPL-3.0-only. It is built to perform transfers directly on your machine without accounts, telemetry, or third-party tracking.

## 1. No Telemetry, Analytics, or Accounts

- LeanGet collects **zero telemetry, usage analytics, crash reports, advertising identifiers, or device fingerprints**.
- LeanGet requires **no user account, login, or license server** and makes **no background phone-home or update-check network requests**.

## 2. Network Requests

- **`leanget.exe`** connects only to:
  - The download URLs you explicitly submit (via the UI, drag-and-drop `.url` shortcuts, CLI/single-instance launch, or the browser extension).
  - An **HTTP proxy** only if you configure one in **Settings → HTTP Proxy**, or if the standard `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` environment variables are set (the HTTP client's normal system-proxy handling).
  - GitHub, **only** when you click **Check for updates** (and then **Download**) in Settings — never automatically on startup or in the background:
    - **Installed copy:** the update feed `github.com/rolarocka/LeanGet/releases/latest/download/releases.win.json` and, after you click **Download**, the update package from the version-specific release named in the feed (`releases/download/v<version>/`). GitHub redirects these downloads to its file servers.
    - **Portable ZIP:** the GitHub Releases API (`api.github.com/repos/rolarocka/LeanGet/releases/latest`).

    Each request carries no identifier beyond the standard `User-Agent: LeanGet/<version>` header (plus the usual HTTP transport headers such as `Host` and `Accept-Encoding`), sends no cookies or account data, and uses your configured proxy. Like every web server, GitHub sees your IP address; see GitHub's own privacy statement. A downloaded update is installed only when you click **Restart to update** or when you quit LeanGet afterwards.
    - **Update integrity (installed copy):** `releases.win.json` is trusted only with a valid Ed25519 signature in the sibling `releases.win.json.sig`, verified against a public key pinned in the app (`src/core/app_update.rs`); the signature covers the exact feed bytes, so a compromised GitHub release cannot forge a feed that points at a malicious package with a matching hash. Velopack verifies the package download against the size and SHA-256 in that authenticated feed. After a successful download LeanGet records those two values locally in `%APPDATA%\LeanGet\pending_update.toml` and re-checks the staged package against them immediately before applying; a package staged without a matching local record (for example by an older LeanGet build) is refused and deleted, and the next update check re-downloads it through the signed feed. There is still **no Authenticode publisher signature** on the binaries themselves (recorded owner decision), so Windows SmartScreen may show an unknown-publisher prompt; the cryptographic trust anchor for updates is the pinned feed key, held offline by the project owner.
- **Links in Settings** (*Source code*, the release page after an update check) open in your **default browser**. LeanGet hands the address to Windows and does not contact the site itself.
- **Browser extension ↔ app:** every message carries a protocol number, and LeanGet's reply includes its version number so the extension popup can show it. This stays on your computer.
- **`leanget-host.exe`** makes **no network connections**; it bridges JSON messages locally between your browser and `leanget.exe` over a per-user Windows Named Pipe (`\\.\pipe\LeanGet.IPC.<random>`, discovered via `%LOCALAPPDATA%\LeanGet\ipc-pipe`).
- TLS connections use `rustls` with the bundled Mozilla root certificates (`webpki-roots`). The Windows certificate store is not consulted, so certificates that are only trusted through a corporate or locally installed root will not validate.

## 3. Browser Extension Permissions & Data Handling (`extension/`)

The companion Chromium MV3 extension (`LeanGet`) requests the following permissions solely to hand downloads off to `leanget.exe`:

| Permission | Purpose |
|---|---|
| `downloads` | Detect newly created browser downloads above the configured size threshold, pause them while checking handoff eligibility, cancel/erase the duplicate browser item after confirmed handoff, or resume if skipped. |
| `cookies` & `host_permissions` (`http://*/*`, `https://*/*`) | Read cookies for the specific URL being downloaded so authenticated sessions work in LeanGet. These host permissions also expose sensitive tab URL fields for matching HTTP(S) tabs; the separate `tabs` permission is intentionally not requested. Incognito downloads query only the matching incognito cookie store and return `null` rather than falling back to the regular profile store. |
| `contextMenus` | Provide the *"Download with LeanGet"* right-click menu on links. |
| `nativeMessaging` | Communicate with the local `dev.rolarocka.leanget` native messaging host (`leanget-host.exe`). |
| `storage` | Store extension settings (`enabled`, `minSizeMB`, `disabledSites`) locally in `chrome.storage.local`. |
| `alarms` | Clear the temporary extension badge indicator (`↓` / `ERR`). |
| Content script (`extension/content.js`) | Listens locally for `Alt+Click` bypass on download links and, **only when you click Grab Links in the popup**, reads visible `<a href>`, `<area href>`, `<video src>`, `<audio src>`, and `<source src>` URLs on the active tab so you can choose which files to download. The list stays in the extension popup; only the links you select are sent to LeanGet. No page content is stored or sent anywhere else. |

### Accepted risk: cookies grant

The extension requests `cookies` and the host permissions `http://*/*` / `https://*/*` for **all** HTTP(S) sites, not per site. This is a deliberate product decision (2026-12-14): authenticated downloads of arbitrary sites must work without a per-site approval step, and a per-site opt-in would break authenticated link harvesting for sites the user has not visited with the popup yet. The separate `tabs` permission was removed in the browser-permissions audit (2026-12-30): Chromium host permissions already expose the sensitive tab fields LeanGet reads for matching HTTP(S) pages, while `tabs` would additionally expose those fields for unrelated schemes.

Mitigations already in the extension and app:

- **Popup-only sender gate**: the background worker hands out cookies (and queues downloads) only for requests from the extension's own popup; web pages and the content script cannot ask for them (`extension/sender.js`).
- **No injection sinks**: the popup writes through `textContent`, never `innerHTML`, and no page-supplied HTML is rendered. No remote code is loaded; the extension ships only local `.js` files under the MV3 default CSP (the popup additionally carries an explicit restrictive CSP meta tag).
- **Cookie scope in the app**: cookies are memory-only (never written to `state.toml`, `config.toml` or `.leanget.meta`), are sent only to the origin they were collected for, and incognito downloads query only the incognito cookie store.
- **No automatic harvesting**: cookies are read for a download URL at handoff time, not swept across browsing history, and only for downloads the user actually hands to LeanGet.

Residual risk: any compromise of the extension context (a compromised unpacked copy, a future popup/worker injection bug) can read cookies for every site the user is logged in to. That blast radius is accepted rather than mitigated by a permission split.

Revisit trigger: before a public store listing, if Chromium review requires narrower permissions, or on any concrete XSS/injection finding in the extension. A revisit means moving `cookies` and the host permissions to `optional_permissions`/`optional_host_permissions` with a per-site opt-in at first intercept, then re-running every Node suite (`extension\*.test.js` plus `packaging\sign-release-feed.test.js` and `packaging\gen-third-party-licenses.test.js`).

## 4. Credential & Token Hygiene

- **Cookies stay in memory**: Forwarded session cookies are tagged `#[serde(skip_serializing)]` in `src/core/model.rs` and are **never written to disk** (`state.toml`, `config.toml`, or `.leanget.meta`). Only a boolean `had_cookies` flag is saved so expired cookie-gated downloads do not wipe partial data after restart.
- **URL userinfo is memory-only**: any `user:pass@` part of a download URL is converted at ingestion into an in-memory `Authorization: Basic` header (sent only to the original origin) and stripped from the stored URL — it never reaches `state.toml` or `.leanget.meta`. Signed query parameters in download URLs and referrers are DPAPI-sealed at rest (below); filenames and target paths in the queue file stay plaintext, so still treat it as private.
- **Referrers are DPAPI-sealed at rest**: the persisted referrer (often a token-bearing page URL) is sealed with Windows DPAPI for the current user plus an application-specific entropy value (`dpapi1:`-prefixed ciphertext in `state.toml`, `src/io/dpapi.rs`) and unsealed at load; state files from older builds (plaintext referrers, and DPAPI blobs sealed before the entropy was added) still load and migrate on the next save. A referrer sealed for a different Windows user or machine is dropped on load (one log line) instead of failing the load.
- **Download (row) URLs are DPAPI-sealed at rest**: the queue-row URL in `state.toml`, including any signed query parameters, is sealed the same way as referrers (`dpapi1:`-prefixed ciphertext for the current Windows user plus application-specific entropy, `src/io/dpapi.rs`, sealed through the shared seal cache in `src/config.rs`) and unsealed at load. State files from older builds (plaintext row URLs) still load and migrate on the next save; once a file carries the `sealed_url_v1` marker, a plaintext row URL in it is treated as a hand-edited downgrade and dropped (the row is kept with its URL cleared) instead of being trusted. A row URL sealed for a different Windows user or machine is likewise cleared on load (one log line, row kept) instead of failing the load, and if sealing fails at save time the URL is dropped for that save rather than written in plaintext. This also covers incognito rows; their filename and target path remain plaintext (section 5).
- **Resume-metadata URLs are DPAPI-sealed at rest**: the URL stored in the `<target>.leanget.meta` resume file (in your download folder, which may be synced or shared) is sealed with Windows DPAPI for the current user plus an application-specific entropy value (`dpapi1:`-prefixed ciphertext, `src/io/dpapi.rs`) and unsealed at load; a meta file from an older build (plaintext URL or a legacy no-entropy blob) still loads and is re-sealed on the next save, and a meta sealed for a different Windows user or machine is discarded at load (fresh start, one log line) instead of resuming from it. If sealing fails, the resume snapshot is skipped for that tick rather than written in plaintext.
- **Proxy credentials are DPAPI-sealed at rest**: a configured proxy URL that carries userinfo (`http://user:pass@proxy:8080`) is stored sealed (`dpapi1:` ciphertext for the current Windows user, with an application-specific entropy value for new seals and a legacy fallback for older blobs) in `config.toml` and unsealed at load; a proxy without credentials is stored as a plain host URL. Copying `config.toml` to another Windows user or machine drops the sealed proxy URL at load (one log line) and blocks downloads with a visible proxy error until you reconfigure the proxy — it never silently connects directly.
- **Cookies only from the extension itself**: the extension's background worker hands out cookies (and queues batch downloads) only for requests from its own popup; web pages and the content script cannot ask for them. LeanGet sends cookies only to the origin they were collected for, never to a redirect target on another host.
- **Referrer scope**: the full page address is sent only to the same site. Requests that may be redirected (the size probe) and requests to other sites receive only the page origin (`https://host`), and redirect hops never receive the download URL as referrer.
- **URL token redaction**: Error messages, persisted failure strings, and optional NTFS `:Zone.Identifier` (`Mark of the Web`) `HostUrl`/`ReferrerUrl` metadata run through `src/core/log_redact.rs` (`redact_log_text`) to mask signed query parameters and tokens (`token`, `access_token`, `refresh_token`, `id_token`, `sig`, `signature`, `x-amz-*`, `x-goog-*`, Azure SAS parameters `sv`/`se`/`sp`/`sr`/`st`, `client_secret`, `password`, `code`, `auth`, `key`, `hdnea`, `session`, `ticket`, `auth_token`, `api_key`, `session_id`, `jwt`), URL userinfo (`https://user:pass@host/`), and C0/C1 control characters.

## 5. Local Files, Clipboard, and Registry Storage

Everything LeanGet persists stays locally under your Windows user profile (or `<exe_dir>\data\` in Portable Mode when `portable.flag` is present):

- **Settings**: `%APPDATA%\LeanGet\config.toml` (download folder, theme/appearance, proxy URL — DPAPI-sealed when it carries credentials, section 4 — mini-view position/transparency/backdrop/auto-collapse, archive/Recycle Bin/MOTW options, site rules, schedule, limits).
- **Staged update digest**: `%APPDATA%\LeanGet\pending_update.toml` (version, file name, byte size and SHA-256 that the signed update feed announced for a package you downloaded from GitHub, used for the pre-apply integrity re-check; overwritten by the next download and contains no personal data).
- **Update-feed high-water mark**: `%APPDATA%\LeanGet\feed_highest_version.txt` (the highest `major.minor.patch` version ever seen in a signed update feed, used to refuse a replayed older feed; contains no personal data).
- **Transfer queue & local stats**: `%APPDATA%\LeanGet\state.toml` (queue items, filenames, source URLs (userinfo credentials stripped, DPAPI-sealed at rest, see section 4), referrer (DPAPI-sealed at rest, see section 4) and user-agent strings, ETag/Last-Modified validators, byte counts, segment progress, expected/verified SHA-256, failure reasons, timestamps, cumulative byte/count/peak-speed counters; cookies and URL credentials are never included; corrupted files are rotated to `.corrupt` backups locally). Download URLs can contain signed query parameters, but they and the referrers are DPAPI-sealed at rest (section 4); filenames, target paths, validators and failure reasons stay plaintext, so still treat the file as private. Error text and Mark-of-the-Web metadata are additionally redacted.
- **Incognito downloads**: cookies are isolated exactly like regular downloads (only the incognito cookie store is queried, never the regular profile), but the resulting row — URL (DPAPI-sealed at rest, section 4), filename and target path (plaintext) — is persisted in `state.toml` like any other download and survives closing the incognito window until you remove the row.
- **Diagnostics log**: `%APPDATA%\LeanGet\leanget.log` (start time, executable path, window mode changes, exit, panic messages with thread and source location, update-application notes (`velopack: ...`), and window-creation failure notes; rotated to `leanget.log.old` at 256 KiB). A release build has no console, so this local log is how a failed start can be explained. It is never uploaded.
- **In-progress download artifacts**: `<target>.leanget.part` and `<target>.leanget.meta` inside your chosen download folder until finalized. The `.meta` file stores the URL (DPAPI-sealed at rest, section 4), ETag/Last-Modified validators, sizes and segment offsets; cookies are never included.
- **IPC discovery file**: `%LOCALAPPDATA%\LeanGet\ipc-pipe` (the pipe name that lets `leanget-host.exe` reach the running app on the per-user Named Pipe; removed on clean exit and discarded as stale after a crash; contains no personal data).
- **Native Messaging registration**: The **Set up in Chrome / Edge / Brave** buttons in Settings (and the installer during installation or update) write `%APPDATA%\LeanGet\leanget-host.json` and `HKCU\Software\{Google\Chrome,BraveSoftware\Brave-Browser,Microsoft\Edge}\NativeMessagingHosts\dev.rolarocka.leanget`. A normal launch does not change this registration. Nothing is written outside your user profile (`HKCU`).
- **Installer (optional)**: The `LeanGet.App-win-Setup.exe` installer (Velopack) installs into `%LOCALAPPDATA%\LeanGet.App\` without administrator rights and registers the browser bridge for that folder. Downloaded updates wait in `%LOCALAPPDATA%\LeanGet.App\packages\` until they are applied. Uninstalling through **Windows Settings → Apps** removes the program folder, the bridge registration, its manifest and the autostart entry; your settings and queue in `%APPDATA%\LeanGet\` stay unless you delete them. The portable ZIP installs nothing.
- **Autostart (optional)**: Toggling **Start with Windows** manages `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\LeanGet`.
- **Legal notices (optional)**: Opening the license, third-party or privacy text from **Settings → About** unpacks the embedded document into a fresh `%TEMP%\LeanGet-notices.<pid>.<seq>.<nanos>\` folder (a per-open name, so a pre-planted junction at a fixed path cannot redirect it) and opens it in your default text viewer.
- **Clipboard monitor (Full Window only)**: While the main window is open, LeanGet checks clipboard text locally to pre-fill direct HTTP/HTTPS download URLs or match SHA-256 digests during hash verification. Clipboard contents are never transmitted anywhere.

## 6. Deleting Your Data

You can remove all locally stored LeanGet data at any time by:

1. Removing individual items or deleting downloaded files from the UI (`Shift+Click` delete removes the file from disk as well).
2. Turning off **Start with Windows** in Settings for the autostart entry, and removing `%APPDATA%\LeanGet\leanget-host.json` plus the `HKCU\Software\{Google\Chrome,BraveSoftware\Brave-Browser,Microsoft\Edge}\NativeMessagingHosts\dev.rolarocka.leanget` keys to remove the extension host registration (or removing `%APPDATA%\LeanGet\` entirely).
3. If you used the installer: uninstall **LeanGet** in **Windows Settings → Apps**, then delete `%APPDATA%\LeanGet\` if you also want your settings, queue and log gone.
4. Removing the browser extension from `chrome://extensions` (`brave://extensions`, `edge://extensions`), which clears `chrome.storage.local`.

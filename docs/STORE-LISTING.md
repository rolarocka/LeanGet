# Store listing: Chrome Web Store and Microsoft Edge Add-ons

_Status 2026-12-11: prepared, not submitted. The store package was rebuilt and verified on
2026-12-11 (see GO-LIVE Gate 3); manifest-key custody is still unrecorded (section 3 below).
Needs the repository to be public first (the stores require a reachable privacy policy URL).
Blocked again since 2026-12-17: the repository is private, so the GitHub privacy-policy URL is
unreachable for store review until the repo is public again or the policy is hosted at a public URL
(for example the website)._

Why: the unpacked extension needs Developer mode, never updates itself and breaks when the folder it
was loaded from is deleted (an uninstall does exactly that). A store listing removes all three, and
LeanGet can then offer the extension through the registry, so the browser itself asks "Enable?".

## 1. Accounts and costs

| Store | Account | Cost | Covers |
|---|---|---|---|
| Chrome Web Store | Chrome Web Store developer account (Google account) | one-time 5 USD | Chrome, Brave (and other Chromium browsers that use the Chrome Web Store) |
| Microsoft Edge Add-ons | Microsoft Partner Center, individual developer | free | Edge |

## 2. Package

From the repository root (PowerShell):

```powershell
$out = Join-Path $env:TEMP 'leanget-extension'
Remove-Item $out -Recurse -Force -ErrorAction SilentlyContinue
Copy-Item -Recurse extension $out
Remove-Item "$out\*.test.js"
# The stores assign their own key; a "key" entry in an uploaded manifest is not wanted there.
$manifest = Get-Content "$out\manifest.json" -Raw | ConvertFrom-Json
$manifest.PSObject.Properties.Remove('key')
$manifest | ConvertTo-Json -Depth 10 | Set-Content "$out\manifest.json" -Encoding utf8NoBOM
Compress-Archive -Path "$out\*" -DestinationPath (Join-Path $env:TEMP 'leanget-extension.zip') -Force
```

Keep the version in `extension/manifest.json` equal to `Cargo.toml` so a bug report names one number.

## 3. Extension IDs after publishing

- **Edge Add-ons always assigns its own ID.** It will differ from the pinned ID.
- **Chrome Web Store** derives the ID from a key it generates. Keeping the pinned ID
  `dkkgnfiiopeaacamdenhhjpgglpgohfc` is only possible with the private key that belongs to the
  `key` in `manifest.json` (unverified: check Google's current upload rules before the first
  upload). If that private key is not available, accept the new ID; nothing depends on it any more.

After both listings are live:

1. Put the IDs into `src/io/native_host_reg.rs`:
   `CHROME_STORE_EXTENSION_ID = Some("<chrome id>")`, `EDGE_STORE_EXTENSION_ID = Some("<edge id>")`.
2. That alone switches on (a) the extra `allowed_origins` in the native host manifest
   (`allowed_extension_ids`), so the store extension may talk to `leanget-host.exe`, and (b) the
   registry offer in **Settings → Browser** (`offer_extension`), which uses the Chrome Web Store
   update URL for Chrome/Brave and the Edge Add-ons update URL for Edge.
3. Release a new LeanGet version. Its Velopack install/update hook rewrites the manifest with all
   IDs, so existing installs accept the store extension without any user action.
4. Update `README.md` ("Connect your browser") and the website: store links first, the unpacked
   route as fallback for developers.

The pinned ID stays allowed forever, so developers can keep loading `extension/` unpacked.

**Manifest-key custody (LG-038):** the private key behind the `key` in `manifest.json` is a long-term credential. Losing it breaks the pinned ID (fallback: accept the store-assigned ID above); leaking it lets anyone ship extension updates under the trusted pinned ID, which `leanget-host.exe` will keep accepting. Record *where the key is kept* (for example the password-manager entry that holds it) in this section — never the key itself. Custody location: **not yet recorded (owner action)**; do not submit a store build that relies on the pinned ID until it is. Re-checked 2026-12-11 across the working tree and the full git history: no location is recorded anywhere — the owner only needs to supply the whereabouts (for example the password-manager entry name), never the key itself. For the Ed25519 feed-signing key the primary location is recorded (RUNBOOK section 24 trap: `%LOCALAPPDATA%\LeanGet\signing\releases-win-ed25519.pem`, CI secret `LEANGET_FEED_SIGNING_KEY`); only its offline-backup whereabouts are unrecorded and likewise an owner action.

## 4. Listing texts

**Name:** LeanGet

**Short description (max 132 characters):**
Hands your downloads to LeanGet, a fast native Windows download manager. No telemetry, no account.

**Description:**

> LeanGet is a free, open-source download manager for Windows 11, written in Rust. This extension
> hands browser downloads to the LeanGet app on your computer, which downloads them with up to 8
> parallel connections, resumes after crashes and can verify SHA-256 checksums.
>
> - Downloads above a size you choose (default 1 MB) go to LeanGet automatically.
> - Right-click a link and pick "Download with LeanGet".
> - Hold Alt while clicking to let the browser handle a single download.
> - Batch Link Grabber: pick up to 200 links from a page by type.
> - Pause LeanGet per site from the popup.
>
> Requires the LeanGet app for Windows: https://github.com/rolarocka/LeanGet
>
> Privacy: no telemetry, no account, no servers. Everything goes from your browser to the LeanGet
> app on your own computer.

**Category:** Productivity (Chrome) / Productivity (Edge)

**Privacy policy URL:** `https://github.com/rolarocka/LeanGet/blob/main/PRIVACY.md` (or the website's
privacy page once it is live). Not reachable while the repository is private (since 2026-12-17); a
store submission needs a public URL first.

## 5. Single purpose and permission justifications

**Single purpose:** Hand downloads from the browser to the LeanGet download manager installed on
the same computer.

| Permission | Justification for the review form |
|---|---|
| `downloads` | Detects new downloads above the user's size threshold, pauses them, and cancels the browser copy once LeanGet has taken over (or resumes it if LeanGet is not available). |
| `cookies` | Logged-in downloads need the session cookies of the download's own site. They are read only for the URL being handed over and sent only to the local LeanGet app, never to a server. |
| `nativeMessaging` | The only way to talk to the LeanGet app on the user's computer (`dev.rolarocka.leanget`). |
| `contextMenus` | Adds "Download with LeanGet" to the link context menu. |
| `storage` | Stores the extension's own settings (on/off, size threshold, paused sites) locally. |
| `alarms` | Clears the short-lived toolbar badge after a handoff. |
| `tabs` | Reads the active tab's address for the per-site pause switch and for the Batch Link Grabber. |
| Host permissions `http://*/*`, `https://*/*` | Downloads can come from any site; cookies must be readable for that site, and the content script must see `Alt+Click` on any page. |
| Content script on all sites | Detects `Alt+Click` (bypass) locally and, only when the user clicks "Grab links" in the popup, lists the page's link addresses. Nothing is read or sent otherwise. |
| Remote code | None. All code ships in the package. |

**Data usage disclosures (Chrome):** The extension handles *authentication information* (cookies)
and *web history* (download and page addresses) only to perform its single purpose, transfers them
only to the local LeanGet app, does not sell them, does not use them for anything unrelated, and
does not use them for creditworthiness or lending.

## 6. Assets

- Icon 128×128: `extension/icons/icon-128.png`.
- Screenshots 1280×800 (Chrome) / 1280×800 or 640×400 (Edge): the popup next to a LeanGet window
  with a download that just arrived from the browser. Use the demo data from
  `docs/screenshots/` (RUNBOOK section 8), never real downloads, paths or account names.
- Small promo tile 440×280 (Chrome, optional): logo and "Downloads, handed to LeanGet".

## 7. After every extension change

- Bump `extension/manifest.json` and upload a new ZIP to both stores.
- Breaking message change: bump `IPC_PROTOCOL_VERSION` (`src/io/ipc.rs`) and `PROTOCOL_VERSION`
  (`extension/protocol.js`) together; `node extension/protocol.test.js` fails if they differ. Ship
  the app first: an app that is older than the extension refuses the newer requests, and the
  popup then tells the user to update LeanGet.

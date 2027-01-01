<div align="center">

# LeanGet

**The download manager that stays out of your way, until you need it to go fast.**

A native Windows 11 download manager written in **Rust**: multi-segment turbo downloads, a floating mini bar,<br>
and a tray mode that closes its visible windows while downloads keep running. No Electron, no WebView, no runtime to install, no telemetry.

[![License: GPL v3](https://img.shields.io/badge/license-GPL%20v3-blue.svg)](LICENSE)
![Written in Rust](https://img.shields.io/badge/written%20in-Rust-orange?logo=rust)
![Platform: Windows 11](https://img.shields.io/badge/platform-Windows%2011-0078D4)
![No Electron](https://img.shields.io/badge/Electron-none-lightgrey)
![Telemetry: none](https://img.shields.io/badge/telemetry-none-brightgreen)
[![Listed on Rustyard](https://rustyard.store/badge.svg)](https://rustyard.store/apps/leanget/)

<img src="docs/screenshots/main-dark.png" alt="LeanGet main window in the Carbon dark theme with active, completed and failed downloads" width="780">

**[Download the installer or portable ZIP from the latest release](https://github.com/rolarocka/LeanGet/releases/latest)**

</div>

---

## Why LeanGet?

| | |
|---|---|
| **Fast** | Every file is split into up to 8 parallel range segments. Fast workers steal the tail of slow ones, so the last 5% does not crawl. |
| **Native** | Rust from engine to pixels. The UI is GPU-rendered with [GPUI](https://github.com/zed-industries/zed) (the framework behind the Zed editor), not a browser in disguise. |
| **Light** | One self-contained ~10 MB executable plus a ~370 KB browser bridge. No .NET, no VC++ redistributable, no background service. |
| **Tough** | Crash-safe resume with strict `If-Range` validation. Pull the plug mid-download, pick up where you left off. |
| **Private** | Zero telemetry, no startup pings, signed URLs and tokens redacted from every log. Updates are a button you press, not a service that phones home. |
| **Pretty** | Windows 11 Mica, rounded corners, 10 curated presets, 10 accents, and theme tokens that are unit-tested for readable contrast. |

## Built for speed, all the way down

The app and its browser bridge are written in **Rust** (2024 edition) on top of **Tokio** for networking and **GPUI** for the interface. That choice is the product: memory safety without a garbage collector, fearless concurrency for the parallel segments, and a small static binary instead of a bundled browser. Everything that touches your files or the network — engine, UI, TLS, browser bridge — is Rust; only the small browser extension is JavaScript, because browsers require it. Speed is not one trick, it is a series of decisions that keep the network busy and the rest of your PC quiet:

- **Parallel segments with work-stealing.** A file is cut into 1 to 8 HTTP `Range` segments (4 by default). When a segment finishes early, its worker splits the largest remaining one and takes the back half, so all connections stay busy until the tail is too small to be worth splitting.
- **Small, fixed engine.** The download engine runs on a dedicated two-thread Tokio runtime. Disk writes are buffered in 256 KiB chunks and run on Tokio's blocking pool, so a slow disk never stalls the network loop or the UI.
- **No garbage collector, no web runtime.** Rust's ownership model means no GC pauses and no hidden runtime. The UI reads immutable engine snapshots 20 times per second; the download list is shared by reference (`Arc`), and only the rows you can see are rendered.
- **GPU-rendered, closable to tray.** The window is drawn by the GPU through DirectX. Close it to the tray and LeanGet removes its visible windows while downloads keep running; the app stays resident in the tray and its GPUI/DirectX platform remains loaded (no zero-VRAM claim).
- **Global speed limiter.** A shared token bucket throttles all downloads together, live, without restarting a single transfer.
- **Static build.** Both executables link the C runtime statically and load system DLLs from `System32` only: copy them anywhere and they start.

## A quick look

<table>
  <tr>
    <td width="50%"><img src="docs/screenshots/main-light.png" alt="LeanGet main window in the Off-White light theme"></td>
    <td width="50%"><img src="docs/screenshots/settings-dark.png" alt="LeanGet settings with theme presets and accent colors"></td>
  </tr>
  <tr>
    <td align="center"><sub><b>Light or dark.</b> Per-segment progress bars show where the work is happening.</sub></td>
    <td align="center"><sub><b>Make it yours.</b> Presets, accents, custom hex colors, Mica or Acrylic.</sub></td>
  </tr>
</table>

### The Mini View: downloads without the window

An always-on-top floating bar that snaps to screen edges, shrinks to a tiny pill when idle, and accepts dropped `.url` files. Drag it, resize it, make it translucent.

<div align="center">
  <img src="docs/screenshots/mini-dark.png" alt="LeanGet Mini View in the dark theme showing three active downloads" width="460">
  <img src="docs/screenshots/mini-light.png" alt="LeanGet Mini View in the light theme" width="460">
</div>

## Highlights

### Speed and reliability
- **Multi-segment engine** (`reqwest` + `rustls`, pure Rust TLS): probes with `HEAD` (and a `Range: bytes=0-0` fallback), then runs 1 to 8 concurrent segments, 4 by default, with dynamic work-stealing.
- **Crash-safe resume**: data lands in `<name>.leanget.part` with an atomic `.leanget.meta`. Resume uses strict RFC 9110 `If-Range` strong validators.
- **Polite to servers**: cooperative retries honoring `Retry-After`, per-host adaptive backoff on `429`/`503`, and a redirect-expiry fallback for `401`/`403`/`404`/`410`.
- **Live speed limiter**: Unlimited, 2, 5, 10 MB/s or any custom value. **Focus mode** caps you at 2 MB/s while you work and restores your previous limit with one click.
- **Night Mode schedule**: let queued downloads start only inside a time window, including overnight spans such as `23:00` to `07:00`.
- **Per-domain site rules**: custom subfolder, connection cap and Mini View surfacing per site.

### Smart about files
- **Automatic SHA-256**: paste a hash along with the link and LeanGet shows `✓ Verified` or `✗ Mismatch` when the download finishes.
- **Remote ZIP inspector**: peek into a `.zip` on a server and download only the entries you pick, using a couple of tiny range requests.
- **Auto-extract** `.zip`, `.tar.gz`, `.tgz` and `.tar` (path-traversal and symlink safe, never overwrites an existing folder), with optional Recycle Bin cleanup of the archive.
- **Mark of the Web**: optional NTFS `Zone.Identifier` stream (`ZoneId=3`) with redacted referrer and host URLs, also written onto every file extracted from a downloaded archive.
- **Filename sanity**: RFC 5987 / `Content-Disposition` parsing, reserved-name and traversal protection, automatic de-duplication.

### Made for Windows 11
- **Three window modes**: Full window, floating Mini View, and a tray mode that closes its visible GPUI windows while the engine keeps running; the GPUI/DirectX platform stays resident in the tray process.
- **Native touches**: taskbar progress and flash, a sleep inhibitor while downloading, Explorer reveal, and an automatic Do-Not-Disturb guard that stays quiet during fullscreen games and presentations.
- **After-completion hooks**: open the folder, sleep, or shut down, with a 15 second cancelable countdown.
- **Clipboard sniffer, duplicate guard, retry failed, re-auth for expired browser sessions**, and a right-click menu on every row.
- **Keyboard**: Tab/Enter/Space navigation with visible focus rings in the main, mini and settings views (scroll to bring more rows into view). The ZIP picker and notification banners are keyboard-operable, and the row context menu is keyboard-operable too (Tab/arrow keys move through the items, Enter/Space activates, Escape closes). Icon-only buttons explain themselves in a tooltip.

### Browser integration
A small Manifest V3 extension for Chrome, Brave and Edge hands downloads to LeanGet through Native Messaging.

- Intercepts downloads above a size threshold (default 1 MB), or use the context menu entry **Download with LeanGet**.
- `Alt+Click` bypasses the hand-off when you want the browser to handle a file.
- **Batch Link Grabber**: collect up to 200 links from a page, filtered by Archives, Setup, Media, Docs or your own pattern.
- Cookies, the referrer and the user-agent travel with the request so logged-in downloads just work. Cookies stay in memory and are never written to disk; the referrer and user-agent are stored with the queue row in `state.toml` so a restart can resume the same request.
- Chrome may unload the extension's background worker after ~30 s of inactivity (Manifest V3). The next download then briefly pauses while the settings load and resumes if LeanGet would not intercept it — so on a disabled site, that first download after a pause can still be interrupted before being handed back to Chrome. Use `Alt+Click` (the browser keeps the file) for single-use-token downloads in that moment.

## Getting started

### Install
Everything is on the [Releases page](https://github.com/rolarocka/LeanGet/releases), with a `SHA256SUMS.txt` to verify each file.

- **Installer** (`LeanGet.App-win-Setup.exe`, recommended): a fast [Velopack](https://github.com/velopack/velopack) installer that installs per user without administrator rights, sets up the browser bridge for you and **updates itself** when you ask, downloading only a delta package when the release feed provides one instead of the full app. Uninstall removes the program and bridge registration. Your settings and queue stay in `%APPDATA%\LeanGet\` unless you delete them.
- **Portable ZIP** (`LeanGet-v<version>-win64-portable.zip`): unpack anywhere and run `leanget.exe`. Nothing is installed; **Check for updates** links to the newest release.

#### "Windows protected your PC" — expected, here is why

LeanGet is **not code-signed**. A signing certificate costs money every year, and LeanGet is free and open source, so there is no certificate and no SmartScreen reputation yet. On first start, Microsoft Defender SmartScreen will likely show **"Windows protected your PC"**. That dialog means "unknown publisher", not "malware found".

To run it anyway:

1. Click **More info**.
2. Click **Run anyway**.

**Smart App Control is different:** on systems where Smart App Control is active, Windows can block an unsigned app outright, with no "Run anyway" option and no per-app exception. Do not turn Smart App Control off just to run LeanGet; use a signed build (for example a future Microsoft Store listing) or build from source instead.

Do not take that on faith — verify the download first. Every release ships a `SHA256SUMS.txt`; compare it with the file you downloaded:

```powershell
Get-FileHash .\LeanGet.App-win-Setup.exe
```

If the hash matches the one in `SHA256SUMS.txt`, the file is exactly the one that was published. The full source is in this repository under GPL-3.0, so you can also read it or [build LeanGet yourself](#building-from-source) instead of trusting a binary.

**Portable mode:** put an empty file named `portable.flag` (or `leanget.portable`) next to `leanget.exe` and everything (config, state, log) lives in `<exe_dir>\data\`. Without a portable flag, data goes to `%APPDATA%\LeanGet\`; if `APPDATA` is unset it falls back to `%USERPROFILE%\.leanget\`, and with neither variable set to `.\.leanget\` next to the working directory.

### Connect your browser
The installer registers the bridge for you; with the portable ZIP, click **Set up in Chrome** once. Until the extension is listed in the Chrome Web Store and Edge Add-ons, it is loaded as an unpacked extension:

1. Open **Settings → Browser** and click **Set up in Chrome** (or **Edge** / **Brave**). LeanGet registers the bridge, copies the extensions page address, shows the `extension/` folder in Explorer and opens a new browser window.
2. In that window press `Ctrl+V` and `Enter`, then switch on **Developer mode**. (Browsers do not allow other programs to open their extensions page directly.)
3. Drag the highlighted `extension/` folder onto the page, or use **Load unpacked**.

The bridge is registered by the **Set up in Chrome** button (or by the installer); a normal launch does not rewrite the registration, so a moved copy cannot repoint it. The extension uses the pinned ID `dkkgnfiiopeaacamdenhhjpgglpgohfc`. Its popup shows the connected LeanGet version and tells you when the app is older than the extension.

### Or just paste a link
Press `Ctrl+V` anywhere in the window, drop a `.url` file on it, or run `leanget.exe <url>` from a terminal.

## Under the hood

```mermaid
flowchart LR
    EXT["Chromium Extension (MV3)\nextension/"] -->|"Native Messaging\n(4-byte LE JSON)"| HOST["leanget-host.exe\nsrc/bin/leanget_host.rs"]
    HOST -->|"Named Pipe\nper-user, current-user DACL"| IPC["IpcServer\nsrc/io/ipc.rs"]
    IPC --> ENG["DownloadEngine (Tokio)\nsrc/core/engine.rs"]
    ENG -->|"20 Hz watch::Receiver"| UI["GPUI Full / Mini / Tray (platform stays resident in tray)\nsrc/ui/"]
    ENG -->|"~1 Hz tooltip + SleepInhibitor"| TRAY["Win32 Tray Thread\nsrc/io/win32_tray.rs"]
```

- The engine is headless and knows nothing about the UI. It publishes immutable snapshots, and the views render them.
- All `unsafe` Win32 and COM code is contained in `src/io/`, each call with a `// SAFETY:` comment. The only exception is the standalone native-messaging host (`src/bin/leanget_host.rs`), whose narrowly scoped Win32 calls carry the same per-block `// SAFETY:` comments.
- Config, state and meta files are always written atomically (temp file, then replace).

For a complete file and intent map, see [INDEX.md](INDEX.md). Contributors and coding agents should start with [AGENTS.md](AGENTS.md).

## Building from source

**You need:** Windows 11 (x64), PowerShell 7 (`pwsh`), Node.js (extension tests, no npm install needed), the MSVC build tools (linker) plus the Windows 10/11 SDK (`rc.exe` and `fxc.exe` for GPUI shader compilation), and a Rust toolchain with the Clippy component (Edition 2024, MSVC target; CI pins Rust 1.100.1). For the Velopack packaging step you also need the `vpk` CLI 1.2.161 and a .NET runtime/SDK.

```powershell
cargo clippy --locked --all-targets -- -D warnings   # lint, zero warnings allowed
cargo test --locked                         # unit and integration tests
Get-ChildItem extension\*.test.js | % { node $_ }   # 10 extension suites (+ packaging\sign-release-feed.test.js and packaging\gen-third-party-licenses.test.js = 12 Node suites; no npm install needed)
cargo build --release --locked                       # leanget.exe + leanget-host.exe in target\release
$smoke = "$env:TEMP\leanget-smoke"; New-Item -ItemType Directory -Force $smoke | Out-Null
Copy-Item target\release\leanget.exe $smoke -Force; Set-Content "$smoke\portable.flag" 'portable=1'
(Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms','1200' -Wait -PassThru).ExitCode   # smoke test; 0 = ok. Never run the target\ exe directly: it would rewrite your real profile.
```

No GitHub Actions? `pwsh -File packaging\release-local.ps1` builds a clean local release (see [docs/RUNBOOK.md](docs/RUNBOOK.md), which also documents the release process and project status).

Packaging lives in [packaging/release-local.ps1](packaging/release-local.ps1) and [.github/workflows/release.yml](.github/workflows/release.yml) (Velopack installer and update feed with delta packages, portable ZIP and checksums).

## Where your data lives

| What | Where |
|---|---|
| Config, state and log | `%APPDATA%\LeanGet\{config.toml, state.toml, leanget.log, leanget-host.json}`; if `APPDATA` is unset: `%USERPROFILE%\.leanget\`, else `.\.leanget\` |
| Installed program | `%LOCALAPPDATA%\LeanGet.App\` (installer only) |
| Portable mode | `<exe_dir>\data\` (when `portable.flag` or `leanget.portable` exists next to `leanget.exe`) |
| IPC pipe | `\\.\pipe\LeanGet.IPC.<random>`, published in `%LOCALAPPDATA%\LeanGet\ipc-pipe` |

## Safety: backups and data loss

LeanGet writes files to your disk, and a download can replace an existing file
when you choose to overwrite it. Extraction can do the same. No download
manager can rule out data loss in every situation — a wrong target folder, a
server that changes a file mid-download, a disk that fails at the wrong moment.

- **Back up important files** before overwriting or extracting over them.
  A backup you have never tested is a hope, not a backup.
- Use the built-in **hash verification** when a checksum is published, and
  treat a mismatch as a failed download, never as a usable file.
- Deleted downloads and extracted originals go to the **Recycle Bin**, not
  into permanent deletion — but the Recycle Bin is not a backup either.

LeanGet is built to fail closed: interrupted downloads resume only when the
server proves the file is unchanged, and a download counts as finished only
when it is complete. Even so, you use it at your own risk; the license below
excludes warranty and liability to the extent the law allows.

## License, privacy and third parties

Copyright © 2026 rolarocka. LeanGet is free software and comes with **absolutely no warranty**.

- **License:** GNU General Public License v3.0 only, see [LICENSE](LICENSE)
- **Privacy:** zero telemetry, local-only data, see [PRIVACY.md](PRIVACY.md)
- **Third-party notices:** [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), with the full license texts in [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt)

- **Changelog:** [CHANGELOG.md](CHANGELOG.md)

License, privacy policy and third-party licenses are also embedded in `leanget.exe`: open **Settings → About** to read them offline.

## Support

Questions or problems? Email [rr.ai.support@gmail.com](mailto:rr.ai.support@gmail.com) or open a GitHub issue. The project website is [leanget.pages.dev](https://leanget.pages.dev).

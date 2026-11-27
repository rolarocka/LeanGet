# LeanGet

Minimalist, native Windows 11 HTTP/HTTPS download manager written in **Rust** with **GPUI (`0.2.2`)**, paired with a lightweight **Manifest V3 Chromium extension** via Native Messaging. Licensed under the **GNU General Public License v3.0**.

## Features

- **Resilient Multi-Segment HTTP/HTTPS Engine (`reqwest` + `rustls-tls`)**
  - Probes `HEAD` (with `Range: bytes=0-0` fallback) and splits supported downloads into `1–8` concurrent range segments (default `4`) with **dynamic work-stealing** (fast workers split lagging tail segments in half lock-safely), writing through 256 KiB buffers into `<filename>.leanget.part` + atomic `<filename>.leanget.meta`.
  - True crash-safe resume with strict RFC 9110 `If-Range` strong-validator checks, cooperative segment retries honoring `Retry-After`, redirect-expiry fallback on `401`/`403`/`404`/`410`, per-host adaptive `429`/`503` concurrency backoff, and cookie-authenticated restart protection (`had_cookies`).
  - **Night Mode / Bandwidth Schedule**: Optional time window (supports overnight spans such as `23:00–07:00`) governing automatic queued starts.
  - **Per-Domain Site Rules**: Custom destination subfolder, connection cap (`1–8`), and automatic Mini-View surfacing per domain.
  - Atomic finalization with retry backoff for Windows Defender / indexer locks, plus strict Windows filename resolution and collision deduplication.
- **Universal Archives, Security & Privacy**
  - **Proxy & Auto-Extraction**: Live HTTP proxy setting plus optional safe extraction of `.zip`, `.tar.gz`, `.tgz`, and `.tar` archives (path-traversal & symlink sanitized), with optional **Recycle Bin** cleanup of the source archive (`SHFileOperationW`).
  - **Mark of the Web (`Zone.Identifier`)**: Optional NTFS `:Zone.Identifier` stream (`ZoneId=3`) written with redacted referrer/host URLs.
  - **Automatic SHA-256 Verification**: Captures SHA-256 digests pasted with links and automatically displays `✓ Verified` / `✗ Mismatch` on completion.
  - **Credential Hygiene**: Signed query parameters (`token`, `sig`, `x-amz-*`, `x-goog-*`, Azure SAS, `auth`, `key`, `hdnea`) are redacted in stored/UI logs; browser cookies stay strictly in memory (`skip_serializing`).
- **Live Global Speed Limiter & Focus Mode**
  - Shared `AtomicU64` token bucket (`Unlimited`, `2 MB/s`, `5 MB/s`, `10 MB/s`, custom MB/s) plus a 1-click **Focus 2M** toggle in Full Window & Tray that restores your prior speed limit.
- **Three Window Modes**
  - **Full Window**: URL intake bar (`Enter`, `Ctrl+V`, `.url` drag-and-drop), right-click row context menu, duplicate-download guard (*Open existing* / *Download again*), clipboard URL sniffer, status filter pills (`All`, `Active`, `Paused`, `Done`, `Failed`), live filename search, **Retry failed**, **Re-auth** button for expired browser auth, **Open** & **Reveal in Explorer**, `Shift+Click` delete with file, **Clear completed**, local lifetime stats, and session **After-Completion Hooks** (*Open Folder*, *Sleep*, or *Shutdown* with a 15 s cancelable countdown).
  - **Fullscreen Do-Not-Disturb**: Automatically suppresses intrusive intake popups and window surfacing during fullscreen games, presentations, or lockscreen sessions (`SHQueryUserNotificationState`).
  - **Floating Mini-View**: Rounded Windows 11 HUD (`HWND_TOPMOST`, `WS_EX_TOOLWINDOW`, `DWMWCP_ROUND`, optional **Acrylic / Mica** backdrop), magnetic screen-edge snapping (`18 px`), draggable and resizable (`280–760 × 64–520` px) with `◢` corner grip, optional **Dynamic Pill** idle auto-collapse (`168×34`), adjustable transparency (`35%–100%`), scrollable per-download detail mode (`>= 120 px` tall), and `.url` drag-and-drop dropzone.
  - **Zero-VRAM Tray**: Minimizing or closing to tray drops DirectX surfaces (`~0 VRAM`) while the 2-thread Tokio engine and native Win32 tray thread (`Shell_NotifyIconW`, `SleepInhibitor`) stay running.
- **Appearance, Portable Mode & Opt-In Updates**
  - **System / Light / OLED Dark** themes, **Default / Strong** contrast, **7 curated presets** (including **Graphite Dark** and **Soft Paper**), **10 accent presets** with WCAG-AA primary CTA tokens and soft-tinted active chips, plus custom `#RRGGBB` hex colors for accent and background.
  - **Portable Mode**: Place `portable.flag` (or `leanget.portable`) beside `leanget.exe` to store `config.toml` and `state.toml` inside `<exe_dir>\data\`.
  - **Opt-In Update Check**: Manual **Check for updates** button in Settings (no startup network pings).
- **Chromium Extension 2.0 (`extension/`)**: MV3 extension with a pinned Extension ID (`dkkgnfiiopeaacamdenhhjpgglpgohfc`) and self-healing Native Messaging registration on launch for Chrome, Brave, and Edge, featuring size-threshold interception, `Alt+Click` bypass (`content.js`), per-site pause toggle, incognito-isolated cookies, and a **Batch Page-Link Grabber** (`AddBatch`, up to 200 links filtered by Archives/Setup/Media/Docs or pattern).

## Architecture

```mermaid
flowchart LR
    EXT["Chromium Extension 2.0 (MV3)\nextension/background.js + content.js + popup.js"] -->|"Native Messaging\n(4-byte LE JSON)"| HOST["leanget-host.exe\nsrc/bin/leanget_host.rs"]
    HOST -->|"Named Pipe\nper-user IPC name"| IPC["IpcServer (Single + AddBatch)\nsrc/io/ipc.rs"]
    IPC --> ENG["DownloadEngine (Tokio 2 threads)\nsrc/core/engine.rs"]
    ENG -->|"20 Hz watch::Receiver"| UI["GPUI Full / Mini / Dropped (0 VRAM)\nsrc/ui/"]
    ENG -->|"~1 Hz Tooltip + SleepInhibitor"| TRAY["Win32 Tray Thread\nsrc/io/win32_tray.rs"]
```

For a complete file and intent map, see [INDEX.md](INDEX.md).

## Building from Source

### Prerequisites
- Windows 11 (x64)
- Rust toolchain (`rustc` / `cargo`, Edition 2024)
- Windows 10/11 SDK (provides `rc.exe` and `fxc.exe` for GPUI release shader compilation)

### Commands

```powershell
# Lint & unit/integration tests
cargo clippy --all-targets -- -D warnings
cargo test

# Optimized release build (produces target\release\leanget.exe and target\release\leanget-host.exe)
cargo build --release

# Headless smoke verification
.\target\release\leanget.exe --smoke-exit-ms 1200
```

Packaging & Releases: see [packaging/leanget.iss](packaging/leanget.iss) (Inno Setup) and [.github/workflows/release.yml](.github/workflows/release.yml) (automated portable `.zip` + binaries + `SHA256SUMS.txt`).

## Chromium Extension Setup (Chrome / Brave / Edge)

`leanget.exe` automatically registers its Native Messaging host on launch using the extension's pinned ID (`dkkgnfiiopeaacamdenhhjpgglpgohfc`).

1. Launch `leanget.exe` → **Settings** → click **Add to Chrome** (or **Edge** / **Brave**). This copies the browser's extensions URL to your clipboard and highlights the `extension/` folder in Explorer.
2. Paste (`Ctrl+V`) into your browser's address bar and enable **Developer mode**.
3. Drag the highlighted `extension/` folder onto the extensions page (or click **Load unpacked** and select it).

## Configuration & Data Paths

- Standard mode: `%APPDATA%\LeanGet\{config.toml,state.toml,leanget-host.json}`
- Portable mode (when `portable.flag` exists next to `leanget.exe`): `<exe_dir>\data\`
- Single-instance & bridge IPC pipe: per-user `\\.\pipe\LeanGet.IPC.<random>`, published in `%LOCALAPPDATA%\LeanGet\ipc-pipe`

## License, Privacy & Third Parties

- **License**: GNU General Public License v3.0 — [LICENSE](LICENSE)
- **Privacy Policy**: Zero telemetry / local-only data policy — [PRIVACY.md](PRIVACY.md)
- **Third-Party Notices**: Crate & system dependency licenses — [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

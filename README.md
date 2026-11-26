# LeanGet

Minimalist, native Windows 11 HTTP/HTTPS download manager written in **Rust** with **GPUI (`0.2.2`)**, paired with a lightweight **Manifest V3 Chromium extension** via Native Messaging. Licensed under the **GNU General Public License v3.0**.

## Features

- **Resilient Multi-Segment HTTP/HTTPS Engine (`reqwest` + `rustls-tls`)**
  - Probes `HEAD` (with `Range: bytes=0-0` fallback) and splits supported downloads into `1–8` concurrent range segments (default `4`) writing through 256 KiB buffers into `<filename>.leanget.part` with an atomic `<filename>.leanget.meta` sidecar.
  - True crash-safe resume with strict RFC 9110 `If-Range` strong-validator checks (strong `ETag`, plus `Last-Modified` only when at least 1 s older than `Date`), automatically restarting cleanly if the upstream resource changed.
  - Cooperative per-segment retries honoring HTTP `Retry-After` delays plus automatic redirect-expiry fallback to the original URL on `401`/`403`/`404`/`410`.
  - Cookie-authenticated restart protection (`had_cookies` guard preserves `.part`/`.meta` instead of clobbering partial transfers with expired HTML login pages).
  - Atomic finalization with retry backoff for transient Windows Defender / indexer locks (`ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`).
  - Strict Windows filename resolution (`Content-Disposition` RFC 5987 `filename*=` -> `filename=` -> URL path -> `download.bin`), reserved device-name blocking (`CON`, `NUL`, `COM1..9`, `LPT1..9`), path-traversal defense, category subfolders, and in-memory + disk collision deduplication.
- **Proxy Support & Safe Archive Auto-Extraction**
  - Configure an optional **HTTP proxy** live in Settings (`engine.set_proxy(...)`) without restarting active transfers.
  - Optional **Auto-extract `.zip`** post-download step using sanitized `enclosed_name()` extraction paths (prevents Zip Slip traversal).
- **Privacy & Credential Hygiene**
  - Signed URL query tokens (`token`, `sig`, `signature`, `x-amz-*`, `x-goog-*`, Azure SAS parameters, `auth`, `key`, `hdnea`) are automatically redacted before storing or displaying errors (`src/core/log_redact.rs`).
  - Session cookies passed from the extension remain strictly in memory (`skip_serializing`), never written to disk.
- **Live Global Speed Limiter & Focus Mode**
  - Shared `AtomicU64` token bucket (`Unlimited`, `2 MB/s`, `5 MB/s`, `10 MB/s`, custom MB/s) plus a 1-click **Focus** throttle toggle in the Full Window and Tray menu that remembers and restores your prior speed limit.
- **Three Window Modes**
  - **Full Window**: URL intake bar (`Enter`, `Ctrl+V`, `.url` drag-and-drop), clipboard URL sniffer, status filter pills (`All`, `Active`, `Paused`, `Completed`, `Failed`), live filename search filter, **Retry failed** batch action, **Open** file & **Reveal in Explorer** (`SHOpenFolderAndSelectItems`) on completed downloads, `Shift+Click` delete confirmation with file, **Clear completed**, segment progress bars, SHA-256 verification, and 12 s smoothed speed sparkline.
  - **Floating Mini-View**: Always-on-top rounded HUD (`HWND_TOPMOST` + `WS_EX_TOOLWINDOW` + Windows 11 `DWMWCP_ROUND`), draggable and resizable from the right/bottom edges and `◢` corner grip (`280–760 × 64–520` px, persisted per monitor work area), auto-expanding into a scrollable per-download detail list above `120` px height, optional adjustable background opacity (`35%–100%`), and accent border glow on incoming browser downloads.
  - **Zero-VRAM Tray**: Minimizing or closing to tray destroys GPUI windows and drops DirectX surfaces (`~0 VRAM`) while the 2-thread Tokio engine and dedicated Win32 tray thread (`Shell_NotifyIconW`, `SleepInhibitor`) stay running.
- **Appearance Customization**
  - **System / Light / OLED Dark (`#000000`)** theme modes with **Default** and **Strong** contrast levels, **10 accent presets**, and custom `#RRGGBB` hex inputs for both accent and background colors.
- **Windows 11 Native Integration**: `ITaskbarList3` progress & `FlashWindowEx`, pinned-thread `SetThreadExecutionState` sleep prevention while transferring, `IFileOpenDialog` folder picker, and 1-click HKCU Windows autostart.
- **Chromium Extension Bridge (`extension/`)**: Manifest V3 extension supporting Chrome, Brave, and Edge via `leanget-host.exe` (`<250 KB`), size-threshold interception, `Alt+Click` single-download bypass (`extension/content.js`), per-site pause list, incognito-safe cookie forwarding, and 1-click `HKCU` registration (no admin/UAC required).

## Architecture

```mermaid
flowchart LR
    EXT["Chromium Extension (MV3)\nextension/background.js"] -->|"Native Messaging\n(4-byte LE JSON)"| HOST["leanget-host.exe\nsrc/bin/leanget_host.rs"]
    HOST -->|"Named Pipe\n\\\\.\\pipe\\LeanGet.IPC"| IPC["IpcServer\nsrc/io/ipc.rs"]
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

## Chromium Extension Setup (Chrome / Brave / Edge)

1. Open `chrome://extensions` (or `brave://extensions` / `edge://extensions`) and enable **Developer mode**.
2. Click **Load unpacked** and select the `extension/` folder.
3. Copy the assigned **Extension ID** (or click **Copy ID** in the LeanGet extension popup).
4. Launch `leanget.exe` → **Settings** → paste the Extension ID → click **Register Native Host**.

## Configuration & Data Paths

- Config: `%APPDATA%\LeanGet\config.toml`
- Download state: `%APPDATA%\LeanGet\state.toml`
- Native Messaging host manifest: `%APPDATA%\LeanGet\leanget-host.json`
- Single-instance & bridge IPC pipe: `\\.\pipe\LeanGet.IPC`

## License, Privacy & Third Parties

- **License**: GNU General Public License v3.0 — [LICENSE](LICENSE)
- **Privacy Policy**: Zero telemetry / local-only data policy — [PRIVACY.md](PRIVACY.md)
- **Third-Party Notices**: Crate & system dependency licenses — [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)

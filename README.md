# LeanGet

Minimalist, native Windows 11 HTTP/HTTPS download manager written in **Rust** with **GPUI (`0.2.2`)**, paired with a lightweight **Manifest V3 Chromium extension** via Native Messaging.

## Features

- **Multi-Segment HTTP/HTTPS Engine (`reqwest` + `rustls-tls`)**
  - Probes `HEAD` (with `Range: bytes=0-0` fallback) and splits supported downloads into `1–8` concurrent range segments (default `4`) writing into pre-allocated `<filename>.leanget.part` files with an atomic `<filename>.leanget.meta` sidecar.
  - True resume using `If-Range` (`ETag` / `Last-Modified`), automatically restarting cleanly if the server file changed, and seamless single-stream fallback when ranges are unsupported.
  - Atomic finalization with retry backoff for transient Windows Defender / indexer locks (`ERROR_ACCESS_DENIED` / `ERROR_SHARING_VIOLATION`).
  - Strict Windows filename resolution (`Content-Disposition` RFC 5987 `filename*=` -> `filename=` -> URL path -> `download.bin`), reserved device-name blocking (`CON`, `NUL`, `COM1..9`, `LPT1..9`), path-traversal defense, and collision deduplication.
- **Live Global Speed Limiter**: Atomic token bucket (`AtomicU64` bytes/sec) shared across all active segments—adjust limits (`Unlimited`, `2 MB/s`, `5 MB/s`, `10 MB/s`, or custom MB/s) live without restarting connections.
- **Three Window Modes**:
  - **Full Window**: URL intake bar (`Enter`, `Ctrl+V`, `.url` drag-and-drop), 20 Hz-throttled progress rows, **Reveal in Explorer** (`SHOpenFolderAndSelectItems`), `Shift+Click` delete with file, **Clear completed**, and live speed-limit pill.
  - **Floating Mini-View**: Compact `300×64` always-on-top HUD (`HWND_TOPMOST` + `WS_EX_TOOLWINDOW`), natively draggable, with persisted position clamped to active monitor work areas.
  - **Zero-VRAM Tray**: Minimizing to tray closes GPUI windows and drops DirectX surfaces (`0 VRAM`) while the 2-thread Tokio engine and native Win32 tray icon (`Shell_NotifyIconW`) keep running.
- **Windows 11 Native Integration**: `ITaskbarList3` taskbar progress, `SetThreadExecutionState` sleep prevention while transferring (on a pinned OS thread), `IFileOpenDialog` folder picker, and System / Light / Pure OLED Dark (`#000000`) theme matching `AppsUseLightTheme`.
- **Chromium Extension Bridge (`extension/`)**: Manifest V3 extension supporting Chrome, Brave, and Edge via a tiny pure-`std` `leanget-host.exe` binary (`<250 KB`) and 1-click `HKCU` registration (no admin/UAC required).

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

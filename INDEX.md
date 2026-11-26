# Repository Index

LeanGet is a native Windows 11 HTTP/HTTPS download manager built with Rust, GPUI (`0.2.2`), Tokio, and a companion Manifest V3 Chromium extension communicating via Native Messaging.

## Where to Find Things (Intent Map)

| Intent / Task | Location |
|---|---|
| Multi-segment HTTP/HTTPS engine, `If-Range` validators, retries, proxy, `.zip` auto-extract, 20 Hz snapshots | [engine.rs](src/core/engine.rs) |
| Domain types (`DownloadItem`, `DownloadStatus`, `EngineSnapshot`, `PartMeta`) | [model.rs](src/core/model.rs) |
| Signed query token & credential redaction for persisted/UI logs | [log_redact.rs](src/core/log_redact.rs) |
| RFC 5987 `Content-Disposition`, Windows filename sanitizer, deduplication | [filename.rs](src/core/filename.rs) |
| Live global speed limiter (`GlobalThrottle`, `AtomicU64` token bucket) | [throttle.rs](src/core/throttle.rs) |
| Typed `Config` (`config.toml`), `PersistedState` (`state.toml`), `.corrupt` backups | [config.rs](src/config.rs) |
| Atomic `.tmp` writes and Windows Defender retry rename | [atomic_fs.rs](src/io/atomic_fs.rs) |
| Named Pipe IPC server/client (`\\.\pipe\LeanGet.IPC`, `start_early`/`HandlerSlot`, per-connection workers) | [ipc.rs](src/io/ipc.rs) |
| Pure-`std` Chrome Native Messaging bridge (`leanget-host.exe`) | [leanget_host.rs](src/bin/leanget_host.rs) |
| Win32 Tray icon, context menu, and pinned-thread `SleepInhibitor` | [win32_tray.rs](src/io/win32_tray.rs) |
| Mini-View `HWND_TOPMOST`/`WS_EX_TOOLWINDOW`/`DWMWCP_ROUND`, drag, bounds clamping, `ITaskbarList3`, `ComStaGuard` | [win32_window.rs](src/io/win32_window.rs) |
| Native `IFileOpenDialog` folder picker, file `open_file`, and `SHOpenFolderAndSelectItems` reveal | [win32_shell.rs](src/io/win32_shell.rs) |
| HKCU Native Messaging registration for Chrome, Brave, and Edge | [native_host_reg.rs](src/io/native_host_reg.rs) |
| GPUI Full Window (filters, search, Focus, SHA-256), resizable/translucent Mini-View, Settings (Appearance hex/presets, Proxy, Auto-extract), `TextInput`, and Theme | [ui/mod.rs](src/ui/mod.rs), [main_view.rs](src/ui/main_view.rs), [mini_view.rs](src/ui/mini_view.rs), [settings_view.rs](src/ui/settings_view.rs), [text_input.rs](src/ui/text_input.rs), [theme.rs](src/ui/theme.rs) |
| Manifest V3 Chromium extension (download interception, `Alt+Click` bypass, cookies, popup) | [manifest.json](extension/manifest.json), [background.js](extension/background.js), [content.js](extension/content.js), [popup.html](extension/popup.html), [popup.js](extension/popup.js) |
| Windows `PerMonitorV2` manifest and icon resource embedding | [build.rs](build.rs), [leanget.rc](resources/leanget.rc), [leanget.manifest.xml](resources/leanget.manifest.xml) |
| License (GNU GPL v3.0), Privacy Policy, Third-Party Notices & Handoff | [LICENSE](LICENSE), [PRIVACY.md](PRIVACY.md), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), [HANDOFF.md](HANDOFF.md) |

## Module & Directory Map

- [src/core/](src/core/mod.rs) — Headless HTTP/HTTPS download engine, filename resolution, token-bucket throttle, and domain models.
- [src/io/](src/io/mod.rs) — Atomic filesystem helpers, Named Pipe IPC, Native Messaging registry, and encapsulated Win32/COM wrappers.
- [src/ui/](src/ui/mod.rs) — GPUI views (`MainView`, `MiniView`, `SettingsView`), IME/AltGr-safe `TextInput`, and Light/OLED Dark theme tokens.
- [src/bin/](src/bin/leanget_host.rs) — Standalone `leanget-host.exe` binary for Chrome Native Messaging (`stdin`/`stdout` <-> Named Pipe).
- [extension/](extension/manifest.json) — Zero-dependency Manifest V3 Chromium extension and 16/48/128px PNG icons.
- [resources/](resources/leanget.rc) — Windows `PerMonitorV2` application manifest, `.rc` script, and `.ico` icon.

## Key Entry Points & Relationships

- [src/main.rs](src/main.rs) — Single-instance IPC check, 2-worker Tokio runtime (`DownloadEngine`), `IpcServer`, `TrayController`, and main-thread `AppMode` loop (`Full` / `Mini` / Zero-VRAM `Tray` / `Quit`).
- [src/bin/leanget_host.rs](src/bin/leanget_host.rs) — Invoked by Chromium browsers; forwards 4-byte LE framed JSON over `\\.\pipe\LeanGet.IPC` and launches `leanget.exe` if needed.
- [extension/background.js](extension/background.js) — Intercepts `chrome.downloads.onCreated` (pauses before async handoff, resumes on fallback) and context-menu clicks, forwarding URL, referrer, user-agent, and cookies to `dev.rolarocka.leanget`.
- Dependency flow: `extension/` -> `leanget-host.exe` -> `io::ipc` -> `core::engine` -> `tokio::sync::watch` -> `ui/` & `io::win32_tray`.

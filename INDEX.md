# Repository Index

LeanGet is a native Windows 11 HTTP/HTTPS download manager built with Rust, GPUI (`0.2.2`), Tokio, and a companion Manifest V3 Chromium extension communicating via Native Messaging.

## Where to Find Things (Intent Map)

| Intent / Task | Location |
|---|---|
| Multi-segment HTTP/HTTPS engine, `If-Range` validators, work-stealing, relink validation, `429`/`503` host backoff, site rules, schedule, proxy, archive auto-extract (`.zip`/`.tar.gz`/`.tar`), auto-SHA-256, 20 Hz snapshots | [engine.rs](src/core/engine.rs) |
| Remote ZIP Central Directory / ZIP64 inspector over HTTP Range requests (suffix-range fallback for GitHub release assets), plus selective ranged extraction (`stored`/`deflate`, `If-Range`, CRC-32, never overwrites, Mark of the Web) | [remote_zip.rs](src/core/remote_zip.rs) |
| One download task: finalization, `Finalizing` post-processing (SHA-256, auto-extract) and its resume after a restart, single-stream fallback | [task.rs](src/core/task.rs), [ranged.rs](src/core/ranged.rs), [http.rs](src/core/http.rs), [state_persist.rs](src/core/state_persist.rs) |
| Archive auto-extract: traversal/link/device-name safe, size and entry caps, unique destination folder, Mark of the Web per file (`ZoneMark`) | [archive.rs](src/core/archive.rs) |
| Domain types (`DownloadItem`, `DownloadStatus`, `EngineSnapshot`, `PartMeta`, `PersistedStats`, `PendingPostProcessing`) | [model.rs](src/core/model.rs) |
| Signed query token & credential redaction for persisted/UI logs & MOTW | [log_redact.rs](src/core/log_redact.rs) |
| Opt-in GitHub Releases manual update check & semver comparison (portable/dev) | [update.rs](src/core/update.rs) |
| In-app updates for installed copies (Velopack, proxy-aware `reqwest` source, download, restart/apply on exit) | [app_update.rs](src/core/app_update.rs) |
| RFC 5987 `Content-Disposition`, Windows filename sanitizer, deduplication | [filename.rs](src/core/filename.rs) |
| Live global speed limiter (`GlobalThrottle`, shared token bucket) | [throttle.rs](src/core/throttle.rs) |
| Typed `Config` (`config.toml`), `PersistedState` (`state.toml`), Portable Mode (`portable.flag`), `SiteRule`, `ScheduleConfig`, `.corrupt` backups | [config.rs](src/config.rs) |
| Atomic `.tmp` writes, Windows Defender retry rename & NTFS `:Zone.Identifier` | [atomic_fs.rs](src/io/atomic_fs.rs) |
| Per-user Named Pipe IPC server/client (`\\.\pipe\LeanGet.IPC.<random>` via `%LOCALAPPDATA%\LeanGet\ipc-pipe`, `AddDownload`, `AddBatch`, `start_early`/`HandlerSlot`) | [ipc.rs](src/io/ipc.rs) |
| Pure-`std` Chrome Native Messaging bridge (`leanget-host.exe`) | [leanget_host.rs](src/bin/leanget_host.rs) |
| Win32 Tray icon, context menu, and pinned-thread `SleepInhibitor` | [win32_tray.rs](src/io/win32_tray.rs) |
| Mini-View `HWND_TOPMOST`/`WS_EX_TOOLWINDOW`/`DWMWCP_ROUND`/Acrylic/Mica, edge snap, bounds clamping, `ITaskbarList3`, fullscreen Do-Not-Disturb (`SHQueryUserNotificationState`), local clock & sleep/shutdown hooks | [win32_window.rs](src/io/win32_window.rs) |
| Native `IFileOpenDialog` folder picker, `open_file`, `open_url_in_browser`, Recycle Bin (`SHFileOperationW`), and Explorer reveal | [win32_shell.rs](src/io/win32_shell.rs) |
| HKCU Native Messaging registration, pinned default extension ID & store-gated `offer_extension` for Chrome, Brave, and Edge | [native_host_reg.rs](src/io/native_host_reg.rs) |
| GPUI Full Window (filters, search, right-click row context menu, remote-ZIP picker, duplicate guard, countdown power hooks, Re-auth, stats), Mini-View (edge snap, Dynamic Pill auto-collapse, `.url` dropzone), Settings (`SiteRule`, Schedule, Backdrop, Browser onboarding, Portable badge, Updates), `TextInput`, embedded SVG icon assets, and Theme (`primary_*` CTA + soft-tinted chips) | [ui/mod.rs](src/ui/mod.rs), [main_view.rs](src/ui/main_view.rs), [mini_view.rs](src/ui/mini_view.rs), [settings_view.rs](src/ui/settings_view.rs), [text_input.rs](src/ui/text_input.rs), [theme.rs](src/ui/theme.rs), [assets.rs](src/ui/assets.rs) |
| Manifest V3 Chromium extension (pinned ID, download interception, `Alt+Click` bypass, popup Batch Link Grabber, cookies, protocol version) | [manifest.json](extension/manifest.json), [background.js](extension/background.js), [batch.js](extension/batch.js), [sender.js](extension/sender.js), [protocol.js](extension/protocol.js), [eligibility.js](extension/eligibility.js), [content.js](extension/content.js), [popup.html](extension/popup.html), [popup.js](extension/popup.js) |
| Chrome Web Store / Edge Add-ons listing texts, permission justifications and the ID switch-over | [docs/STORE-LISTING.md](docs/STORE-LISTING.md) |
| Project website (static, dark, Cloudflare Pages: build `bash site/build.sh`, output `site`; strict CSP in `_headers`) | [site/index.html](site/index.html), [styles.css](site/styles.css), [app.js](site/app.js), [_headers](site/_headers), [build.sh](site/build.sh) |
| Windows `PerMonitorV2` manifest, icon resources, `/DEPENDENTLOADFLAG` DLL-planting guard, Inno Setup & GitHub Release workflow (SHA-pinned actions, tag check) | [build.rs](build.rs), [leanget.rc](resources/leanget.rc), [leanget.iss](packaging/leanget.iss), [release.yml](.github/workflows/release.yml) |
| Changelog, License (GNU GPL v3.0), Privacy Policy, Third-Party Notices & full license texts | [CHANGELOG.md](CHANGELOG.md), [LICENSE](LICENSE), [PRIVACY.md](PRIVACY.md), [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), [THIRD_PARTY_LICENSES.txt](THIRD_PARTY_LICENSES.txt) |
| **Runbook for humans and agents**: status, release process (local), personal-data audit, traps, open items, security review (section 11), 2026-12-02 review fixes (section 18), housekeeping (section 19), the 2026-12-11 go-live preparation pass (section 29), the AIO fix waves (sections 30–32) and the PC checklist (section 33) | [docs/RUNBOOK.md](docs/RUNBOOK.md) |
| **Windows-only verification checklist** (update apply, tray lifecycle, IPC pipe DACL/SID, artifact sweep) | [docs/WINDOWS-VERIFICATION.md](docs/WINDOWS-VERIFICATION.md) |
| **Latest handoff** (2026-12-11 go-live preparation from the phone host: Gates 1/3/4/6, icon redraw, open owner items) and the **installer plan** | [HANDOFF-2026-12-11.md](HANDOFF-2026-12-11.md), [docs/INSTALLER-PLAN.md](docs/INSTALLER-PLAN.md) |
| Local release build + packaging, license-text generator, Inno Setup | [release-local.ps1](packaging/release-local.ps1), [gen-third-party-licenses.js](packaging/gen-third-party-licenses.js), [leanget.iss](packaging/leanget.iss) |
| About card (version, copyright, GPL notice, embedded license/privacy texts, optional Ko-fi support link, currently disabled) | [legal.rs](src/ui/legal.rs), [updates.rs](src/ui/settings_view/cards/updates.rs) |
| Extension setup flow (register host, clipboard address, Explorer folder, new browser window via `App Paths`) | [settings_view.rs](src/ui/settings_view.rs) (`add_extension_for_browser`, `sideload_extension`), [native_host_reg.rs](src/io/native_host_reg.rs) |
| README screenshots | [docs/screenshots/](docs/screenshots/) |
| Historical handoffs and plans (not current) | [HANDOFF-2026-12-07.md](HANDOFF-2026-12-07.md), [HANDOFF-2026-12-06.md](docs/archive/2026-12/HANDOFF-2026-12-06.md), [HANDOFF-2026-12-01.md](docs/archive/2026-12/HANDOFF-2026-12-01.md), [HANDOFF-2026-12-02-EVENING.md](docs/archive/2026-12/HANDOFF-2026-12-02-EVENING.md), [HANDOFF-2026-11-30.md](docs/archive/2026-11/HANDOFF-2026-11-30.md), [HANDOFF-2026-11-28-EVENING.md](docs/archive/2026-11/HANDOFF-2026-11-28-EVENING.md), [HANDOFF-2026-11-28.md](docs/archive/2026-11/HANDOFF-2026-11-28.md), [HANDOFF.md](docs/archive/2026-11/HANDOFF.md), [HANDOFF-2026-11-27-EVENING.md](docs/archive/2026-11/HANDOFF-2026-11-27-EVENING.md), [BUGFIX-HANDOFF.md](docs/archive/2026-11/BUGFIX-HANDOFF.md), [PLAN.md](docs/archive/2026-11/PLAN.md) |

## Module & Directory Map

- [src/core/](src/core/mod.rs) — Headless HTTP/HTTPS download engine, filename resolution, token-bucket throttle, and domain models.
- [src/io/](src/io/mod.rs) — Atomic filesystem helpers, Named Pipe IPC, Native Messaging registry, and encapsulated Win32/COM wrappers.
- [src/ui/](src/ui/mod.rs) — GPUI views (`MainView`, `MiniView`, `SettingsView`), IME/AltGr-safe `TextInput`, and Light/OLED Dark theme tokens.
- [src/bin/](src/bin/leanget_host.rs) — Standalone `leanget-host.exe` binary for Chrome Native Messaging (`stdin`/`stdout` <-> Named Pipe).
- [extension/](extension/manifest.json) — Zero-dependency Manifest V3 Chromium extension and 16/48/128px PNG icons.
- [resources/](resources/leanget.rc) — Windows `PerMonitorV2` application manifest, `.rc` script, and `.ico` icon.

## Key Entry Points & Relationships

- [src/main.rs](src/main.rs) — Single-instance IPC check, 2-worker Tokio runtime (`DownloadEngine`), `IpcServer`, `TrayController`, and main-thread `AppMode` loop (`Full` / `Mini` / windowless `Tray` / `Quit` in one long-lived GPUI `Application`).
- [src/bin/leanget_host.rs](src/bin/leanget_host.rs) — Invoked by Chromium browsers; forwards 4-byte LE framed JSON to the pipe published in `%LOCALAPPDATA%\LeanGet\ipc-pipe` and launches `leanget.exe` if needed.
- [extension/background.js](extension/background.js) — Intercepts `chrome.downloads.onCreated` (pauses only when eligible, resumes on fallback; decision in [eligibility.js](extension/eligibility.js), `node extension/eligibility.test.js`) and context-menu clicks, forwarding URL, referrer, user-agent, and cookies to `dev.rolarocka.leanget`; splits and sends oversized Batch Grabber messages via [batch.js](extension/batch.js) (`node extension/batch.test.js`); accepts cookie/batch requests only from its own popup via [sender.js](extension/sender.js) (`node extension/sender.test.js`).
- Dependency flow: `extension/` -> `leanget-host.exe` -> `io::ipc` -> `core::engine` -> `tokio::sync::watch` -> `ui/` & `io::win32_tray`.

# AGENTS.md — LeanGet Developer & Agent Guide

## 1. Quick Start & Navigation
- **Read [`./INDEX.md`](./INDEX.md) first** before running broad searches across the repository.
- **Environment:** Windows 11 with PowerShell 7 (`pwsh`). Use native Windows paths and PowerShell-safe commands.
- **Language Policy:** All code, identifiers, comments, and commit messages are in English.
- **Read [`docs/RUNBOOK.md`](docs/RUNBOOK.md) before releasing, publishing, or running test copies of the app.** It holds the release process, the personal-data audit, current status, open items and the traps that already happened (for example a test copy repointing the browser bridge in `HKCU` through its **Set up in Chrome** button). Historical audit/session logs (sections 11–103) live in `docs/history/2026.md` — only open that file when tracing a specific past regression.

## 2. Architecture Overview
LeanGet is a minimalist, native Windows 11 HTTP/HTTPS download manager built with **Rust**, **GPUI `0.2.2`**, **Tokio**, and a **Manifest V3 Chromium extension**:

- **`leanget.exe` (`src/main.rs`)**:
  - **UI (`src/ui/`)**: GPUI `0.2.2` desktop application with `MainView` (full list, live speed sparkline, segment progress bars, SHA-256 verification, clipboard sniffer), `MiniView` (always-on-top compact floating bar), and `SettingsView`.
  - **Single-Application Tray Mode (RUNBOOK §59)**: One long-lived GPUI `Application` per process; Full/Mini windows open/close inside it driven by `tokio::sync::watch<AppMode>`, and a never-shown 1×1 PopUp sentinel keeps GPUI alive with zero visible windows in `AppMode::Tray` (GPUI 0.2.2 posts `WM_QUIT` when its last HWND disappears). `WindowsPlatform`/`DirectXDevices` stay resident in Tray mode — the former ~0 VRAM property is gone (per-session `Application` creation leaked ~32 MB/+24 threads/+137 handles per reopen, upstream zed#68164).
  - **Download Engine (`src/core/engine.rs`)**: Multi-threaded Tokio runtime (`leanget-net`) supporting multi-segment HTTP `Range` downloads (`1–8` segments), `If-Range` ETag/Last-Modified validation, 512 KiB write buffering, global token-bucket throttling (`src/core/throttle.rs`), and `.leanget.part` / `.leanget.meta` crash-safe resume.
  - **Win32 & IPC (`src/io/`)**: Dedicated Win32 Tray thread (`Shell_NotifyIconW` with tooltip/balloon updates), per-user Named Pipe IPC server (`\\.\pipe\LeanGet.IPC.<random>`, discovered via `%LOCALAPPDATA%\LeanGet\ipc-pipe`, current-user-only DACL), `ITaskbarList3` progress & `FlashWindowEx`, `SetThreadExecutionState` sleep inhibitor, and Explorer reveal.
- **`leanget-host.exe` (`src/bin/leanget_host.rs`)**:
  - Minimal Chromium Native Messaging host (~370 KB with the static C runtime) with `#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]`.
  - Reads 4-byte little-endian length-prefixed JSON from `stdin`, discovers the per-user pipe via `%LOCALAPPDATA%\LeanGet\ipc-pipe`, forwards the message (auto-launching `leanget.exe` if not running), and writes the length-prefixed JSON response to `stdout`.
- **Browser Extension (`extension/`)**:
  - MV3 extension (`manifest.json`, `background.js`, `batch.js`, `sender.js`, `protocol.js`, `content.js`, `popup.html`, `popup.js`) that intercepts downloads above `minSizeMB` (default 1 MB) or via context menu (*"Download with LeanGet"*), supports `Alt+Click` bypass (`content.js`), forwards URLs + cookies/headers to `dev.rolarocka.leanget`, splits oversized Batch Grabber messages under the 256 KiB native cap (`batch.js`, tested by `node extension/batch.test.js`), accepts cookie/batch requests only from its own popup (`sender.js`, tested by `node extension/sender.test.js`), stamps every message with the protocol version (`protocol.js`, must equal `IPC_PROTOCOL_VERSION` in `src/io/ipc.rs`, tested by `node extension/protocol.test.js`), and flashes a cyan `↓` badge.

## 3. Module Map
- `src/main.rs` — Entry point, CLI flags (`--tray`, `--smoke-exit-ms`, `--register-native-host`, URL forwarding), early single-instance IPC claim (`start_early`/`HandlerSlot`), tray/IPC wiring (`AddDownload` / `AddBatch`), `OpenFolder` & schedule tick monitor, `AppMode` UI loop.
- `src/config.rs` — `Config` and `PersistedState` (`%APPDATA%\LeanGet\` or `<exe_dir>\data\` in Portable Mode), normalization, `.corrupt` backup recovery, custom Appearance hex/presets, proxy, archive/MOTW flags, `MiniBackdrop`, `SiteRule`, `ScheduleConfig`.
- `src/core/model.rs` — `DownloadItem` (`expected_sha256`, `sha256_verified`), `DownloadStatus`, `EngineSnapshot`, `PersistedStats`, `AddDownloadRequest`.
- `src/core/engine.rs` (+ `src/core/engine/{lifecycle,post_process,queue,relink,snapshot,tests}.rs`) — `DownloadEngine`, queue scheduler (`schedule_queue`, `start_now`, `retry_failed`, `ScheduleConfig`), HTTP probing, dynamic work-stealing, cooperative retries, per-host `429`/`503` cap, strict `If-Range`, runtime HTTP proxy, `.zip`/`.tar.gz`/`.tar` auto-extract + Recycle Bin, auto-SHA-256, duplicate lookup, site rules.
- `src/core/archive.rs` — Bounded, traversal-safe `.zip`/`.tar.gz`/`.tar` extraction into a unique `<archive> (n)` folder; `ZoneMark` copies Mark of the Web onto every extracted file (also used by `remote_zip.rs`).
- `src/core/update.rs` — Opt-in manual GitHub Releases update checker & semver comparison (portable and dev builds).
- `src/core/app_update.rs` — In-app updates for installed copies: Velopack `UpdateManager` with a proxy-aware `reqwest` source on `releases/latest/download/`, download with progress, `restart_to_apply`, `apply_pending_on_exit`. Blocking: call from a plain background thread, never a Tokio worker.
- `src/core/log_redact.rs` — Signed query token & credential redaction for stored/UI failure text and `:Zone.Identifier`.
- `src/core/filename.rs` — RFC 5987 / `Content-Disposition` / URL filename resolution, path traversal & Windows reserved-name sanitization, file-type subfolder categorization, in-memory & disk deduplication.
- `src/core/throttle.rs` — Global token-bucket rate limiter (`GlobalThrottle`).
- `src/core/hash.rs` — Streaming SHA-256 computation and clipboard hash extraction.
- `src/io/atomic_fs.rs` — Atomic temp-file write + replace (`write_atomic`) and NTFS `:Zone.Identifier` writer.
- `src/core/task.rs` — One download from probe to `Completed`: finalization (claim target, Mark of the Web on the `.part`, rename), `Finalizing` post-processing (SHA-256, auto-extract), single-stream fallback checks.
- `src/core/http.rs`, `src/core/ranged.rs`, `src/core/part_file.rs` — Probing, redirects and validators; ranged segments and the single-stream writer; resume metadata (`META_FLUSH_INTERVAL`).
- `src/core/remote_zip.rs` — Remote ZIP listing and selective extraction over HTTP Range: suffix-range fallback (`fetch_tail`), `If-Range`, CRC-32, `PartialExtraction`.
- `src/core/state_persist.rs` — Debounced `state.toml` writer, including the pending post-processing entries.
- `src/io/ipc.rs` — Named Pipe server & client (`IpcCommand`, `IpcResponse` with `protocol`/`app_version`, `decode_request` and `IPC_PROTOCOL_VERSION`, `start_early`/`HandlerSlot`, `AddBatch` cap).
- `src/io/win32_window.rs` — HWND extraction, `DWMWCP_ROUND` + Acrylic/Mica backdrop (`DWMWA_SYSTEMBACKDROP_TYPE`), edge snap, `TaskbarProgress` (`ITaskbarList3`), `flash_taskbar_icon`, `is_window_minimized`, `SleepInhibitor`, local clock & sleep/shutdown hooks.
- `src/io/win32_tray.rs` — Win32 notification icon, context menu, balloon notifications.
- `src/io/win32_shell.rs` — `open_file`, `open_url_in_browser`, `open_folder_in_explorer`, `recycle_file` (`SHFileOperationW`), and `SHOpenFolderAndSelectItems` Explorer reveal.
- `src/io/native_host_reg.rs` — HKCU Native Messaging & Run-key autostart registration; `allowed_extension_ids` (pinned, store and configured IDs), `CHROME_STORE_EXTENSION_ID` / `EDGE_STORE_EXTENSION_ID` (set once the listings are live).
- `src/io/velopack_hooks.rs` — Velopack startup hooks (`--veloapp-*`), pack id `LeanGet.App`, bridge registration after install/update and cleanup before uninstall.
- `src/ui/legal.rs` — Embedded `LICENSE`, `THIRD_PARTY_LICENSES.txt` and `PRIVACY.md`, copyright/no-warranty notice, `open_embedded_text` (Settings → About).
- `src/ui/` — `mod.rs` (`SharedAppContext`, `TextTooltip`/`text_tooltip`, shortcut parsing, formatters), `theme.rs`, `text_input.rs`, `main_view.rs` (+ `main_view/{helpers,row,overlays,widgets,tests}.rs`), `mini_view.rs` (snap, Dynamic Pill auto-collapse, `.url` dropzone, resize/drag), `settings_view.rs` (+ `settings_view/cards/`).
- `extension/`, `packaging/release-local.ps1`, `.github/workflows/{ci,release}.yml` — MV3 extension (Batch Grabber + `Alt+Click`), CI verification, Velopack release packaging.

## 4. Build & Verification Commands (`pwsh`)
Run all checks from the repository root:

**Verify entry point:** `.\scripts\verify.ps1` runs the full list below as quiet-on-pass gates (`cargo fmt --check`, clippy `--all-targets` `-D warnings`, `cargo test`, every Node suite — `extension\*.test.js` plus `packaging\sign-release-feed.test.js` and `packaging\gen-third-party-licenses.test.js`, enumerated dynamically so a newly added suite becomes a gate automatically — trailing-whitespace grep, release build, portable smoke). `cargo fmt --check` is a gate in both `scripts/verify.ps1` and `.github/workflows/release.yml` (no longer advisory since the repo-wide formatting cleanup in `4e9dfa8`).
```pwsh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
node extension\batch.test.js
node extension\sender.test.js
node extension\protocol.test.js
node extension\eligibility.test.js
node extension\timeout.test.js
node extension\router.test.js
node extension\badge.test.js
node extension\content.test.js
node extension\permissions.test.js
node extension\popup.test.js
node packaging\sign-release-feed.test.js
node packaging\gen-third-party-licenses.test.js
git grep -nI -E '[[:blank:]]+$'
cargo build --release
$smoke = "$env:TEMP\leanget-smoke"; New-Item -ItemType Directory -Force $smoke | Out-Null
Copy-Item target\release\leanget.exe $smoke -Force; Set-Content "$smoke\portable.flag" 'portable=1'
(Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms','1200' -Wait -PassThru).ExitCode
```
- The smoke run **must** use the portable copy: the exe in `target\` would load and rewrite the real profile in `%APPDATA%\LeanGet`. The exit code must be `0`.
- `cargo clippy --all-targets -- -D warnings` must pass with **0 warnings**.
- `git grep -nI -E '[[:blank:]]+$'` must return no matches. `cargo fmt --check` must pass (gate in `scripts/verify.ps1` and in `release.yml`); keep any repo-wide `cargo fmt` cleanup isolated from functional changes.
- **Local release (while GitHub Actions is unavailable):** `pwsh -File packaging\release-local.ps1` builds with the home directory remapped out of the binaries, scans them for the user profile path and computer name, and writes the ZIP, exe and `SHA256SUMS.txt`. Publishing steps and approvals: `docs/RUNBOOK.md` section 4.
- If `leanget.exe` is currently running in the system tray, `cargo build --release` will fail with `os error 5` when overwriting `target\release\leanget.exe`; ask the user to close the running instance before rebuilding release.

## 5. Critical GPUI `0.2.2` & Win32 Invariants
Do **not** violate these constraints:
1. **`gpui` Cargo Features**: Keep `gpui = { version = "0.2.2", default-features = false, features = ["font-kit"] }`. Enabling default `windows-manifest` causes an `RT_MANIFEST` linker collision with `build.rs`.
2. **`reqwest` TLS**: Keep `reqwest = "0.12"` with `default-features = false, features = ["rustls-tls", "stream", "gzip", "http2"]`. Do not upgrade to `0.13` (pulls `aws-lc-rs`, requiring CMake/NASM). The `http2` feature (perf pass P-05) only enables the already-locked `h2`/`hyper` HTTP/2 path so the adaptive flow-control window takes effect.
3. **Mini-View Dragging & Resizing**: `window.start_window_move()` is a no-op on Windows in GPUI `0.2.2`, and calling `SendMessageW(WM_NCLBUTTONDOWN, HTCAPTION)` inside a GPUI `on_mouse_down` handler causes a `RefCell` re-entrancy panic (`abort`). Keep the `SetCapture` + `GetCursorPos` + `SetWindowPos` + `ReleaseCapture` move pattern and register window-wide capture-phase `MouseMoveEvent`/`MouseUpEvent` resize listeners inside `canvas` (`DrawPhase::Paint`) driving `window.resize()` in `src/ui/mini_view.rs`.
   - **Modal Win32 dialogs** (`IFileOpenDialog::Show`, `MessageBoxW`, ...) must never run inside a GPUI event handler: their message loop re-enters GPUI and aborts the process. Run them on their own thread and send the result back with `cx.spawn` (see `SettingsView::pick_download_folder`).
4. **Scrollable Containers**: GPUI `overflow_y_scroll()` requires `.id(...)` (`Stateful<Div>`).
   - **Ellipsis**: use `.line_clamp(1).text_ellipsis()`, not `.truncate()` (it caches the unbounded measurement under `white-space: nowrap` and never draws `…`).
   - **`uniform_list` rows must be equally tall** (download rows keep an invisible 4 px progress slot when completed).
   - **Tooltips**: `.tooltip(text_tooltip(theme, "…"))` from `src/ui/mod.rs` on any icon-only control.
5. **Async & Channel Primitives**:
   - Use `tokio::task::JoinSet::join_next()` in `select!` loops (cancel-safe; never `Vec::remove(0)`).
   - Use `watch::Sender::send_replace()` (not `.send()`, which is a no-op when 0 receivers are attached).
   - Named Pipe JSON messages must use UTF-8 **without BOM** (`[System.Text.UTF8Encoding]::new($false)` in PowerShell).
6. **Win32 Threading**:
   - `TaskbarProgress` uses `ComStaGuard` (`CoInitializeEx(COINIT_APARTMENTTHREADED)`).
   - `SleepInhibitor` runs on a dedicated pinned OS thread calling `SetThreadExecutionState`.

## 6. Coding & Safety Rules
- **No `unwrap()` / `expect()`** on OS, filesystem, network, parsing, or UI code paths (tests excluded).
- **`unsafe` Containment**: Keep all `unsafe` Win32/COM calls inside `src/io/` with an explicit `// SAFETY:` comment explaining the upheld invariants.
  - **Exception — `src/bin/leanget_host.rs`**: this small Native Messaging host intentionally calls Win32 directly instead of linking `gpui`/the download engine (it must stay a ~370 KB standalone exe with the static C runtime). Its `unsafe` blocks are a narrowly scoped exception to the `src/io/` rule and must keep an explicit `// SAFETY:` comment like `src/io/` code.
- **Mark of the Web**: every file LeanGet writes from the network (downloads, auto-extracted archive entries, Remote ZIP entries) gets the `Zone.Identifier` stream when `write_zone_identifier` is on (`archive::ZoneMark`). Never add a write path that skips it. Downloads are marked on the `.part` before the final rename. Marking returns a `Result`: finalize retries once (transient AV lock) and every persistent failure is logged via `diag` — on non-NTFS targets (FAT32/exFAT) no ADS can exist, so it is best-effort by necessity there, never silent.
- **Post-processing lifecycle**: a finished file is `DownloadStatus::Finalizing` (active, not terminal) until SHA-256 and extraction end; it is saved as `Completed` plus a `PersistedState::post_processing` entry. `DownloadEngine::new` must not start work; only the single-instance primary calls `resume_interrupted_post_processing`. `cancel_remove` always removes the row.
- **DLL search order**: keep `cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800` in `build.rs`; it stops DLL planting from the exe folder (`docs/RUNBOOK.md` section 11).
- **Static C runtime**: keep `target-feature=+crt-static` in `.cargo/config.toml` and in every `RUSTFLAGS` a script sets (`RUSTFLAGS` replaces the config); a clean Windows has no `VCRUNTIME140.dll` (`docs/RUNBOOK.md` section 10).
- **Sanitization & Atomicity**: Always route filenames through `src/core/filename.rs` and config/state/meta writes through `src/io/atomic_fs::write_atomic`.
- **No build-path leaks**: never use `env!("CARGO_MANIFEST_DIR")` or similar macros in shipped code, and never write local absolute paths (user profile, computer name) into docs or the repo.
- **Public Repo Hygiene**: Never commit personal or internal TODOs, handoffs, session state, review dumps, or agent notes (`TODO.md`, `docs/TODO*.md`, `docs/PC_TODO*.md`, `HANDOFF*.md`, `docs/HANDOFF*.md`, `STATE.md`, `*.local.md`, `docs/archive/`, `.agents/`, `externalreview.md`, `.env*`). Keep private owner checklists outside the repository; track public bugs and roadmap items in GitHub Issues.
- **Git Gate**: Stage explicit file paths only (`git add <paths>`); never `git add .`, `git add -A`, `--no-verify`, or `--force`. Work on a dedicated topic branch and keep `main` untouched. Commit and push only when the owner authorizes them; push only the requested branch. Do not create a pull request, merge, or fast-forward `main` unless explicitly requested. Ask before starting GitHub Actions.

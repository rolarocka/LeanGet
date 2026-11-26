# Handoff: LeanGet Feature Expansion & Release State

_Date: 2026-11-26_

## 1. Current Verified State
- `cargo clippy --all-targets -- -D warnings`: **0 warnings**.
- `cargo test`: **126 lib tests + 5 `leanget-host` tests passed, 0 failed**.
- `node --check`: `extension/background.js`, `extension/content.js`, `extension/popup.js` passed.
- `cargo build --release` & `.\target\release\leanget.exe --smoke-exit-ms 1200`: updated right after final code changes.
- Repo docs updated: `README.md`, `LICENSE` (GNU GPL v3.0 verbatim), `PRIVACY.md`, `THIRD_PARTY_NOTICES.md` (617 Cargo.lock packages), `INDEX.md`, `AGENTS.md`, `HANDOFF.md`.

## 2. Implemented Across All 5 Pillars
1. **Windows 11 HUD & Completion Hooks**
   - `MiniView` magnetic screen-edge snap (`18 px`, `snap_rect_to_work_area_edges` in `src/io/win32_window.rs`).
   - Optional idle Dynamic Pill auto-collapse (`mini_auto_collapse`, `168×34` px after 5 s idle) with automatic restore on hover, intake pulse, or active download.
   - `MiniView` `.url` drag-and-drop zone (`on_drop::<ExternalPaths>` using shared `ui::extract_urls_from_external_paths`).
   - Windows 11 DWM backdrop options (`MiniBackdrop::{None, Acrylic, Mica}` via `DWMWA_SYSTEMBACKDROP_TYPE`).
   - Session-scoped `AfterCompletionAction` (`OpenFolder`, `Sleep`, `Shutdown`) in `MainView` with a 15 s cancelable countdown before calling `sleep_system()` / `shutdown_system()`.
2. **Chromium Extension 2.0 & Site Automation**
   - Popup Batch Link Grabber (`extension/popup.html`, `extension/popup.js`, `extension/content.js`, `extension/background.js`) + bounded `IpcCommand::AddBatch` (`src/io/ipc.rs`, `src/main.rs`).
   - Per-domain `SiteRule`s (`subfolder`, `max_connections`, `show_mini`) in `Config`, `DownloadEngine`, and `SettingsView`.
   - Failed auth/cookie **Re-auth** action in `MainView` opening the item's referrer/source URL in the browser via `win32_shell::open_url_in_browser` while preserving `.part`/`.meta`, paired with `replace_url_and_cookies`.
3. **Engine Intelligence & Speed**
   - Dynamic work-stealing verified with disjoint split test (`claim_or_steal_segment_splits_tail_without_overlap`).
   - Per-host temporary `429`/`503` concurrency backoff (`host_caps` in `DownloadEngine`).
   - Night Mode / Download Schedule (`ScheduleConfig` + Win32 `GetLocalTime` check in `schedule_queue` and 30 s monitor tick).
   - Automatic post-download SHA-256 verification (`expected_sha256` / `sha256_verified`) surfaced in `MainView`.
4. **Post-Processing & Power-User Extras**
   - Universal archive extraction (`.zip`, `.tar.gz`, `.tgz`, `.tar`) using `zip`, `flate2`, `tar` with traversal/symlink guards + optional Win32 Recycle Bin cleanup (`recycle_file` via `SHFileOperationW`).
   - NTFS Mark-of-the-Web (`:Zone.Identifier` ADS via `atomic_fs::write_zone_identifier`) with token redaction.
   - Inline Duplicate Download Guard (`find_existing_completed` + *Open existing* / *Download again* banner).
   - Local cumulative stats (`PersistedStats`: completed count, total bytes, peak speed) saved in `state.toml`.
5. **Distribution, Portable Mode & Opt-In Updates**
   - Portable Mode (`portable.flag` or `leanget.portable` beside `leanget.exe` -> `<exe_dir>\data\`, badge in Settings).
   - Opt-in manual **Check for updates** in Settings (`src/core/update.rs`, zero automatic startup traffic).
   - Release workflow (`.github/workflows/release.yml`) and Inno Setup script (`packaging/leanget.iss`).

## 3. Manual Desktop Verification Checklist (Interactive Session)
Automated checks in this session ran in a locked headless Windows session (`GetCursorPos()` returns `(0, 0)`), so desktop visuals & interactive pointer flows should be spot-checked by the user:
1. Mini-View drag snap at screen edges, `◢` corner resize to expanded detail list, Dynamic Pill auto-collapse/expand, and Acrylic/Mica backdrop look.
2. Extension Batch Link Grabber in Chrome/Edge (`Grab Links` on a downloads page → filter → send batch).
3. After-Completion Hook countdown (`After: Folder` / `Sleep` / `Shutdown` + Cancel) and archive extract + Recycle Bin flow.
4. `portable.flag` next to `leanget.exe` routing config/state into `.\data\`.

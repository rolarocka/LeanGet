# Handoff: LeanGet Post-Feature & Release State

_Date: 2026-11-26_

## 1. Current Verified State
- **Checks (prior to `Cargo.toml` license metadata addition; re-running right after doc writes)**:
  - `cargo clippy --all-targets -- -D warnings`: 0 warnings.
  - `cargo test`: 118 lib tests + 5 `leanget-host` tests passed, 0 failed.
  - `cargo build --release`: succeeded cleanly (`target\release\leanget.exe`, `target\release\leanget-host.exe`).
  - `.\target\release\leanget.exe --smoke-exit-ms 1200`: exit code 0.
- **Repository Docs & Governance Added**:
  - `LICENSE` (GNU GPL v3.0 verbatim text, `Cargo.toml` `license = "GPL-3.0-only"`).
  - `PRIVACY.md` (zero-telemetry, local-only storage, extension permissions, in-memory cookie & log-redaction policy).
  - `THIRD_PARTY_NOTICES.md` (Cargo.lock license breakdown + direct dependency table).
  - `README.md`, `INDEX.md`, `AGENTS.md` updated to match current implementation.

## 2. Completed Since `b6e78be`
- **Previous Handoff P2/P3 Items Resolved**:
  - Cookie-gated restart protection (`had_cookies` in `src/core/model.rs` & `src/core/engine.rs`).
  - Forwarded IPC URL retry on `"still starting"` and clean teardown ordering in `src/main.rs` (`IpcServer` dropped after engine/runtime teardown).
  - Early single-instance claim (`start_early` / `HandlerSlot`) and per-connection IPC workers (`src/io/ipc.rs`).
- **Engine & Reliability (`src/core/engine.rs`, `src/core/log_redact.rs`, `src/config.rs`)**:
  - Cooperative per-segment retries honoring `Retry-After` + redirect-expiry fallback to the original URL on `401`/`403`/`404`/`410`.
  - Strict RFC 9110 `If-Range` strong-validator checks (strong `ETag`, `Last-Modified` only when at least 1 s older than `Date`).
  - Signed URL/token log redaction (`redact_log_text`).
  - Live HTTP proxy configuration (`DownloadEngine::set_proxy`, `Config::proxy_url`).
  - Optional post-completion safe `.zip` auto-extraction (`Config::auto_extract_zip`, sanitized via `enclosed_name()`).
- **UI & Mini-View (`src/ui/main_view.rs`, `src/ui/mini_view.rs`, `src/ui/settings_view.rs`, `src/io/win32_window.rs`, `src/io/win32_shell.rs`)**:
  - `MainView`: status filter pills (`All`, `Active`, `Paused`, `Completed`, `Failed`), live filename search input, `Retry failed` batch action, and `Open` file button (`win32_shell::open_file`).
  - `SettingsView`: Appearance 10 accent presets + custom `#RRGGBB` accent & background hex inputs, live HTTP proxy input, and auto-extract `.zip` toggle.
  - `MiniView`: Windows 11 `DWMWCP_ROUND` rounded corners (`src/io/win32_window.rs`), adjustable transparency (`mini_opacity_enabled` / `mini_opacity_pct`), scrollable per-download detail mode (`>= 120` px tall), and fixed resize tracking (paint-phase `canvas` `window.on_mouse_event` capture listeners + direct `◢` grip & `24x24` corner / `8px` edge hit zones using `MouseDownEvent`/`MouseMoveEvent` logical coordinates).

## 3. Requires Manual Desktop Verification (Interactive Session Only)
Automated headless tests in this session ran in a locked Windows session (`GetCursorPos()` returns `(0, 0)`), so interactive mouse hit-testing on a real desktop could not move the OS cursor. Verify manually in the running release binary (`target\release\leanget.exe`):
1. Drag the Mini-View `◢` grip to the right and downward (`> 120` px tall) -> verify smooth resizing without dropping capture and automatic transition to the per-download detail list.
2. Verify Mini-View background transparency toggle & opacity slider with and without active downloads, plus rounded corners (`DWMWCP_ROUND`) and browser-intake accent border glow.
3. Verify `Open` on a completed download, HTTP proxy toggle, auto-extract `.zip`, Appearance custom hex colors, and Chrome/Edge/Brave extension `Alt+Click` bypass (`extension/content.js`).

## 4. Remaining Low-Priority Polish (Optional)
- In-flight `swept_targets` cache eviction/capping in `src/io/atomic_fs.rs` if long-running sessions touch thousands of distinct folders.
- `node --check` on `extension/*.js` if Node.js is installed in the verification environment.

# Changelog

All notable changes to **LeanGet** are documented in this file.

## [Unreleased]

### Added
- **Row Right-Click Context Menu (`MainView`):** Status-aware context menu on download cards (`Open file`, `Reveal in Explorer`, `Verify/Copy SHA-256`, `Pause/Resume`, `Start now`, `Update URL`, `Copy URL`, `Remove`) with viewport clamping and `Esc` / backdrop dismissal.
- **Browser Extension Onboarding & Auto-Registration:**
  - Pinned RSA-2048 public `"key"` in `extension/manifest.json` yielding a stable Chromium extension ID (`dkkgnfiiopeaacamdenhhjpgglpgohfc`).
  - Automatic HKCU Native Messaging host registration on application launch (`src/main.rs`) and default ID fallback in `Config::normalize`.
  - Per-browser status (`Chrome / Edge / Brave`) and **Add to Chrome / Edge / Brave** onboarding buttons in Settings (`STORE_PUBLISHED` registry-offer gate + clipboard URL copy & highlighted folder reveal before store publication).
- **Fullscreen / Busy Do-Not-Disturb Guard (`src/io/win32_window.rs`):** `is_user_do_not_disturb()` via `SHQueryUserNotificationState` suppresses interrupting browser-intake popups and automatic Mini/Full window surfacing during fullscreen games, presentations, or lockscreen sessions.
- **Remote ZIP Directory Inspector (`src/core/remote_zip.rs`):** `inspect_remote_zip()` reads EOCD (including ZIP64) and Central Directory entries using at most two small HTTP Range requests without downloading file payloads.
- **Remote ZIP Picker & Selective Extraction (`src/ui/main_view.rs`, `src/core/remote_zip.rs`, `src/core/engine.rs`):** `Inspect ZIP…` in the row context menu opens a modal with per-entry checkboxes (`Select all` / `None`), sizes, `Esc`/backdrop dismissal, and wheel scrolling. `Extract N` fetches only the selected entries (Local Header + compressed bytes via `Range`), inflates `stored`/`deflate`, rejects encrypted/unsupported/oversized entries, sanitizes every path component below `<download_dir>\<archive>\`, and writes atomically. Covered by `tests/remote_zip_ranges.rs` against a local HTTP range server.
- **Anti-Bot Status Hints (`src/core/http.rs`, `src/core/ranged.rs`):** `cf-mitigated: challenge` and Cloudflare `403/429/503` responses now surface an actionable message ("download it in the browser") instead of a bare `HTTP 403`.
- **Live Relink Validation (`src/core/engine.rs`):** `DownloadEngine::validate_relink_probe()` verifies range support and matching `Content-Length` before reusing partial download state.
- **New Theme Presets (`src/ui/settings_view.rs`):** Added **Graphite Dark** (`#16181d`) and **Soft Paper** (`#f4f6f8`) presets alongside the existing OLED/Light themes.

### Changed
- **Embedded SVG Icons (`src/ui/assets.rs`, `resources/icons/`):** The Mini-View opacity/expand/hide buttons and the row dismiss/delete controls render 14 px monochrome SVGs (tinted by the theme text colour) instead of `◐ ↗ ×` glyphs; `Application::new().with_assets(...)` serves them from the binary (no external files).
- **Theme Contrast & Chip Styling (`src/ui/theme.rs`, `src/ui/settings_view.rs`, `src/ui/main_view.rs`):**
  - Replaced dark solid active chips with soft-tinted `selection_bg` pills (`accent` border, `accent_text` label) that brighten smoothly on hover instead of darkening.
  - Added dedicated `primary_bg` / `primary_hover` / `primary_fg` tokens for solid primary CTA buttons (`Download`) with guaranteed WCAG AA white-text contrast (`≥ 4.5:1`) in both Light and Dark themes, and brighter hover states in Light mode.
  - Framed the `MainView` empty state inside a subtle bordered surface card.

## [0.1.0] - 2026-11-26

### Added
- Native Windows 11 HTTP/HTTPS download manager in Rust + GPUI (`0.2.2`) + Tokio.
- Multi-segment HTTP/HTTPS engine (`1–8` segments) with dynamic work-stealing, `If-Range` strong validators, per-host `429`/`503` backoff, proxy support, Night Mode schedule, per-domain site rules, safe `.zip`/`.tar.gz`/`.tar` auto-extraction, NTFS `:Zone.Identifier`, and automatic SHA-256 verification.
- Full Window, Floating Mini-View (Acrylic/Mica, edge snapping, Dynamic Pill), and Zero-VRAM Win32 Tray modes.
- Companion Manifest V3 Chromium extension (`extension/`) with `leanget-host.exe` Native Messaging bridge and Batch Page-Link Grabber.

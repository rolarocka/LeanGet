# Handoff: Design-Baseline Compliance & Startup Fixes

> **Historical snapshot.** Written during an earlier session and not updated since. For the current
> state, release process and known traps read [docs/RUNBOOK.md](../../RUNBOOK.md) first.
> Since then: releases `v0.1.0` and `v0.1.1` (security fixes, RUNBOOK section 11; [CHANGELOG.md](../../../CHANGELOG.md)).

_Date: 2026-11-27 · Branch: `main` · Base: `87b8fe0`_

## 1. Goal & Phase

Delivered design-baseline compliance, contrast & preset refinements, right-click row context
menu, browser-extension onboarding with pinned ID + startup auto-registration, fullscreen
Do-Not-Disturb guard, live-relink probe validation, and remote ZIP Central Directory
inspection.

## 2. Verified State

- `cargo clippy --all-targets -- -D warnings`: **0 warnings**.
- `cargo test`: **155 lib tests + 6 `leanget-host` tests passed, 0 failed**.
- `cargo build --release` and `--smoke-exit-ms 1500`: **exit 0**.
- `node --check extension\background.js|content.js|popup.js` & `node extension\batch.test.js`: **PASS**.
- `git diff --check`: **PASS**.

## 3. Settled Decisions

- **No redesign**: existing OLED/Mono identity, two-line card list, and copy are kept.
- **Custom backgrounds**: text/accent/track/control tokens are re-derived from the actual
  background (`ensure_contrast_hex`), instead of trusting fixed neutral values.
- **Control borders**: resting state targets ~2:1 (WCAG label exemption), focus/hover ≥3:1.
  Strict 3:1 resting borders are still an open decision.
- **Row density**: two-line cards (~66 px) kept for now; true 28–36 px rows need the
  single-line redesign decision.
- **Header**: two-tier intake header (~90 px) kept; documented deviation from 36–44 px.
- **Screenreader/UIA**: blocked by gpui 0.2.2 (no accessibility layer); needs an
  explicit upgrade/backlog decision.
- **Submit callbacks** always run through `Window::defer` to avoid entity re-entrancy.
- **Tab stops** must be set on the `FocusHandle` (`cx.focus_handle().tab_stop(true)`),
  not only via the element's `.tab_stop(true)`.
- **Settings chips**: one helper (`focusable_chip`) attaches the stable handle, the ring and
  Enter/Space, and runs the same closure as the click, so mouse and keyboard cannot drift.
  Ring colour is `on_accent` on selected chips, `text_primary` otherwise.
- **Settings scrolling**: gpui 0.2.2 does not scroll `overflow_y_scroll` divs on its own.
  The panel now uses `ScrollHandle` + `track_scroll` + an `on_scroll_wheel` handler, and
  `ScrollAnchor` per section card reveals the focused card (only when the card changes).

## 4. Active Files

| Area | Path |
|---|---|
| Theme tokens, contrast tests | `src/ui/theme.rs` |
| Main view, focus registry, `uniform_list`, toolbar | `src/ui/main_view.rs` |
| Settings panel, Back focus, hex alignment | `src/ui/settings_view.rs` |
| Text input Tab stop + deferred submit | `src/ui/text_input.rs` |
| Mini view sizing | `src/ui/mini_view.rs` |
| `tnum` helper | `src/ui/mod.rs` |
| DPI clamp, 400 ms stale-pipe grace, panic cleanup | `src/main.rs` |
| Read-only audit report (findings table) | conversation only; no file committed |

## 5. Remaining Work (ordered for tomorrow)

1. ~~**Settings chips into the focus model (P1 remainder).**~~ **Done** in `src/ui/settings_view.rs`.
2. ~~**Right-click context menu on download rows (P2-10).**~~ **Done** in `src/ui/main_view.rs`
   (status-aware anchored menu with Open/Reveal/Verify or Copy SHA-256/Pause or Resume/Start now/Update URL/Copy URL/Remove + `Esc`/backdrop dismiss).
3. ~~**Browser-extension onboarding (Section 8).**~~ **Done** in `extension/manifest.json`
   (pinned `"key"` -> `dkkgnfiiopeaacamdenhhjpgglpgohfc`), `src/io/native_host_reg.rs`
   (`DEFAULT_EXTENSION_ID`, `STORE_PUBLISHED` gate, `offer_extension`, `ChromiumBrowser`),
   `src/config.rs`, `src/main.rs` (auto-register on launch), and `src/ui/settings_view.rs`
   (per-browser status + "Add to Chrome / Edge / Brave").
4. ~~**Fullscreen Do-Not-Disturb guard.**~~ **Done** in `src/io/win32_window.rs`
   (`is_user_do_not_disturb` via `SHQueryUserNotificationState`) and `src/main.rs` (suppresses
   browser-intake popups/mode-switches during fullscreen games, presentations, or lockscreen).
5. ~~**Live-relink validation & Remote ZIP inspector.**~~ **Done** in `src/core/engine.rs`
   (`DownloadEngine::validate_relink_probe`) and `src/core/remote_zip.rs`
   (`inspect_remote_zip` + `parse_central_dir_bounds` + `parse_entries_from_windows`).
6. **Row density decision (P2-3).** Keep ~66 px cards, or implement 32–36 px single-line
   rows with an overflow action menu; adjust `uniform_list` accordingly.
7. **Vector icon set (P3-3).** Replace glyphs (`× ↓ ✓ ✗ ◐ ↗ ▶︎ −`) with 16 px SVGs and add
   tooltips/accessible names for the MiniView icon-only buttons.
8. **Screenreader/UIA (P1-4).** Decide: document the gpui 0.2.2 limitation or plan an
   AccessKit/GPUI upgrade (breaks the pinned stack).
9. **Visual matrix.** Light theme, 100 / 150 / 200 % DPI, empty/error/hover/pressed states,
   long German labels; capture screenshots.
10. **Optional future enhancements.** Browser TLS-fingerprint emulation (`wreq`/HTTP2),
    Remote-ZIP UI picker dialog, `aria2`-compatible JSON-RPC / CLI subcommands.

## 6. Gotchas

- Release build fails with `os error 5` if `leanget.exe` is running; close it first.
- `target\release\leanget.exe` is the current build; `cargo build --release` is incremental.
- `uniform_list` requires uniform item height; each row wrapper adds `pb_2` for spacing.
- Config/state live in `%APPDATA%\LeanGet\` (portable mode: `<exe>\data\`). Test backups
  from this session are in `%TEMP%\leanget-*.bak2` and may disappear after a reboot.
- Panic hook now removes this process's IPC discovery file; force-kills are covered by the
  400 ms stale grace.
- Previous feature-expansion handoff (126 tests) is preserved in git history (commit `46ff25f`).

## 7. Next Step

All prioritized items from the current milestone are implemented, verified, and documented in
`CHANGELOG.md`, `README.md`, `INDEX.md`, and `HANDOFF.md`. See **Section 9** below for the
afternoon implementation plan covering Remote-ZIP UI, UI Polish (`P3-3`/`P2-3`/Visual Matrix),
and Browser TLS-Fingerprinting.

## 8. Browser-Extension Onboarding Status

Implemented in `extension/manifest.json` (pinned `"key"` -> `dkkgnfiiopeaacamdenhhjpgglpgohfc`),
`src/io/native_host_reg.rs`, `src/config.rs`, `src/main.rs`, and `src/ui/settings_view.rs`.
Once the Chrome Web Store / Edge / AMO listings are live, flip `STORE_PUBLISHED` to `true` in
`src/io/native_host_reg.rs` so `offer_extension` enables store-backed prompting via HKCU.

## 9. Afternoon Plan (Items 1, 2, 4)

### A. Remote-ZIP UI Picker (builds on `src/core/remote_zip.rs`)
1. **Trigger in `MainView` (`src/ui/main_view.rs`):**
   - Add a `Inspect ZIP` action in the row right-click context menu (for `.zip` URLs or `Queued`/
     `Paused` items) and/or an inline action when a `.zip` URL is entered in the intake bar.
2. **Async inspection & modal overlay:**
   - Call `remote_zip::inspect_remote_zip(&client, &url, &headers)` on the Tokio runtime and
     store `zip_preview: Option<ZipPreviewState>` (`url`, `entries: Vec<RemoteZipEntry>`,
     `selected: HashSet<usize>`, `error: Option<String>`) in `MainView`.
   - Render a scrollable overlay card with per-file checkboxes, uncompressed sizes, Select All /
     None, and `Esc` / backdrop close.
3. **Selective extraction (`src/core/engine.rs` + `src/core/remote_zip.rs`):**
   - Extend `remote_zip.rs` with selective range extraction: read only the chosen entry's Local
     File Header (`PK\x03\x04`) + compressed bytes via `Range` and decompress (`Stored` /
     `Deflate`) directly to the sanitized target path (`sanitize_windows_filename`).

### B. UI Polish (`P3-3`, `P2-3`, Visual Matrix)
1. **16 px SVG Vector Icons (`P3-3`):**
   - Add crisp monochrome SVGs under `resources/icons/` (or embedded `include_str!`) and replace
     Unicode glyphs (`× ↓ ✓ ✗ ◐ ↗ ▶︎ −`) in `MainView` and `MiniView`.
   - Add hover tooltips / accessible labels for MiniView icon-only buttons.
2. **Row Density Decision (`P2-3`):**
   - Decide between keeping the current ~66 px two-line cards or adding a compact ~34 px
     single-line mode (with an overflow `⋯` menu) and update `uniform_list` item height.
3. **Visual Matrix Check:**
   - Verify Light (`Soft Paper`, `Daylight Sky`) and Dark (`Graphite Dark`, `OLED Dark`) at
     100 %, 125 %, 150 %, and 200 % DPI across empty, active, paused, error, hover, and
     long-label states.

### C. Browser TLS-Fingerprinting (for strict Anti-Bot / CDN hosts)
1. **Evaluate Rust TLS-emulation crate:**
   - Prototype replacing or supplementing `reqwest` (`rustls-tls`) with a BoringSSL/Chrome-TLS
     impersonation client (e.g. `wreq` / `rquest` compatible with Tokio) behind an engine
     adapter trait, keeping proxy, `If-Range`, and streaming chunk behavior intact.
2. **Per-Host Profile Selection (`src/config.rs` + `SiteRule`):**
   - Add an optional `tls_profile` (`Auto`, `Chrome`, `Firefox`, `Edge`, `Raw`) on `SiteRule`
     (and a global default in `Config`), plus `cf-mitigated` header detection for clearer
     error reporting when a site presents a JS/Turnstile challenge.
3. **Verification:**
   - Add mock/local integration tests ensuring header preservation, `If-Range` resume, and
     fallback behavior remain green.

## 10. `refactor/large-files` Verification (2026-11-27, evening)

Branch `refactor/large-files`, HEAD `bafd579` (`refactor: split engine and settings_view into
modules`), working tree clean before and after the run. This closes the "Pending for tonight's
Windows PC run" note from that commit. The branch was fast-forwarded into `main` (`c37d101`) and
deleted afterwards; `main` is the only branch.

| Check | Result |
|---|---|
| `cargo clippy --all-targets -- -D warnings` | **PASS** (0 warnings; only the upstream `proc-macro-error2` future-incompat note) |
| `cargo test` | **PASS** (155 lib + 6 `leanget-host`, 0 failed) |
| `cargo build --release` | **PASS** |
| `target\release\leanget.exe --smoke-exit-ms 1500` | **PASS** (process gone after ~3 s; no exit code is observable because the release binary is `windows_subsystem`) |
| `node --check extension\background.js` / `content.js` / `popup.js` | **PASS** |
| `node extension\batch.test.js` | **PASS** (200 items -> 3 messages, all <= 256 KiB) |
| `git diff --check` | **PASS** |

UI checks against the release binary (started with the shipped `start_minimized_to_tray = true`,
so the window was opened with the IPC `show_main` command):

- Main view renders: intake bar, `Download` CTA, empty state with `Paste from clipboard`, and the
  toolbar (`After: Off`, `Focus 2M`, `5.0 MB/s`, `Mini View`, `Settings`).
- Settings panel renders after the `settings_view` split: `Download Folder` + `Browse`,
  `Default Speed Limit` chips, `Concurrency & Segments` steppers, `Appearance` presets,
  `Close Button`, `Startup & Behavior`, `Chrome / Brave / Edge Extension Bridge`
  (`Native Host: Chrome ✓ · Edge ✓ · Brave ✓`), `Night Mode / Download Schedule`,
  `Per-Domain Site Rules`, `Updates (Opt-In)`.
- Wheel scrolling over the panel works; the lower cards are reachable.
- Window closed through `WM_CLOSE`; the process exited and the tray/pipe cleanup stayed silent.

Not re-checked tonight: keyboard Tab order (verified on `main` in the earlier session), light
theme, 100/125/150/200 % DPI, long German labels, and a live end-to-end download. Screenshots
are in `%TEMP%\leanget-ui-*.png` and are not committed.

## 11. Section 9 Slice (2026-11-27, evening)

### A. Remote-ZIP picker — done

- `src/core/remote_zip.rs`: entries now carry `method`, `local_header_offset` and `flags`
  (ZIP64 offsets included). New: `local_payload_offset`, `decompress_entry` (stored/deflate,
  size-checked, encrypted/unsupported/oversized rejected, 512 MiB cap), `fetch_entry_compressed`
  (Local Header + payload via two Range GETs), `extract_entry` / `extract_entries`
  (`safe_archive_target` per component + atomic write).
- `src/core/engine.rs`: `runtime_handle()`, `inspect_remote_zip()`, `extract_remote_zip_entries()`.
- `src/ui/main_view.rs`: `Inspect ZIP…` in the row context menu; modal with per-entry checkboxes,
  sizes, `Select all` / `None`, wheel scrolling, `Esc`/backdrop dismissal, `Extract N`, and a
  result/error line. Card size clamps to the viewport.
- Tests: 5 unit tests in `remote_zip`, 2 in `main_view`, and `tests/remote_zip_ranges.rs`
  (in-process HTTP range server) all pass. UI run against that server extracted both files to
  `Downloads\sample` with correct contents; test state and files were removed afterwards.

### B. UI polish — partial

- **P3-3 (icons):** Mini-View opacity/expand/hide and the row delete/dismiss controls now render
  embedded 14 px SVGs (`resources/icons/`, `src/ui/assets.rs`) instead of `◐ ↗ ×` glyphs;
  `Application::with_assets(...)` wires the source into both app modes.
  Tooltips/accessible names are still impossible on gpui 0.2.2 (no accessibility layer) — same
  limitation as P1-4.
- **P2-3 (row density):** unchanged; needs the product decision (66 px cards vs 32–36 px
  single-line rows).
- **Visual matrix:** only OLED dark at 125 % DPI was re-checked tonight; light themes and other
  scale factors remain open.

### C. TLS fingerprinting — partial

- `describe_status()` (`src/core/http.rs`, used by the probe and ranged attempts) turns
  `cf-mitigated: challenge` and Cloudflare `403/429/503` into an actionable browser-fallback hint.
- Real TLS impersonation (`wreq`/`rquest`) would replace the pinned `reqwest 0.12` +
  `rustls-tls` stack (AGENTS invariant) and still needs an explicit decision; not done.

## 12. Fluent redesign (2026-11-28, overrides "No redesign" in §Settled decisions)

The user asked for a more modern look and approved a redesign from a clickable mockup
(claude.ai artifact "LeanGet Redesign": main window, Settings › Appearance, Mini view).
Landed on `main`, all pushed:

| Commit | Content |
|---|---|
| `0dbc3ae` | Stage 1: settings cards no longer shrink/clip (`flex_shrink_0`); `ThemeMode::Dark` (Graphite tonal surfaces `#0E1014/#161920/#1E222B/#262B36`), OLED stays pure black, System-dark → Graphite; `hairline` token + `theme::metrics` (radius 4/6/8/10, text 12/13/14/20); `segmented_group`/`segment`/`preset_tile` widgets |
| `a20bddc` | Stage 2: `use_windows_accent` (HKCU `DWM\AccentColor`, 1 s cache), `main_backdrop` Solid/Mica/Acrylic (Mica = DWM backdrop + `DwmExtendFrameIntoClientArea`, Acrylic = GPUI `Blurred`), `density` Comfortable/Compact; custom/Windows accents lifted to 3:1 on `bg` |
| `c1651b0` | Stage 3: settings category sidebar (`NAV_SECTIONS`, `nav_section_for`), status bar ghost buttons with SVG icons (`resources/icons/{power,focus,gauge,pip,sliders}.svg`) |
| `1f68cf1` | Fix: settings scroll column `min_w_0` (cards overflowed right of the sidebar) |
| `a054ca1` | Segmented download filters; `row_button`/`row_icon_button` are ghost buttons |

Verified: clippy 0 warnings, `cargo test` 167 + 6 + 1 green, release build + smoke. UI checked in
the running release build: OLED dark (settings, sidebar, status icons, filters, row buttons),
Light + Mica (blue-grey tint vs. white Solid) + Compact rows, Windows accent (red) follows the OS.

Open / next:
- `Paste from clipboard` (empty state) became a ghost button and reads weakly — give it emphasis.
- `Clear completed` still has its own bordered style.
- Delete-armed `Confirm delete` not re-checked with ghost buttons.
- Not checked: other DPI, long German labels, sidebar keyboard flow, Comfortable vs. Compact
  side by side, Mica on Windows 10 (no-op expected).
- Mockup ideas not built: title bar with integrated URL field, file-type tiles in rows, mini-view
  progress ring.
- Test leftover: `rust-logo-blk.svg` (2 KB) in `%USERPROFILE%\Downloads` and its list entry.



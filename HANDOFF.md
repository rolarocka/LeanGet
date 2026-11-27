# Handoff: Design-Baseline Compliance & Startup Fixes

_Date: 2026-11-27 · Branch: `main` · HEAD: `e1db207` · Working tree: clean (only untracked `.token-optimizer/`)_

## 1. Goal & Phase

Close the findings from the read-only Windows design audit against the global
`C:\Users\Admin\.config\opencode\DESIGN.md` (no local `DESIGN.md`; sections 0, 1, 3, 5).
The first implementation phase is finished and pushed: contrast tokens, typography,
keyboard focus for main controls, settings hardening, DPI clamping, startup/pipe fixes,
and the hex-field Enter crash fix.

## 2. Verified State

- `cargo clippy --all-targets -- -D warnings`: **0 warnings**.
- `cargo test`: **150 lib tests + 6 `leanget-host` tests passed, 0 failed**.
- `cargo build --release` and `--smoke-exit-ms 1500`: **exit 0, stderr empty**.
- Visual evidence (real window, Dark, 125 %): main list, Settings, Tab focus ring,
  Enter activation, Esc speed-menu close, `#FF0000` + Enter applies without a crash.
- Startup: stale IPC discovery file reclaimed in **429–474 ms** (was **3047 ms**);
  opening the window from Tray (ShowMain) takes ~363 ms.
- Release artifact: `C:\Users\Admin\Downloads\LeanGet-v0.1.0-win64.exe`
  (8.99 MB, SHA-256 `E3B09F665FD9F2C43C0DA7505A0F841DED23FD227A76C76BE7A94DA0F7B64B94`).
  Unsigned → SmartScreen may warn.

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

1. **Settings chips into the focus model (P1 remainder).** Presets, Theme, accent swatches,
   Contrast, Mini Backdrop, toggles, steppers, Close behavior, browser intake, extension
   buttons, schedule, site rules, updates. Add handles + `track_focus` + visible ring +
   Enter/Space. `SettingsView` currently exposes only Back and the inputs.
2. **Right-click context menu on download rows (P2-10).** No GPUI context-menu primitive in
   0.2.2; build an anchored overlay with Open/Reveal/Copy hash/Pause/Remove and Esc.
3. **Row density decision (P2-3).** Keep ~66 px cards, or implement 32–36 px single-line
   rows with an overflow action menu; adjust `uniform_list` accordingly.
4. **Vector icon set (P3-3).** Replace glyphs (`× ↓ ✓ ✗ ◐ ↗ ▶︎ −`) with 16 px SVGs and add
   tooltips/accessible names for the MiniView icon-only buttons.
5. **Screenreader/UIA (P1-4).** Decide: document the gpui 0.2.2 limitation or plan an
   AccessKit/GPUI upgrade (breaks the pinned stack).
6. **Visual matrix.** Light theme, 100 / 150 / 200 % DPI, empty/error/hover/pressed states,
   long German labels; capture screenshots. The current evidence is Dark @125 % only.
7. **Optional polish.** Toolbar height decision, footer density, hover transition (80 ms).
8. **Packaging.** Re-run the Inno Setup build if an installer is needed; the extension and
   `leanget-host.exe` are unchanged.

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

Start with **item 1 (Settings chips keyboard)** and verify with the same UI harness used
today: launch the debug build, Tab through Settings, screenshot the focus ring, and press
Enter on a preset/theme chip. Then take the context-menu work (item 2).

## 8. Planned: Browser-extension onboarding

User request (2026-11-27): add a browser-extension section to Settings with per-browser
buttons. Clicking a button should open the browser and offer to install the LeanGet
extension without the Chrome Web Store, so the user only has to accept.

Feasibility notes:

- Chrome/Edge on Windows block off-store extension installs; a desktop app cannot inject an
  extension into an existing browser profile. "Load unpacked" still needs Developer mode and
  a folder selection.
- Reliable paths:
  1. **Guided unpacked install**: buttons open `chrome://extensions` and the extension folder,
     a three-step wizard, a pinned manifest `"key"` for a stable ID, and automatic native-host
     registration. Only "Load unpacked" remains manual.
  2. **Web Store / Edge Add-ons**: true one-click install and updates (account + review).
  3. **`--load-extension`**: launch a dedicated LeanGet Chrome profile/shortcut with the
     extension preloaded. Works, but does not touch the user's normal profile and Chrome shows
     its command-line-flag warning.
  4. **Enterprise policy**: managed devices only.
- Confirm which flow the user saw before promising silent installation.

Planned UI (Settings → "Browser Extension"):

- Chrome / Brave / Edge rows with registration status.
- Buttons: "Open extensions page", "Open extension folder", "Register native host",
  "Copy extension ID".
- Onboarding wizard with a native-messaging success check.
- Prerequisite: pin the extension ID in `extension/manifest.json` (`key`) and default it in
  `Config`; register the host automatically on first run.


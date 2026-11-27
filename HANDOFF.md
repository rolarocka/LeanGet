# Handoff: Design-Baseline Compliance & Startup Fixes

_Date: 2026-11-27 · Branch: `main` · Base: `c73c788` · Working tree: clean after this commit_

## 1. Goal & Phase

Close the findings from the read-only Windows design audit against the global
`C:\Users\Admin\.config\opencode\DESIGN.md` (no local `DESIGN.md`; sections 0, 1, 3, 5).
Contrast tokens, typography, keyboard focus for main controls, settings hardening, DPI
clamping, startup/pipe fixes, and the hex-field Enter crash fix are finished and pushed.
Settings keyboard focus (item 1) is implemented and verified locally, not committed yet.

## 2. Verified State

- `cargo clippy --all-targets -- -D warnings`: **0 warnings**.
- `cargo test`: **150 lib tests + 6 `leanget-host` tests passed, 0 failed**.
- `cargo build --release` and `--smoke-exit-ms 1500`: **exit 0, stderr empty**.
- Visual evidence (real window, 125 %): main list, Settings, Tab focus ring,
  Enter activation, Esc speed-menu close, `#FF0000` + Enter applies without a crash.
- Settings keyboard pass (Dark and Light, 968×697 debug window): Tab reaches Back → Browse →
  speed chips → steppers → presets → Theme → accents → toggles; Enter switched the theme,
  Space activated a speed preset; Shift+Tab wraps to "Check for updates" and the panel scrolls
  to the Updates card. Mouse-wheel scrolling verified after the `track_scroll` fix.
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

1. ~~**Settings chips into the focus model (P1 remainder).**~~ **Done** in
   `src/ui/settings_view.rs`: every chip/stepper is a Tab stop with a visible ring and
   Enter/Space activation, plus wheel scrolling and focus reveal. Commit is still pending.
2. **Right-click context menu on download rows (P2-10).** No GPUI context-menu primitive in
   0.2.2; build an anchored overlay with Open/Reveal/Copy hash/Pause/Remove and Esc.
3. **Row density decision (P2-3).** Keep ~66 px cards, or implement 32–36 px single-line
   rows with an overflow action menu; adjust `uniform_list` accordingly.
4. **Vector icon set (P3-3).** Replace glyphs (`× ↓ ✓ ✗ ◐ ↗ ▶︎ −`) with 16 px SVGs and add
   tooltips/accessible names for the MiniView icon-only buttons.
5. **Screenreader/UIA (P1-4).** Decide: document the gpui 0.2.2 limitation or plan an
   AccessKit/GPUI upgrade (breaks the pinned stack).
6. **Visual matrix.** Light theme, 100 / 150 / 200 % DPI, empty/error/hover/pressed states,
   long German labels; capture screenshots. Settings was checked in Dark and Light at 125 %.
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

Settings keyboard focus is done and verified; commit it, then take the context-menu work
(item 2). Known gap: focus reveal only runs on Tab/Shift-Tab (the gpui 0.2.2 API has no
"scroll focused into view"), and focus is not moved by clicking a chip — clicking works as
before, but the ring only appears for keyboard focus. Mouse-wheel scrolling in Settings now
works via the manual handler; the same missing `track_scroll` may affect other
`overflow_y_scroll` areas (none currently found outside Settings).

## 8. Planned: Browser-extension onboarding

User request (2026-11-27): add a browser-extension section to Settings with per-browser
buttons. Clicking a button should open the browser and offer to install the LeanGet
extension without the Chrome Web Store, so the user only has to accept.

Verified reference pattern (source-reviewed 2026-11-27). A comparable open-source
download manager does **not** install off-store silently either; it uses three pieces:

1. **Pinned extension ID.** `extension/manifest.json` contains a `"key"`; the app hard-codes
   the derived ID and keeps the key when publishing to the Web Store, so the ID never changes.
2. **Auto-registered native host.** The app writes the host manifest and the HKCU
   `NativeMessagingHosts` entry for Chrome/Edge/Brave on **every launch** (self-healing if the
   app moves). No ID copy/paste for the user.
3. **Store-gated offer.** `STORE_PUBLISHED: bool` is `false` until the Web Store listing is
   live. Once true, `offer_extension` writes
   `HKCU\Software\<Browser>\Extensions\<id>` with
   `update_url = https://clients2.google.com/service/update2/crx`. On the next browser start the
   browser shows its own **"New extension added" → Enable** prompt. That prompt is the
   "user only accepts" flow; it only works for a Web Store extension. Before publication,
   the app opens `chrome://extensions` and the bundled extension folder and guides the four
   unpacked steps. No browser lets an app install an extension silently.

Planned LeanGet port:

- Add a `"key"` to `extension/manifest.json`, use the stable ID as `Config`'s default, and
  register the native host automatically on launch (keep the manual button as repair).
- Settings → **Browser** section: Chrome / Edge / Brave cards with installed/connected state;
  buttons "Add the extension", "Open extension folder", "Open extensions page", "Register
  native host"; last-seen timestamp from a native-messaging ping.
- **Before the store**: "Add the extension" launches the browser at `chrome://extensions`
  (via the browser exe, internal pages are not accepted as links) and opens the bundled
  extension folder; show the four steps.
- **After publishing** (Chrome Web Store, Edge/Brave share it): flip a `STORE_PUBLISHED`
  constant and write the external-extension registry key, so the browser offers the
  extension on next start. Keep the pinned key in the store upload so the ID stays stable.
- Firefox: direct addons.mozilla.org link once an AMO listing exists.
- Bundle `extension/` next to `leanget.exe` (portable ZIP/installer already do this) and
  refresh it on updates.
- Do not promise silent installation; the browser's own confirmation stays mandatory.



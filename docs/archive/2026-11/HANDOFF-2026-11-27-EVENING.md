# Handoff — Runtime ZIP Picker, Icons, Anti-Bot Hints (2026-11-27, evening)

> **Historical snapshot.** Written during an earlier session and not updated since. For the current
> state, release process and known traps read [docs/RUNBOOK.md](../../RUNBOOK.md) first.
> Since then: releases `v0.1.0` and `v0.1.1` (security fixes, RUNBOOK section 11; [CHANGELOG.md](../../../CHANGELOG.md)).

## Goal & phase

LeanGet (Rust + GPUI 0.2.2, Windows 11). This session finished the pending
`refactor/large-files` verification, merged it to `main`, and implemented the first Section 9
slice: the Remote-ZIP picker with selective ranged extraction, embedded SVG icons for the
Mini-View/row controls, and actionable anti-bot status hints. The next phase is spelled out in
[`PLAN.md`](PLAN.md) (start with Phase 1.2 + 1.3).

## Repo state

- Root: the repository root
- `main` @ `51e6492` (everything merged, no other branches).
- This work: commits `30f2e60` (feature + docs), `12c74ae` and `51e6492` (handoff pins), merged
  fast-forward into `main`.
- Working tree clean after the commit; `target\release\leanget.exe` is current (see below).

## Delivered

| Area | Files |
|---|---|
| Remote-ZIP metadata + selective extraction (ZIP64 offsets, stored/deflate, caps, sanitized paths, atomic writes) | `src/core/remote_zip.rs` |
| Engine wrappers + runtime handle | `src/core/engine.rs` |
| Picker modal (`Inspect ZIP…` context menu, checkboxes, select all/none, wheel scroll, `Esc`/backdrop, `Extract N`, result/error line) | `src/ui/main_view.rs` |
| Embedded SVG icons (`Application::with_assets`, 14 px, theme-tinted) | `src/ui/assets.rs`, `resources/icons/*.svg`, `src/ui/mod.rs`, `src/main.rs` |
| Mini-View + row icon buttons | `src/ui/mini_view.rs`, `src/ui/main_view.rs` |
| Cloudflare/anti-bot status hints | `src/core/http.rs`, `src/core/ranged.rs` |
| E2E test against a local HTTP range server | `tests/remote_zip_ranges.rs` |
| Docs | `CHANGELOG.md`, `INDEX.md`, `HANDOFF.md` (§11), `PLAN.md` |

## Verified decisions

- Selective extraction fetches exactly two ranges per entry: the 30-byte Local Header, then
  `compressed_size` payload bytes. The Central Directory is authoritative (data descriptor/bit 3
  safe).
- Entry metadata now carries `method`, `local_header_offset`, `flags`; ZIP64 fields are resolved in
  the documented order (uncompressed, compressed, offset, disk).
- Reject encrypted (`flags & 1`), unsupported compression, and entries above
  `MAX_SELECTIVE_ENTRY_BYTES` (512 MiB); size mismatches after inflate fail the entry.
- Targets go through `safe_archive_target` (component-wise `sanitize_windows_filename`) and
  `write_atomic`; the extraction root is `<download_dir>/<archive-stem>`.
- The picker runs on the engine's Tokio runtime (`DownloadEngine::runtime_handle`) via
  `background_executor().spawn(...).block_on(...)`, matching the update-check pattern.
- GPUI 0.2.2 has no tooltip/aria API and no accessibility layer; icon-only buttons rely on the
  documented keyboard path (Phase 6 in `PLAN.md`).
- The modal is a child of the main root, so it covers the content but not the custom title bar.
  Accepted for now; a full-window overlay would need a separate root layer.
- `cf-mitigated: challenge` and Cloudflare `403/429/503` return an actionable "download it in the
  browser" message instead of a bare status.

## Checks (this session)

```text
cargo clippy --all-targets -- -D warnings                     PASS (exit 0)
cargo test                                                    PASS (161 lib + 6 host + 1 integration)
cargo build --release                                         PASS
.\target\release\leanget.exe --smoke-exit-ms 1500             PASS (process exits)
node --check extension\background.js|content.js|popup.js      PASS
node extension\batch.test.js                                  PASS (200 items -> 3 messages)
git diff --check                                              PASS
```

UI evidence (not committed, `%TEMP%`): `leanget-zip-main.png`, `leanget-zip-menu.png`,
`leanget-zip-modal.png`, `leanget-zip-extracted.png`, `leanget-mini-expanded.png`,
`leanget-mini-icons.png`, `leanget-ui-settings*.png`.

Live picker run against a local range server: `sample.zip` (277 B) inspected as 2 entries,
`Extract 2` wrote `Downloads\sample\docs\readme.txt` (25 B) and `Downloads\sample\bin\tool.bin`
(4 KiB) with correct contents. Test state (`state.toml`) was restored and the test files/server
removed afterwards.

## Open gaps / decisions

1. **Streaming + cancel** for extraction (Vec buffering today; 512 MiB cap) — `PLAN.md` 1.2/1.3.
2. **Keyboard model** for the picker modal (mouse-only today) — `PLAN.md` 1.1.
3. **P2-3 row density**: still 66 px cards; compact mode needs an owner decision — `PLAN.md` 2.
4. **Icon completion**: Settings `−/+`, ZIP row `✓/·`, site-rule `×` remain glyphs — `PLAN.md` 3.
5. **Visual matrix**: only OLED Dark at 125 % verified; light themes/DPI open — `PLAN.md` 4.
6. **TLS fingerprinting**: only hint-level; a second TLS stack breaks the pinned `reqwest 0.12`
   invariant — decision gate in `PLAN.md` 5.
7. **Accessibility/UIA**: impossible on gpui 0.2.2 without an upgrade/fork — document, no claims.
8. LeanFiles evening plan lives in a private Google Doc (401 without the owner's browser session);
   unrelated to this repo, not started.

## Gotchas

- `start_minimized_to_tray = true` in the shipped config: open the window with the IPC
  `{"cmd":"show_main"}` command, not by waiting for a visible window.
- The first `show_main` can race startup; send it again ~3 s after the process starts.
- Do not launch the GUI with `Start-Process -WindowStyle Hidden` — the first window inherits the
  hidden state and stays invisible.
- UI checks write real downloads/state. Back up `%APPDATA%\LeanGet\state.toml`, restore it after the
  run, and delete the test files.
- Release builds fail with `os error 5` if `leanget.exe` is running; close it first.
- `PrintWindow` captures the DPI-scaled pixels (window rect ≠ logical size); call
  `SetProcessDpiAwarenessContext(-4)` before measuring/capturing.
- Force-killed test instances can linger as a ghost entry in `Get-Process`; `taskkill /F` reports
  "no instance" and the entry disappears on the next query.

## Next step

1. Read `PLAN.md`; implement Phase 1.2 (streaming writer) and 1.3 (progress/cancel) with tests.
2. Keep the gates green after every phase and refresh `HANDOFF.md` §11/this file.

```pwsh
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
.\target\release\leanget.exe --smoke-exit-ms 1500
```

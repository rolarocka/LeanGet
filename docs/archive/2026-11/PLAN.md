# LeanGet — Detailed Plan after the Section 9 Slice (2026-11-27)

> **Historical snapshot.** Written during an earlier session and not updated since. For the current
> state, release process and known traps read [docs/RUNBOOK.md](../../RUNBOOK.md) first.
> Since then: releases `v0.1.0` and `v0.1.1` (security fixes, RUNBOOK section 11; [CHANGELOG.md](../../../CHANGELOG.md)).

Baseline: `main` @ `51e6492` (Section 9 slice merged, single-branch workflow).
Gates at baseline: `cargo clippy --all-targets -- -D warnings` 0 warnings,
`cargo test` 161 lib + 6 host + 1 integration, `cargo build --release`, smoke exit.

Stack invariants that every phase must respect (see `AGENTS.md` §5):

- `gpui 0.2.2` with `default-features = false, features = ["font-kit"]` (no `windows-manifest`).
- `reqwest 0.12` with `rustls-tls, stream, gzip` (no `0.13`, no second TLS stack without a decision).
- No `unwrap()`/`expect()` outside tests; `unsafe` only in `src/io/` with `// SAFETY:`.
- Config/state/meta writes via `src/io/atomic_fs::write_atomic`.
- Filenames through `src/core/filename.rs`; archive paths through `safe_archive_target`.
- `uniform_list` rows require a uniform height; GPUI 0.2.2 needs explicit scroll handlers.

---

## Phase 1 — Harden the Remote-ZIP picker (P1, ~1–2 sessions)

### 1.1 Keyboard model for the picker modal
Why: the modal is mouse-only today; Settings and the main toolbar are keyboard-complete.

Files: `src/ui/main_view.rs` (`ZipPreviewState`, `render`), `src/ui/mod.rs`.

Steps:
1. Add `row_focus: Vec<FocusHandle>` to `ZipPreviewState`; create one handle per entry when the
   inspection result arrives (`cx.focus_handle()` inside the update closure is not possible — use
   `cx.new`-free handles created via `Context::focus_handle` on first render, keyed by index).
2. Bind `Tab` / `Shift+Tab` already exist (`FocusNext`/`FocusPrev`); ensure the modal root has
   `.key_context("LeanGetZip")` and add bindings if the default context swallows them.
3. `Enter`/`Space` on a focused row toggles it (`is_activation_key`); `Esc` closes (exists).
4. Focus the first selectable row when inspection completes; return focus to the row's delete/…
   button when the modal closes (store the previous `FocusHandle`).
5. Ring colour: `theme.text_primary` on the focused row, `theme.accent` when also selected.

Acceptance:
- `Tab` cycles only inside the modal while it is open; `Shift+Tab` wraps.
- Toggling with keyboard produces the same extraction set as clicking.
- `Esc` and backdrop click both close and restore main-view focus.

Tests: pure selection helper already exists; add a `zip_preview_focus_order` test only if focus
logic is extracted into a helper. Manual check with `PrintWindow` screenshots.

### 1.2 Stream compressed entries instead of buffering
Why: `fetch_entry_compressed` currently collects the whole entry into a `Vec<u8>`; the 512 MiB
cap still allows a large allocation.

Files: `src/core/remote_zip.rs`, `src/core/engine.rs`.

Steps:
1. Add `pub async fn fetch_entry_to_writer<W: std::io::Write>(client, url, headers, entry,
   writer, limits: ExtractLimits) -> Result<u64, RemoteZipError>` that:
   - fetches the 30-byte Local Header range first (unchanged),
   - streams `resp.bytes_stream()` through `futures_util::StreamExt` into a `flate2` decoder
     (`DeflateDecoder` wrapped in `std::io::Write` via `write::DeflateDecoder` for method 8,
     pass-through for method 0),
   - enforces `limits.max_file_bytes` and `cd_size` accounting from `archive.rs`,
   - aborts on cancel (see 1.3).
2. Keep `fetch_entry_compressed` for tests/back-compat or delete it once nothing calls it.
3. `extract_entry` writes to `<target>.leanget.part` then renames via `atomic_fs::rename_with_retry`.
4. Keep `crc32fast`? Only if Phase 1.6 is approved; otherwise no new dependency.

Acceptance:
- Peak RSS while extracting a 200 MiB deflated entry stays under ~32 MiB (measure with
  `Get-Process` during a local-server run).
- Same output bytes as the buffered path (compare hashes in the integration test).

### 1.3 Progress + cancel
Files: `src/core/remote_zip.rs`, `src/core/engine.rs`, `src/ui/main_view.rs`.

Steps:
1. `RemoteZipProgress { done: usize, total: usize, current: String, bytes: u64 }` published via a
   `std::sync::mpsc`/`watch` channel from `extract_entries` (new optional callback parameter).
2. Engine method takes `cancel: Arc<AtomicBool>`; the loop checks it between entries and inside
   the streaming writer every 64 KiB.
3. UI shows `Extracting 2/5 · docs/readme.txt` and turns the button into `Cancel`; cancel sets the
   flag, keeps already written files, and shows "Cancelled after N files".
4. Partial `.leanget.part` files are removed on cancel/error (best effort; log on failure).

Acceptance: cancel mid-entry leaves no target file and no `.part`; UI returns to idle state.

### 1.4 Destination, collisions, reveal
Files: `src/core/remote_zip.rs`, `src/ui/main_view.rs`.

Steps:
1. Use `deduplicate_path_avoiding` per entry against already written paths in this run, plus the
   filesystem check, so two entries that sanitize to the same name do not overwrite each other.
2. After a successful extraction add `Open folder` (calls `win32_shell::open_folder_in_explorer`)
   next to the status line; keep `Close`.
3. Optional (decision): honour `organize_by_file_type` for the archive subfolder.

Acceptance: extracting the same archive twice yields `name (1).txt`-style files; `Open folder`
opens the extraction root.

### 1.5 ZIP edge cases
Files: `src/core/remote_zip.rs` (+ tests).

Add tests for:
- stored zero-byte entry (compressed_size 0, uncompressed 0),
- ZIP64 local-header offset in the 0x0001 extra field,
- general-purpose bit 3 (data descriptor) — compressed size from the Central Directory is used,
  the local header size fields may be zero,
- UTF-8 flag (bit 11) names with non-ASCII characters,
- duplicate names in one archive,
- entry count guard (e.g. 50 000) before building UI rows.

Acceptance: all new tests pass; no archive from the fixtures can escape `dest_root`.

---

## Phase 2 — P2-3 Row density (decision + implementation, ~1–2 sessions)

Decision required (owner): keep the ~66 px two-line cards, or add a compact 34 px single-line
mode. Recommendation: **opt-in compact mode** (`compact_rows: bool`, default `false`) so the
current identity stays the default.

Files: `src/config.rs`, `src/ui/settings_view/cards/appearance.rs` (or `behavior.rs`),
`src/ui/main_view.rs`, `src/ui/mod.rs` (row height constant).

Steps:
1. Add `compact_rows` to `Config` + normalization + Settings toggle chip (keyboard reachable via
   `focusable_chip`).
2. `MainView::row_height_px()` returns `66.0`/`34.0`; `render_download_row` branches to a
   single-line layout (name, status dot, speed, progress bar) and moves secondary actions into
   the existing `RowContextMenu`.
3. `uniform_list` uses the same height every frame; no per-row padding differences (the current
   `pb_2` wrapper must move into the constant).
4. Context menu keeps `Inspect ZIP…` only for `.zip` URLs in both layouts.

Acceptance: switching the setting re-renders within one frame; no clipped text at 125 % DPI;
keyboard focus handles keep working; 20 Hz snapshot updates do not change row height.

Tests: `row_height_for_config` unit test; manual screenshot at both densities.

---

## Phase 3 — P3-3 Icon completion (~1 session)

Remaining glyphs (locations as of this commit):
- `src/ui/main_view.rs`: `✓`/`·` in the ZIP rows, `×` in `dup-dismiss`/`zip-close` labels,
  `−`/`+` are in Settings.
- `src/ui/settings_view/widgets.rs`: `✓` in `action_chip`.
- `src/ui/settings_view/cards/extension.rs`: `✓`/`–` status line (text, keep).
- `src/ui/settings_view/cards/site_rules.rs`: `×` remove button.
- `src/ui/settings_view.rs`: `−` stepper (add `plus.svg`/`minus.svg` and use both).

Steps:
1. Add `check.svg`, `cross.svg` (alias of close), `minus.svg`, `plus.svg` under `resources/icons/`
   and register them in `src/ui/assets.rs`.
2. Replace the `×`/`−`/`+` buttons with `icon()` children; keep text labels where the glyph is
   part of a sentence.
3. Accessibility: gpui 0.2.2 has no tooltip/aria API (verified: no `tooltip` in the crate). Use
   the existing `on_hover` to show an inline status text in the row/footer for icon-only buttons,
   or accept the documented limitation (Phase 6).

Acceptance: no missing-glyph boxes at 100/125/150/200 %; icon tint matches `text_primary`/
`danger`; focus rings unchanged.

---

## Phase 4 — Visual matrix (~1 session, partly manual)

Files: new `scripts/capture-ui.ps1` (PrintWindow harness), `docs/visual/2026-11/` (outputs).

Steps:
1. Script: `param($Exe, $OutDir, $Theme, $Mode)`; start the exe with a portable data dir
   (`portable.flag` + `data/config.toml`), IPC `show_main`/`show_mini`, `PrintWindow`, save
   `<theme>-<dpi>-<state>.png`.
2. Matrix: themes `oled_dark`, `graphite_dark`, `soft_paper`, `daylight_sky` × DPI 100/125/150/200
   (system display setting; document the manual switch) × states empty / active / paused / failed /
   completed / hover / context menu / ZIP modal / settings top+bottom / long German labels.
3. Review for contrast (WCAG AA on text), clipped labels, and 1 px alignment; log findings in
   `docs/visual/2026-11/FINDINGS.md` with file references.

Acceptance: 96 captures (or a documented reduced matrix) reviewed; every finding has a ticket-like
entry and a decision (fix vs accept).

---

## Phase 5 — TLS fingerprinting (decision gate, no code yet)

Context: `describe_status` now explains Cloudflare challenges. Real impersonation needs a second
client stack, which conflicts with `AGENTS.md` §5 (`reqwest 0.12` + `rustls-tls`).

Options:
- **A. Stay** on reqwest + keep the actionable hint (current state).
- **B. Add `wreq`/`rquest`** behind `TlsProfile` with per-site `tls_profile` in `SiteRule`.

If B is chosen:
1. New `src/core/tls.rs`: `trait DownloadClient { fn get(&self, url, headers) -> … }` with two
   implementations (`ReqwestClient`, `ImpersonatingClient`), selected by `SiteRule.tls_profile`.
2. Config: `tls_profile = "auto" | "chrome" | "firefox" | "edge" | "raw"` on `SiteRule` +
   global default; normalize/round-trip tests.
3. Preserve `If-Range`, proxy, streaming, per-host backoff, header redaction.
4. Dependency/build impact check (BoringSSL/CMake/NASM on Windows CI, binary size, license) before
   merging; update `THIRD_PARTY_NOTICES.md`.
5. Tests: header preservation, `If-Range` resume, fallback chain (`chrome` → `raw`) against the
   local server.

Acceptance: only after an explicit owner decision; otherwise the plan stays at option A.

---

## Phase 6 — Accessibility / UIA decision (P1-4)

gpui 0.2.2 exposes no AccessKit/IAccessible2 layer (verified earlier), so screen-reader support is
impossible without upgrading or patching gpui.

Steps:
1. Document the limitation in `README.md` (Accessibility section) and `HANDOFF.md`.
2. Keep the keyboard coverage (Settings chips, toolbar, rows, modal) as the supported path.
3. Optional spike (time-boxed 2 h): check whether a newer GPUI release can be adopted without the
   `windows-manifest` collision; do not start without approval.

Acceptance: documentation merged; no false accessibility claims.

---

## Phase 7 — Gates & release (every phase)

```pwsh
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
.\target\release\leanget.exe --smoke-exit-ms 1500
node --check extension\background.js
node --check extension\content.js
node --check extension\popup.js
node extension\batch.test.js
git diff --check
```

Definition of done per phase: gates green, CHANGELOG + INDEX updated, HANDOFF refreshed, new tests
cover the change, no `unwrap()` added on OS/IO paths.

---

## Suggested order

1. Phase 1.2 + 1.3 (streaming + cancel) — biggest correctness win.
2. Phase 1.1 (keyboard) — accessibility parity with Settings.
3. Phase 1.4 + 1.5 — polish and hardening.
4. Phase 2 (needs the density decision before coding).
5. Phase 3 + 4 — polish and evidence.
6. Phase 5/6 — decision-gated; document first, code only after approval.

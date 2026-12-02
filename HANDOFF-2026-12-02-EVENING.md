# Handoff 2026-12-02 — post-processing safety pass, 0.1.4 assets built (unpublished)

## Goal & Phase

LeanGet (native Windows download manager, Rust + GPUI 0.2.2 + MV3 extension). The afternoon's
external-review fixes were already on `main` at `cd36053` and working; this session closed the two
post-processing limits from `docs/RUNBOOK.md` section 18, rebuilt the 0.1.4 assets locally, and left
the release **unpublished** on purpose.

## Start Here (next session)

1. Read `docs/RUNBOOK.md` sections 18–20 (known limits, housekeeping, this pass).
2. Nothing is half-finished. The working tree is clean; `main` equals `origin/main`.
3. The next real task is the release the owner wants to time themselves: tag `v0.1.4`, upload the
   assets from `%TEMP%\leanget-release-assets\assets`, then run the in-app update once.

## Repo State

- Branch `main`, no tag for 0.1.4, no GitHub release (last published: `v0.1.3`).
- `Cargo.toml` is `0.1.4`; `CHANGELOG.md` still uses `[Unreleased]`.
- Removed the stale `lg-feedtest` worktree registration (`git worktree prune`); archive handoff
  moved to `docs/archive/2026-12/HANDOFF-2026-12-02.md`.

## What Landed

| Area | Change |
|---|---|
| `src/core/archive.rs` | Extraction writes into `<destination>.leanget-extracting` and is renamed to its unique final folder only when every entry is written. A leftover staging folder is ours: the next attempt deletes it and extracts cleanly, and a failed extraction removes it. |
| `src/core/model.rs`, `engine.rs` | `EngineSnapshot::running_tasks` counts the live task registry, not rows. |
| `src/main.rs`, `ui/main_view.rs` | Sleep inhibitor, completion balloon and queued sleep/shutdown use `running_tasks`, so removing a `Finalizing` row can no longer make the app look idle mid-write. Quit logs a line when work outlives `QUIT_GRACE`. |
| Tests | `a_leftover_staging_folder_is_replaced_by_a_clean_extraction`, `a_failed_extraction_leaves_neither_a_staging_nor_a_destination_folder`, `a_removed_finalizing_row_still_counts_as_running_work`. |

## Checks (all on this commit)

- `cargo clippy --all-targets -- -D warnings`: PASS.
- `cargo test`: PASS — 292 lib, 4 main, 8 host, 9 Remote ZIP (313 total).
- `node extension/batch.test.js`, `sender.test.js`, `protocol.test.js`: PASS.
- `git grep -nI -E '[[:blank:]]+$'`: no matches.
- `pwsh -File packaging\release-local.ps1`: PASS end to end — release build 4 m 02 s, binary and
  runtime scans clean, smoke run opened the full view and exited 0, portable ZIP + Velopack Setup
  + `SHA256SUMS.txt` written.
- `cargo fmt --check`: not run, `rustfmt` is not installed in the stable toolchain (advisory only;
  the script prints the known warning).

## Not Verified

- No live run of a killed extraction after the staging change; the staging path is covered by unit
  tests only.
- In-app update flow, batch popup partial failure in a live browser, DirectComposition fallback,
  startup error dialog, sleep/shutdown actions — unchanged from section 18, still unverified.
- The new Setup was **not** installed, so the installed copy is still the 08:48 build.

## State Outside the Repository

- Assets: `%TEMP%\leanget-release-assets\assets` — `LeanGet-v0.1.4-win64-portable.zip` (5,569,088 B),
  `LeanGet.App-win-Setup.exe` (15,313,325 B), `LeanGet.App-0.1.4-full.nupkg`, `RELEASES`,
  `releases.win.json`, `assets.win.json`, `SHA256SUMS.txt`.
- Installer copied to `Downloads\LeanGet.App-0.1.4-win-Setup.exe`,
  SHA-256 `959a41170869575322632bfae52a94290e1973d6501f57b9723c81c525e11baf`.
- Velopack logged a 404 for the absent 0.1.4 release and built without a delta package — expected.
- Installed app: `%LOCALAPPDATA%\LeanGet.App\current` from today 08:48, log clean up to 20:22.

## Known Limits

- Remote ZIP still buffers one entry's compressed and plain bytes in memory (about 1 GiB worst
  case).
- `If-Range` on mirrors that report different validators for one file yields `ArchiveChanged`.
- A quit still waits only 2 s; a longer extraction is repeated at the next start (now without a
  half-filled folder).

## Next Step

Publish when the owner says so: `git tag v0.1.4`, push the tag, create the release from the assets
in `%TEMP%\leanget-release-assets\assets` (`docs/RUNBOOK.md`, section 4), then install the Setup
from Downloads and exercise the in-app update.

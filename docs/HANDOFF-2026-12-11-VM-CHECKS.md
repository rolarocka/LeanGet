# HANDOFF 2026-12-11 — VM checks (Linux)

Base: `4ffb23c` on `main` (PC slices 1–5 done that evening: compile gate
green, `.part` TOCTOU closed). Repo synced file-by-file to the Muse Linux VM
(146/146 files, blob SHAs verified); checks and fixes below ran there.

## Checks

- Node extension tests: **5/5 PASS** (`batch`, `sender`, `protocol`,
  `eligibility`, `timeout`).
- `cargo check --target x86_64-pc-windows-gnu --all-targets`: **PASS**, no
  warnings in own code (dependency note only: `proc-macro-error2` future-incompat).
- `cargo test --target x86_64-pc-windows-gnu --no-run`: **PASS** — all 5 test
  executables compile/link; execution needs Windows.
- `cargo clippy --target x86_64-pc-windows-gnu --all-targets -- -D warnings`:
  initially FAIL with 2× `clippy::needless_bool` false positives from the VM's
  newer Clippy (green on the PC); **PASS** after the fix below.
- `cargo test --lib` native Linux: FAIL in dependency `xattr` (`ENOATTR`
  missing vs `libc 0.2.191`); Linux is not a target, no own-code finding.
- Whitespace scan: clean.

## Implemented

1. **Clippy `needless_bool` false positive** (`src/io/ipc.rs`,
   `src/bin/leanget_host.rs`): `#[allow(unreachable_code, clippy::needless_bool)]`
   with reason comment — the `cfg(test)` block below changes the result, newer
   Clippy does not see it.
2. **Total-path-length caps** (open since RUNBOOK §52, last §57):
   `safe_archive_target` in `src/core/archive.rs` now refuses targets past
   **64 components** or **1,024 UTF-16 units** of total destination path
   (including destination folder and separators). Applies to automatic
   extraction and Remote ZIP alike; both go through this function. New test
   `archive_target_total_path_and_depth_are_capped` (64/65 depth boundary,
   4×200 fits, 6×200 does not). CHANGELOG entry under `[Unreleased]`/Fixed.

Verification after the fixes: clippy, check, test-compile (Windows target)
and Node tests all PASS.

## Skipped (Windows-only / owner decisions)

- Sandbox update E2E AR-001 (owner decision: test-feed build).
- Tray/Mini visuals, DPI walk, M2 zero-VRAM (PDH counters frozen, UNVERIFIED).
- Context-menu keyboard (AR-043/044), scroll-to-focused runtime,
  UI frame costs AR-004/005 (need rendered GUI/measurement).
- Owner: go public, custody locations, Chrome/Edge store accounts, SignPath,
  PR-CI quota.

## UNVERIFIED

Windows runtime stays UNVERIFIED until the PC gate: actual run of the 434
tests, smoke/tray smoke, IPC/DACL, zero-VRAM measurement, update apply,
UI visuals. Next step on the PC: `git pull`, then the Windows test run.

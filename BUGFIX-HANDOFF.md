# Bugfix Handoff — 2026-11-26

Branch: `fix/leanget-bughunt-20261126`
Base: `8b766b5` (`main`)
Fix commit: `01f2079` — `fix: harden redirect auth, timeouts, state persistence, and finalization`

## Status

Cross-compile and **Windows runtime gates pass** (verified 2026-11-26 on Windows 11). PR review/merge pending.

Implemented: LG-01, LG-02, LG-04, LG-05, LG-06, LG-07, LG-08, LG-09, LG-10, LG-12, LG-13.
Open: LG-03 (named-pipe auth), LG-11 (power hook), LG-14–LG-17.

Changed files:
- `src/core/engine.rs`
- `src/core/log_redact.rs`
- `src/main.rs`

## Verified here

```text
cargo check --all-targets --target x86_64-pc-windows-gnu        PASS
cargo clippy --all-targets --target x86_64-pc-windows-gnu -- -D warnings
                                                                 PASS
cargo test --no-run --target x86_64-pc-windows-gnu              PASS
log_redact module tests (Linux harness)                          PASS (2/2)
git diff --check                                                 PASS
```

Not verified: interactive GUI/Win32 flows (drag snap, tray-close, re-auth/cookies, pause/cancel), which need a human session.

## Windows verification (2026-11-26)

```text
cargo clippy --all-targets -- -D warnings                    PASS
cargo test                                                   PASS (135 lib + 5 host)
cargo build --release                                        PASS
.\target\release\leanget.exe --smoke-exit-ms 1200            PASS (process exits)
node --check extension\background.js|content.js|popup.js     PASS
git diff --check                                             PASS
```

`auto_sha256_site_rule_and_duplicate_guard_work` initially failed on Windows because the
test's wait helper returned the first `Completed` snapshot. Completion is intentionally
published before SHA-256/extraction for crash safety, so that snapshot still had
`sha256_verified: None`. The test now waits for the snapshot carrying the post-processing
result; the assertion is unchanged and engine behavior was not modified.

## LG-08: Archive extraction hardening

`extract_archive_safely` now treats archive contents as untrusted:

- `ExtractLimits` caps entries (`50_000`) and extracted bytes (`16 GiB`) per archive, so a
  decompression bomb errors out instead of filling the disk. Byte accounting uses data
  actually written, not the entry header.
- Every archive path component is passed through `sanitize_windows_filename`, blocking
  device names (`CON`, `NUL`), alternate-data-stream syntax (`name:stream`), invalid
  characters and trailing dots/spaces.
- Zip entries flagged as symlinks are skipped (tar already skipped symlinks/hard links).
- Traversal (`..`, absolute paths) remains rejected by `enclosed_name`/`safe_relative_archive_path`.

Tests: `archive_entry_names_are_sanitized_below_the_destination`,
`zip_extraction_skips_links_sanitizes_names_and_enforces_limits`,
`tar_extraction_enforces_the_size_limit`.

## Next steps on Windows

```powershell
git fetch origin
git switch --track origin/fix/leanget-bughunt-20261126
# or: git pull --ff-only

cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
.\target\release\leanget.exe --smoke-exit-ms 1200
node --check extension\background.js
node --check extension\content.js
node --check extension\popup.js
git diff --check
```

If everything is green, review the diff and open/merge the PR. If anything is red, do not merge; report the failing output.

## Important

- Do not merge to `main` until the Windows gates are green.
- No secrets are included in this branch.

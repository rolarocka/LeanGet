# Bugfix Handoff — 2026-11-26

Branch: `fix/leanget-bughunt-20261126`
Base: `8b766b5` (`main`)
Fix commit: `01f2079` — `fix: harden redirect auth, timeouts, state persistence, and finalization`

## Status

Cross-compile and **Windows runtime gates pass** (verified 2026-11-26 on Windows 11). PR review/merge pending.

Implemented: LG-01, LG-02, LG-03, LG-04, LG-05, LG-06, LG-07, LG-08, LG-09, LG-10, LG-11, LG-12, LG-13.
Open: LG-14–LG-17 (original details lost; the follow-up audit findings below are fixed).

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
cargo test                                                   PASS (145 lib + 5 host)
cargo build --release                                        PASS
.\target\release\leanget.exe --smoke-exit-ms 1200            PASS (process exits)
node --check extension\background.js|content.js|popup.js     PASS
node extension\batch.test.js                                 PASS (200 items -> 3 messages <= 256 KiB)
git diff --check                                             PASS
leanget-host.exe ping over the real pipe (new DACL)          PASS ({"ok":true,"error":null})
portable.flag runtime (IPC add -> <exe>\data\state.toml)     PASS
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

## LG-03: Named-pipe authorization

Every pipe instance is now created with an explicit DACL built from the current process token's
user SID:

```text
D:P(A;;GA;;;<current-user-SID>)(A;;GA;;;SY)(A;;GA;;;BA)
```

Only the current user, SYSTEM and Administrators can open the endpoint; other local users are
rejected even when the process default DACL would be broader. `PIPE_REJECT_REMOTE_CLIENTS` and
`FILE_FLAG_FIRST_PIPE_INSTANCE` stay in place. If the descriptor cannot be built, the server logs
and falls back to the process default DACL instead of disabling IPC.

Tests: `current_user_sid_is_resolvable`, `pipe_security_descriptor_is_created` plus the existing
8 IPC round-trip/exclusivity tests (10/10 pass).

## LG-11: Power hook

`SeShutdownPrivilege` is now enabled by one shared helper used by both `sleep_system()` and
`shutdown_system()`; previously only shutdown enabled it. Test:
`shutdown_privilege_can_be_enabled`.

The after-completion sleep/shutdown countdown now lives in `SharedAppContext` and is executed by
the always-running tray monitor, so it survives closing the main window to Tray/Mini. At fire
time the live snapshot is re-checked: if a download became active or queued during the countdown,
the action is canceled instead of interrupting it. Changing or canceling the hook clears the
countdown. `PowerCountdown::remaining_secs` is unit-tested.

## Follow-up audit fixes (LG-14–LG-17 candidates)

- **Single-stream durability:** `run_single_stream_from_response` now calls `sync_data()` before
  the final rename, matching the ranged path. Without it a crash right after completion could
  publish a truncated target with no `.part`/`.meta` recovery.
- **Truthful pause progress:** pausing a non-range download sets `item.downloaded_bytes` to the
  bytes already flushed, so the paused row no longer reports 0 B. Test:
  `pausing_a_single_stream_keeps_received_progress_visible`.
- **Batch Grabber size cap:** the extension splits `add_batch` into sequential native messages
  under a 160 KiB budget (host and pipe cap at 256 KiB), instead of failing a whole grab whose
  repeated cookie headers exceeded the limit. The splitter lives in `extension/batch.js`; the
  Node test `extension/batch.test.js` proves 200 items with 2 KiB cookies become 3 messages that
  each stay under 256 KiB.
- **Config/state read failures:** sharing/lock/permission errors are retried for ~5 s before the
  file is preserved as `.corrupt`; structural failures (directory at the path) skip the retry.
  Test: `read_error_classification_retries_only_transient_errors`.
- **Rename cleanup:** when `Content-Disposition` changes the target name, stale `.part`/`.meta`
  files under the old name are deleted instead of lingering and inflating deduplication. Test:
  `content_disposition_rename_removes_stale_part_file`.
- **LG-03 hardening:** the `TOKEN_USER` buffer is read with `read_unaligned`; the token buffer is
  a byte vector, so a direct reference would have been UB by alignment.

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

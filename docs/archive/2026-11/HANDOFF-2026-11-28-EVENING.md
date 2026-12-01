# Handoff: LeanGet R2-R4 audit state (2026-11-28, evening)

Read [docs/RUNBOOK.md](../../RUNBOOK.md) first (rules, release process, traps, security review in
section 11, stability review R4 in section 12, R2-R4 audit state in section 13). The previous
release handoff is [HANDOFF-2026-11-28.md](HANDOFF-2026-11-28.md). This file records the committed
audit state and what comes next.

## State

- Branch `main`, base commit `acf6690`, code commit `4ede904` (10 source files), plus the docs
  commit that adds this handoff and RUNBOOK section 13.
- R2-01..R2-11, R3-01..R3-07 and R4 A1/A2/B1/C1 are implemented. The D1 long-body test is added.
- **Follow-up (same evening, Windows host):** the suite was run for real and two test-only defects
  were fixed in the working tree (`src/ui/zip_preview.rs`, `src/core/engine.rs` test module). No
  production code changed. Details in RUNBOOK section 13.
- This is the **audit state, not a release.** No tag, no published assets, no version bump.

## Verified gates

| Gate | Result |
|---|---|
| `cargo test` (Windows, native msvc, 3 full runs) | PASS: 230 lib + 6 host + 1 integration |
| `cargo clippy --all-targets -- -D warnings` | PASS (0 warnings) |
| `node extension/batch.test.js` | PASS |
| `node extension/sender.test.js` | PASS |
| `git grep -nI -E '[[:blank:]]+$'` | PASS (exit 1, no trailing whitespace) |
| `git diff --check` | PASS |
| `cargo build --release` + `leanget.exe --smoke-exit-ms 1200` | PASS (exit 0) |

The earlier compile-only gates (`--target x86_64-pc-windows-gnu --no-run`) still stand; they were
what the audit had. **Live UI, IPC and browser-bridge passes are still outstanding.**

## Changed files

`src/config.rs`, `src/core/engine.rs`, `src/core/http.rs`, `src/core/ranged.rs`,
`src/core/remote_zip.rs`, `src/core/task.rs`, `src/io/atomic_fs.rs`, `src/io/ipc.rs`, `src/main.rs`,
`src/ui/settings_view.rs`, `docs/RUNBOOK.md`.

## Findings closed

- **R2:** 206 `Content-Range` validation; bounded `seen_completed`; proxy startup/blocking;
  IPC discovery cleanup; Remote-ZIP total budget plus MOTW written before rename; gzip/identity on
  transfers; cross-origin `Referer`/`Cookie` handling; `*` total handling.
- **R3:** gzip 200 single-stream; SOCKS rejection; HEAD redirect method rules; probe cookie guard;
  ZIP64 sentinel; stale IPC discovery; tests for malformed 206 and changed-total responses.
- **R4:** throttled-sibling cancellation; pause/remove race; ticker `MissedTickBehavior::Delay`;
  proxy unpark; 200-item queue-storm/startup and long-body 206 tests.

## Open gaps

- A completed row is published (`execute_download` -> `sync_item_metadata`) before
  `run_download_task` increments `total_completed_count`; the UI can briefly show the row as
  completed while the stats card is one behind. Already visible during SHA-256/extraction.
- `Authorization` is not stripped on a cross-origin redirect of an already resolved URL; 307/308
  request-body semantics unimplemented (GET/HEAD only today).
- Blocking file I/O runs on the 2-worker network runtime.
- The persister can hang on exit when an `fsync` is wedged.
- Remote-ZIP has an `exists()` -> rename TOCTOU window.
- A `Completed` row whose target file was deleted is not reconciled.
- Select-all over ~10k entries is not bounded/cancellable yet.

## Next steps

1. Live UI/IPC/browser pass on Windows (the automated gates and the release smoke are green).
2. Then decide on a focused R5 for the open gaps above.

## Notes for the next agent

- The owner chats in German; code, comments, docs and commits are English.
- Do not commit, push or tag without explicit approval; approvals are scoped to the request.
- This handoff describes the audit state, not a release. Nothing here is published.

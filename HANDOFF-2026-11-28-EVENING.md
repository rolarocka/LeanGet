# Handoff: LeanGet R2-R4 audit state (2026-11-28, evening)

Read [docs/RUNBOOK.md](docs/RUNBOOK.md) first (rules, release process, traps, security review in
section 11, stability review R4 in section 12, R2-R4 audit state in section 13). The previous
release handoff is [HANDOFF-2026-11-28.md](HANDOFF-2026-11-28.md). This file records the committed
audit state and what comes next.

## State

- Branch `main`, base commit `acf6690`, code commit `4ede904` (10 source files), plus the docs
  commit that adds this handoff and RUNBOOK section 13.
- R2-01..R2-11, R3-01..R3-07 and R4 A1/A2/B1/C1 are implemented. The D1 long-body test is added.
  11 files changed in total (10 code/config + `docs/RUNBOOK.md`).
- This is the **audit state, not a release.** No tag, no published assets, no version bump.

## Verified gates

| Gate | Result |
|---|---|
| `cargo test --target x86_64-pc-windows-gnu --no-run` | PASS (compile only, 4 test binaries) |
| `cargo clippy --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | PASS (0 warnings) |
| `node extension/batch.test.js` | PASS |
| `node extension/sender.test.js` | PASS |
| `node --check` on the seven extension JS files | PASS |
| `git grep -nI -E '[[:blank:]]+$'` | PASS (exit 1, no trailing whitespace) |
| `git diff --check` | PASS |

**Windows runtime NOT RUN.** No Windows host or Wine here; the Rust tests are compile-verified
only. Live UI, IPC, browser bridge and the release smoke still need a Windows pass.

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

- `Authorization` is not stripped on a cross-origin redirect of an already resolved URL; 307/308
  request-body semantics unimplemented (GET/HEAD only today).
- Blocking file I/O runs on the 2-worker network runtime.
- The persister can hang on exit when an `fsync` is wedged.
- Remote-ZIP has an `exists()` -> rename TOCTOU window.
- A `Completed` row whose target file was deleted is not reconciled.
- Select-all over ~10k entries is not bounded/cancellable yet.

## Next steps

1. On a Windows machine: run `cargo test` (not just `--no-run`), the release smoke
   (`leanget.exe --smoke-exit-ms 1200`) and a live UI/IPC/browser pass.
2. Then decide on a focused R5 for the open gaps above.

## Notes for the next agent

- The owner chats in German; code, comments, docs and commits are English.
- Do not commit, push or tag without explicit approval; approvals are scoped to the request.
- This handoff describes the audit state, not a release. Nothing here is published.

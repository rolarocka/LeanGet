# LeanGet Engineering Baseline

_Audited: 2026-12-30_
_Baseline: `main` at `e169afc24eeec43a24d4551255fddd4ed78a5d6e` (1.1.0)_

## Scope and method

This is a repository-state audit based on the tracked GitHub tree and source files at the baseline commit. It is not a fresh local build, penetration test, or Windows runtime certification. No GitHub Actions workflow was started as part of this audit.

The audit covered repository instructions and navigation, the roadmap and runbook, build configuration, CI/release workflows, the download engine and its tests, persistence/configuration, archive and filesystem handling, IPC, browser-extension message handling, privacy documentation, and the Windows verification checklist.

## Repository shape

- 177 tracked file entries in the recursive Git tree.
- 76 files under `src/`; Rust 2024, Windows 11 x64/MSVC target.
- 26 test-related Rust/JavaScript files, including unit-test modules and integration tests.
- Browser extension: 9 `extension/*.test.js` suites.
- Packaging: 2 `packaging/*.test.js` suites.
- Main binaries: `leanget.exe` and the small `leanget-host.exe`.
- Core stack: GPUI 0.2.2, Tokio, reqwest 0.12 with rustls, Rust Windows bindings, and Velopack pinned to 1.2.161.

## Architecture at a glance

1. The Chromium Manifest V3 extension intercepts eligible downloads and supports context-menu handoff, Alt+Click bypass, and batch link collection.
2. The extension sends Native Messaging frames to `leanget-host.exe`.
3. The native host forwards versioned JSON over a per-user Windows Named Pipe to the single-instance `leanget.exe`.
4. The GPUI application owns the queue and UI; a dedicated Tokio runtime performs HTTP probing, ranged/single-stream transfers, retries, persistence, hashing, and post-processing.
5. Downloads use `.leanget.part` plus `.leanget.meta` for crash-safe resume; completion includes finalization and optional SHA-256/archive processing.

The existing architecture is cohesive and heavily documented. Nothing in this baseline suggests a rewrite or a framework replacement.

## Existing engineering controls

### Download correctness and recovery

The repository already has substantial deterministic coverage:

- HTTP tests cover malformed/inconsistent `Content-Range`, range starts/totals, redirect restrictions, cross-origin credential stripping, validator requirements, request timeouts, rate-limit parsing, and `Retry-After`.
- Ranged-transfer tests cover byte-identical multi-segment and single-stream results, pause/resume/cancel, `If-Range` mismatch handling, 429 retry behavior, truncated bodies, idle timeouts, overlong bodies, and validator mismatches.
- `tests/crash_resume.rs` exercises a mid-write process/runtime interruption and verifies byte-identical completion after resume.
- Remote ZIP has both unit and local HTTP range integration tests, including validator changes and servers that reject suffix ranges.
- Engine tests cover queue capacity, duplicate handling, cancellation/finalization, proxy failures, redaction, and post-processing recovery.

Implication: do not add a generic “more download tests” batch before mapping exact gaps. Prioritize a specific uncovered invariant and add the smallest deterministic regression test.

### Filesystem, persistence, and privacy

Existing controls include bounded state/site-rule counts, corrupt-config recovery without blindly overwriting unreadable state, DPAPI sealing for persisted URLs/referrers and credentialed proxy settings, path sanitization, symlink/reparse-point checks, atomic writes, Mark of the Web propagation, and bounded archive extraction. The code and tests contain dedicated cases for corrupt state, downgrade markers, symlinked config, path traversal, and archive boundaries.

These controls are evidence of implemented defenses, not proof that every Windows filesystem race or reparse-point scenario is closed. The Windows-specific checklist remains the authority for live verification.

### IPC and browser boundary

The design uses a per-user Named Pipe, a versioned protocol, native-host registration pinned to allowed extension IDs, sender validation in the extension, and popup-only authorization for cookie/batch requests. Content-script collection is bounded (scan/result/URL/name limits). Cookie retrieval is URL/store scoped and is not intended to persist cookies in the download queue.

On baseline `main`, the extension still requests `tabs` and broad HTTP/HTTPS host permissions. The separate Phase 1 branch removes the `tabs` permission and adds a regression test; that work is not part of this baseline commit and has not been merged to `main`.

## Verification evidence

- The GitHub CI run for baseline commit `e169afc24eeec43a24d4551255fddd4ed78a5d6e` is run `52641946773`, completed with conclusion `success`. Its verify job passed formatting, whitespace, public-repository hygiene, Clippy/unit tests, extension/packaging tests, and third-party license freshness.
- The runbook records a full local `scripts/verify.ps1` pass (19 gates) on the developer's Windows machine on 2026-12-28.
- `docs/WINDOWS-VERIFICATION.md` still marks the overall checklist **PARTIALLY VERIFIED**. Several live GUI, second-user IPC, closed-app browser handoff, tamper/apply, and crash-sweep checks remain explicitly unverified.
- This audit did not execute `cargo test`, `scripts/verify.ps1`, browser smoke tests, Windows Sandbox tests, or any Actions workflow. The CI result above is historical evidence for the baseline commit, not a test run initiated by this audit.

## Findings and follow-up

| ID | Finding | Impact | Follow-up |
|---|---|---|---|
| B0-01 | Agent instructions and runbook still said all work must go directly to `main`, with no branches. | Conflicts with the owner's current branch-first instruction and risks accidental main-branch edits. | Updated both instruction files in this baseline branch: topic branch first; no PR/merge unless explicitly requested. |
| B0-02 | `CONTRIBUTING.md` and the runbook described 9 extension + 2 packaging suites, while the CI gate pins 10 extension + 2 packaging suites. | Documentation no longer matches the CI gate. | Updated the counts to 10 extension + 2 packaging = 12 Node suites. |
| B0-03 | The roadmap proposed creating a local benchmark server, but `scripts/benchmark.ps1` already contains a local Range-capable Node HTTP server and measures startup/download throughput and CPU cost. | Rebuilding existing infrastructure would waste effort. | Reworded the roadmap task to audit and extend the existing harness only where controls are missing. |
| B0-04 | CI's push trigger is restricted to `main`; it also runs on pull requests and manual dispatch. | Topic-branch pushes do not automatically receive CI when no PR is opened. | Recorded as an operational limitation; do not broaden triggers or dispatch workflows without explicit approval. |
| B0-05 | Windows runtime verification remains partial despite strong automated coverage. | Unit/CI success cannot prove GUI, shell, DACL, browser integration, or Sandbox-only behavior. | Keep these items marked UNVERIFIED until observed in the documented disposable Windows environment. |

## Baseline decisions

- Keep the existing Rust/GPUI/Tokio architecture.
- Do not refactor or add dependencies without a concrete correctness, security, performance, or maintenance case.
- Treat the existing test corpus as the starting point; add only demonstrated missing cases.
- Use `scripts/benchmark.ps1` as the performance baseline candidate rather than creating a second benchmark server.
- Keep browser-permission changes isolated from this baseline. Review the Phase 1 branch independently before any merge decision.
- Continue to require Windows-specific evidence for Windows-only claims.

## Branch and change state

- `main` remains unchanged at `e169afc24eeec43a24d4551255fddd4ed78a5d6e`.
- Phase 0 work is on `audit/phase-0-baseline`.
- Phase 1 work remains on `audit/browser-permissions-phase-1` (8 commits ahead of `main`, 0 behind).
- No pull request was created, no merge was performed, and no GitHub Actions workflow was started.

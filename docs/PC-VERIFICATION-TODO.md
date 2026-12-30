# PC Verification TODO — Security Audit

Status: updated after Windows PC verification pass (2026-12-30; post-`d9b92ee` `Alt+Click` fix recorded).
Target branch: `audit/browser-permissions-phase-1`
Expected starting HEAD: `d9b92ee` (`docs: define 1.2.0 completion and maintenance plan`) + post-`d9b92ee` `Alt+Click` fix under `extension/`
PR: #2 — keep Draft; do not merge into `main`.

This checklist deliberately focuses on checks that cannot be established by the existing green CI run. Do not repeat the full CI suite without a code change or a concrete reason.

## 1. Live DNS-rebinding probe

- [x] Open **Actions → CI → Run workflow**.
- [x] Select branch `audit/browser-permissions-phase-1`.
- [x] Enable the `run_live_dns_rebind` input and start the workflow.
- [x] Wait for the run to finish; inspect the **live-dns-rebinding** job, not just the overall workflow status.
- [x] Record the run URL, result, and any resolver/network limitations.
- [x] If the probe fails, distinguish a confirmed unsafe connection from DNS-provider, resolver, or outbound-network failure before changing code.

Evidence (2026-12-30, dispatched on `d9b92ee` — **before** the post-`d9b92ee` `Alt+Click` fix):
- Run URL: `https://github.com/rolarocka/LeanGet/actions/runs/52833106053`
- Jobs: `audit-dependencies` = `success`, `verify` = `success`, `live-dns-rebinding` = `success`.
- `live-dns-rebinding` step `Controlled external DNS rebinding against the real resolver`: `test core::http::tests::live_external_dns_rebinding_never_reaches_loopback ... ok` (`1 passed; 0 failed; 852 filtered out; finished in 29.93s`).
- No resolver or outbound-network failure observed. Only Cargo note: `warning: future-incompat` on `proc-macro-error2 v2.0.1`.
- Important: `verify` in run `52833106053` ran on `d9b92ee`, **before** the post-`d9b92ee` `Alt+Click` fix under `extension/`.

CLI alternative (GitHub CLI, from any directory):

```powershell
gh workflow run ci.yml --ref audit/browser-permissions-phase-1 -f run_live_dns_rebind=true
gh run list --workflow ci.yml --branch audit/browser-permissions-phase-1 --limit 5
```

Use `gh run watch <run-id> --exit-status` for the dispatched run. The normal CI workflow is not a substitute: this live probe is opt-in.

## 2. Interactive browser-profile matrix

OS (`winver` screenshot): Windows 11 IoT Enterprise LTSC, Version 24H2 (Build 26100.10253).

Read-only HKCU native-host bridge check: Chrome, Edge, and Brave `NativeMessagingHosts\dev.rolarocka.leanget` entries point consistently to the installed `1.1.0` build (2026-12-28) and manifest whose `allowed_origins` matches the pinned extension ID in `extension/manifest.json` (`1.1.0`). No local user paths are recorded in this file.

Confirmed production defect found during §2 testing and fixed after `d9b92ee` (under `extension/`):
- Chromium omits `DownloadItem.tabId` (`item.tabId` is always `undefined`), so `altBypassApplies(...)` previously always returned `false` and `Alt+Click` downloads were still intercepted.
- Fix (`extension/router.js`, `extension/eligibility.js`, `extension/background.js`, plus unit tests in `extension/router.test.js`, `extension/eligibility.test.js`, `extension/badge.test.js`): keep strict `tabId` matching where `tabId` is present; when absent (Chromium), bind bypass to expiry window, exact hash-stripped URL, `incognito`, and `pageUrl`/`referrer` origin (keeping empty `no-referrer` allowed), with one-shot consume on use.

Automated evidence against the post-`d9b92ee` `Alt+Click` fix:
- [x] `node extension/browser-e2e.js` with `LEANGET_CHROME_PATH` pointing to Chrome for Testing `Chrome/159.0.8154.59` and `Edge/159.0.4402.78`: **PASS** (service worker, host permission, content script, popup, storage). Branded Chrome `159.0.8154.113` ignores `--load-extension`, so CfT is required for local `browser-e2e.js`.
- [x] Isolated CDP test A–E (local 1.5 MiB `application/x-iso9660-image` server without `Content-Disposition`, same- and cross-origin, stubbed `sendNativeMessage`) on `Chrome/159.0.8154.59` and `Edge/159.0.4402.78`: **PASS** (`hasTabId: false`; cross-origin `referrer` is origin-only; normal click intercepted; single `Alt+Click` downloads in browser with `0× sendNativeMessage`; one-shot consume applies; next normal click intercepted; 6× `Alt+Click` 20 ms burst yields 1 browser download and `0× sendNativeMessage`). Observation: Chromium delays `Alt+Click` `onCreated` by ~506 ms (~36 ms for normal click); `ubuntu.com/download/desktop/thank-you` triggers an extra automatic mirror download after 3 s via `image-download.js` with a different URL.

Still **open** (not yet manually verified in interactive profiles):
- [ ] Chrome: interactive real/disposable-profile check and `Alt+Click` retest after the fix.
- [ ] Edge: interactive real/disposable-profile check.
- [ ] Brave: install/load the extension and verify native-host connection.
- [ ] Interactive verification of all interception paths (automatic interception, context-menu download, Batch Link Grabber) in user profiles.
- [ ] Permission revocation check (fail closed / expected user-facing state).
- [ ] Cookie-scope isolation check (cookies scoped to the selected download and not persisted).
- Known intentional limit: `all_frames: true` is deliberately left disabled in `extension/manifest.json` (enabling it would expand the `collect_links` surface in iframes), so `Alt+Click` inside iframes does not trigger `content.js`.

Headless Chrome CI smoke tests are useful runtime coverage, but they do not prove interactive installation, permission revocation, or behavior in existing user profiles.

## 3. Remaining source-level security review

- [ ] Finish the production `unsafe` inventory contract by contract: pointer validity, alignment, aliasing, lifetime, ownership transfer, and OS-handle validity.
- [ ] For each reviewed block, record the invariant and the evidence (or create a narrowly scoped regression test if an invariant is not enforced).
- [ ] Run Miri only on suitable platform-independent code; document platform limitations rather than treating an unavailable Windows run as a pass.
- [ ] Do not describe the audit as complete until the inventory is exhaustive and every entry has a disposition.

A targeted source review has already examined several Windows FFI paths, but this is not yet a complete unsafe-code audit. Verified source-level audit notes (2026-12-30):
- `disable_direct_composition()` (`src/io/win32_window.rs:528`) runs in the retry path (`src/main.rs:1277,1512`), not single-threaded at startup; soundness relies exclusively on the Win32 environment API synchronization documented in its `// SAFETY:` comment.
- Exact line citations verified: `src/io/win32_clipboard.rs:108` and `src/io/win32_file.rs:255,270`.
- Miri is unavailable on the installed Windows toolchains and not applicable to Win32 FFI; it is not claimed as a pass. No dedicated `cargo-fuzz` campaign is claimed.

## 4. Archive and IPC review closure

- [ ] Reconcile the remaining archive-extraction checklist against the current implementation and tests: entry count, total expanded bytes, per-entry size, compression ratio, nesting, processing time, cancellation, and reparse-point handling.
- [ ] Reconcile IPC coverage against request-size limits, malformed JSON, slow/disconnected clients, concurrent clients, shutdown races, process identity, per-user pipe ACLs, and stale discovery state.
- [ ] Mark an item complete only when the exact current-branch code path and its regression test (or documented manual evidence) have been checked. Avoid adding duplicate tests where adequate coverage already exists.

Archive `processing time` decision (2026-12-30): **no** speculative wall-clock timeout is added to `src/core/archive.rs`; it is documented as a known `1.2.0` residual limit. Existing limits (entry count, total expanded bytes, per-entry size, compression ratio, reparse-point checks, and cooperative `cancelled` per 256 KiB chunk) remain active. A blanket wall-clock timeout would risk aborting legitimate large archives on slow drives or during AV scans.

## 5. Finish and report

- [ ] Keep all work on `audit/browser-permissions-phase-1`; do not commit to or merge into `main`.
- [ ] If a real defect is found, collect related fixes and tests into one coherent batch, inspect the complete diff, run the narrowest relevant local gates, then make one grouped commit and push.
- [ ] If no defect is found, do not create a code-only or speculative fix commit. Update this checklist with evidence and report the remaining limitations.
- [ ] Keep PR #2 in Draft until the owner explicitly decides otherwise.

## 6. Release-readiness and maintenance decision

This work does **not** publish a release or merge the branch. First complete the verification above and report evidence.

- [ ] Review all PC results and attach concise evidence (run URLs, browser/OS versions, logs, exact pass/fail).
- [ ] Resolve confirmed critical/high-impact findings; batch related code fixes and regression tests into one reviewed change.
- [ ] If no such defect is found, avoid speculative code changes and close the audit with explicit residual limitations.
- [ ] Confirm the relevant Windows verification, browser matrix, Rust tests, formatting, Clippy, dependency audit, extension tests, and packaging/license checks are green for the final candidate.
- [ ] Prepare the 1.2.0 release notes and align version metadata only after the owner approves release preparation.
- [ ] Keep the PR Draft and branch isolated until the owner explicitly approves merge/release.

After 1.2.0, default to **minimal maintenance**: security/advisory fixes, reproducible regressions, dependency compatibility, and Windows/browser compatibility only. No feature work or architectural refactoring without a concrete need. Do not claim a percentage of security or call the full unsafe audit complete unless its inventory and evidence actually support that statement.

## Known baseline

- Base branch HEAD: `d9b92ee` (`docs: define 1.2.0 completion and maintenance plan`).
- Follow-up fix after `d9b92ee`: Chromium `Alt+Click` bypass fix under `extension/` (6 files).
- CI run `52833106053` on `d9b92ee` (`audit-dependencies`, `verify`, `live-dns-rebinding`) completed with `success`; `verify` in that run executed **before** the post-`d9b92ee` `Alt+Click` fix.
- Prior baseline: CI run #182 on `2b980b6cdc141c0492c238db85901109aed66599` passed normal Windows verification and dependency audit (live DNS-rebinding skipped).
- Outstanding evidence: interactive Chrome/Edge/Brave profile checks (including real-profile `Alt+Click` retest after fix, permission revocation, and cookie scope), intentional iframe `Alt+Click` limit (`all_frames: true` off), known `1.2.0` archive `processing time` residual limit, complete unsafe-code audit disposition, Miri (unavailable/N/A for Win32 FFI), and dedicated fuzzing.

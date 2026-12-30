# PC Verification TODO — Security Audit

Status: prepared for the Windows PC follow-up.
Target branch: `audit/browser-permissions-phase-1`
Expected starting HEAD: `d8ba0dbe79a04f084dbf177543006122f01eb7c1`
PR: #2 — keep Draft; do not merge into `main`.

This checklist deliberately focuses on checks that cannot be established by the existing green CI run. Do not repeat the full CI suite without a code change or a concrete reason.

## 1. Live DNS-rebinding probe

- [ ] Open **Actions → CI → Run workflow**.
- [ ] Select branch `audit/browser-permissions-phase-1`.
- [ ] Enable the `run_live_dns_rebind` input and start the workflow.
- [ ] Wait for the run to finish; inspect the **live-dns-rebinding** job, not just the overall workflow status.
- [ ] Record the run URL, result, and any resolver/network limitations.
- [ ] If the probe fails, distinguish a confirmed unsafe connection from DNS-provider, resolver, or outbound-network failure before changing code.

CLI alternative (GitHub CLI, from any directory):

```powershell
gh workflow run ci.yml --ref audit/browser-permissions-phase-1 -f run_live_dns_rebind=true
gh run list --workflow ci.yml --branch audit/browser-permissions-phase-1 --limit 5
```

Use `gh run watch <run-id> --exit-status` for the dispatched run. The normal CI workflow is not a substitute: this live probe is opt-in.

## 2. Interactive browser-profile matrix

Use disposable Windows browser profiles where possible; do not experiment with the primary daily-use profile.

- [ ] Chrome: install/load the extension and verify native-host connection.
- [ ] Edge: repeat the same checks.
- [ ] Brave: repeat the same checks.
- [ ] Verify the expected download/interception paths: automatic interception, context-menu download, Alt+Click, and Batch Link Grabber.
- [ ] Revoke the relevant extension/site permission and verify behavior fails closed or recovers with the expected user-facing state.
- [ ] Verify cookie handling remains scoped to the selected download and is not persisted.
- [ ] Record browser version, profile type, exact steps, and pass/fail for each browser.

Headless Chrome CI smoke tests are useful runtime coverage, but they do not prove interactive installation, permission revocation, or behavior in existing user profiles.

## 3. Remaining source-level security review

- [ ] Finish the production `unsafe` inventory contract by contract: pointer validity, alignment, aliasing, lifetime, ownership transfer, and OS-handle validity.
- [ ] For each reviewed block, record the invariant and the evidence (or create a narrowly scoped regression test if an invariant is not enforced).
- [ ] Run Miri only on suitable platform-independent code; document platform limitations rather than treating an unavailable Windows run as a pass.
- [ ] Do not describe the audit as complete until the inventory is exhaustive and every entry has a disposition.

A targeted source review has already examined several Windows FFI paths, but this is not yet a complete unsafe-code audit. No Miri run or dedicated `cargo-fuzz` campaign is claimed.

## 4. Archive and IPC review closure

- [ ] Reconcile the remaining archive-extraction checklist against the current implementation and tests: entry count, total expanded bytes, per-entry size, compression ratio, nesting, processing time, cancellation, and reparse-point handling.
- [ ] Reconcile IPC coverage against request-size limits, malformed JSON, slow/disconnected clients, concurrent clients, shutdown races, process identity, per-user pipe ACLs, and stale discovery state.
- [ ] Mark an item complete only when the exact current-branch code path and its regression test (or documented manual evidence) have been checked. Avoid adding duplicate tests where adequate coverage already exists.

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

- Starting branch HEAD: `d8ba0dbe79a04f084dbf177543006122f01eb7c1` (`docs(security): align review records with current CI`).
- CI run #183 on that docs commit completed successfully.
- CI run #182 on code HEAD `2b980b6cdc141c0492c238db85901109aed66599` passed the normal Windows verification and dependency audit; the optional live DNS-rebinding job was skipped.
- The headless Chrome for Testing runtime smoke test passed in CI #182.
- Outstanding evidence: live external DNS rebinding and interactive Chrome/Edge/Brave user-profile checks. The complete unsafe-code audit also remains open.

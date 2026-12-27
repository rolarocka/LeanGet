# PC Handoff — LeanGet Integration R10–R21 (fetch + blocked patches, 2026-12-27)

Created 2026-12-27 on the phone/Android host (static integration only).
Everything below is **UNVERIFIED until checked on the PC (Windows)**.
Do not merge the integration branch into `main` before the PC gates below pass.
Existing naming/style mirrors `docs/PC_TODO_2026-12-21.md` and
`docs/WINDOWS-VERIFICATION.md`; there was no prior `docs/HANDOFF*` file.

## 1. Status snapshot (after this handoff)

- Fetch done on the phone host: `git fetch origin` (no prune) in the main repo.
  New `origin/main` tip: `1014142c017a8d55e6067c4eb6fbbab9a4ff2795`
  (`1014142 docs: record v0.5.4 Cloudflare Pages deployment in RUNBOOK`).
- Integration branch: `rolarocka/leanget-integration-r10`.
  Base/pre-patch tip: `42840f3be299565e54b5c3c51cc98e0faa8cfc03`.
  After the two blocked-patch commits and this doc, the tip is whatever
  `git rev-parse rolarocka/leanget-integration-r10` shows on the PC after fetch
  (the phone push in section 7 reports the exact remote tip).
- Merge-base of integration and `origin/main`: `eecc49f2b1c56b592657e0f8ebb09da028044f05`
  (the old local `main`). Divergence after fetch:
  - `integration..origin/main` (origin-only): **44 commits**
  - `origin/main..integration` (integration-only): **153 commits**
  - Note: the pre-fetch "local main behind by 54" figure counted against the
    stale local `main` ref; the fetch-based count above is authoritative.
- **PC MUST first rebase/merge the integration branch onto current
  `origin/main` and resolve conflicts before any gate result is meaningful.**
  Read-only `git merge-tree --write-tree <integration> origin/main` conflicts
  (30 files, content conflicts):

  ```
  Cargo.toml
  PRIVACY.md
  docs/RUNBOOK.md
  extension/badge.test.js
  extension/batch.test.js
  extension/content.test.js
  extension/eligibility.js
  extension/eligibility.test.js
  extension/protocol.js
  extension/protocol.test.js
  packaging/build-extension-store-package.ps1
  packaging/go-live-check.ps1
  packaging/release-local.ps1
  src/core/app_update.rs
  src/core/archive.rs
  src/core/ranged.rs
  src/core/ranged/tests.rs
  src/core/remote_zip.rs
  src/core/task.rs
  src/core/task/tests.rs
  src/core/update.rs
  src/io/atomic_fs.rs
  src/io/diag.rs
  src/io/ipc.rs
  src/io/ipc_trust.rs
  src/io/win32_shell.rs
  src/main.rs
  src/ui/main_view.rs
  src/ui/main_view/overlays.rs
  src/ui/mini_view.rs
  ```

  Expect the merge to also need semantic reconciliation beyond text conflicts:
  `origin/main` carries the v0.5.2–v0.5.4 line (fixes A–I already gated/merged
  there, website redesigns, version bumps to 0.5.4), while integration still
  carries version 0.5.1 and the pre-redesign website. In particular the R11
  release.yml hero asserts added below pin
  `<span class="ver">v<version></span>` and `data-i18n="heroMeta">v<version>`
  against `website/index.html` — re-check those selectors against the merged
  (redesigned) website and the merged version before trusting that gate.

- Blocked patches applied on top of `42840f3` in the handoff worktree
  (both `patch -p1` dry-run and apply clean, no hand edits):
  1. R11 docs patch (`release.yml` Cargo.lock version parse + website hero
     asserts, `AGENTS.md` verify enumeration) — commit
     `ci: apply R11 blocked patch — lock parse + website hero asserts, AGENTS enumeration`.
  2. R11 tests/CI patch (`ci.yml` expected-set pin, 11 node suites incl.
     `popup.test.js`) — commit
     `ci: pin node suite set incl popup.test.js (R11 blocked patch)`.
  Exact hashes are in `git log` on the branch / the push report; do not rely
  on hashes copied here.

## 2. What R10–R21 contain (one paragraph per round)

- **R10 (+ pre-R10 fix slices):** Hash-gated archive extraction through one
  verified handle (R10 P2-1 v2), verified-verdict-before-auto-extract, copy-buffer
  reuse, recycle/delete/sweep refusal through reparse paths, Administrators ACE
  dropped from the pipe/discovery DACL template, plus the earlier fixA–I line
  integrated into the rehearsal base (delta digest one-handle, 404-only release
  gate, ranged truncate-on-error, immutable release assets, packaging provenance,
  junction final-path checks, IPC stale-claim race, session badge counter).
- **R11:** FFI/Win32 hardening (unsafe containment, tray userdata, DACL bounds,
  FILE_ALL_ACCESS template-ACE acceptance), docs/scripts drift fixes, redirect
  fallback/MotW/crash-resume/tray-smoke tests, node suite-set pinning in
  `scripts/verify.ps1` (and now `ci.yml` via the blocked patch), AA status
  colours and SHA-chip accent fix, and the `release.yml` lock-parse/hero asserts
  (blocked patch, now applied).
- **R12:** Engine residuals — validator-mismatch restart, single-stream
  Retry-After handling, remote-ZIP total check; cheap residuals unifying the
  archive handle-inside-root check, aging planted-link tests, CRT scan in
  `verify.ps1`, and the MED-4 measure harness.
- **R13:** Probe preview fates for remote ZIP without HEAD length, probe
  429/503 backoff, fail-closed update replay guard, loud corrupt-config
  recovery, segment-level meta repair, shared redirect-target cell with
  one-shot re-probe, resumed-row rehash before extraction, tray update
  coalescing/debounce, and the hash/extract cost measurement harness.
- **R14:** Persisted `focus_active` separate from the 2 MiB limit, LongPathsEnabled
  probing with overlong-path warnings, generation-guarded redirect cell,
  Running state during Retry-After waits, and in-flight URL dedup at intake.
- **R15:** Preview dedup made O(1) amortized, ZIP preview fates computed off the
  UI thread, duplicate-guard/state-load/long-path scan cleanups, corrupt-backup
  and overlong-path UI notices, list scroll-reveal/filter counts/mini overflow
  footer, honest dedup outcomes propagated engine→IPC→URL bar→batch→extension.
- **R16:** Batch URL map and parsed-URL filenames, four task races closed
  (resume re-stat, recycle recheck, gate-aware watchers, cancel-aware finalize),
  content-revision cache for row indexing, shared Arc preview paths for ZIP rows,
  startup fast paths, strict portable semver handling, extension hardening
  (ambiguous native timeout, protocol gate, badge title chain), and the
  malformed-IPC-input corpus tests.
- **R17:** Sealed credential persistence (proxy unseal sentinel + sealed blob
  across saves, one-time `sealed_v1` migration marker), IPC discovery v2
  (pid+start stale judgment, claim heartbeat), extension settings-version guard
  and badge reset fixes, UX focus-restore labels, and PC measurement harnesses
  (10k tick/spine-clone, state load, batch intake).
- **R18:** Config normalization (diag notes, persisted speed-limit bounds),
  site-rule re-matching on probe `final_url`, remote-ZIP rule subfolder honouring,
  ZIP preview index caching with tail revalidation, IPC forward-only-on-
  pre-dispatch-failure, smoke runs never intaking/persisting, diag line caps and
  cross-process mutex, checked update package paths and orphan sweeping,
  extension min-size validation and mini keyboard resize/scroll.
- **R19:** Engine preview-faithful ZIP extraction targets with persisted deduped
  finalize claims, extension URL caps/host-text sanitization/batch count cap,
  UI row micros (Arc filtered indices, display-tier byte keys, static SHA labels,
  1 Hz snapshot throttle while Settings is open), and fast-path riders
  (filename sanitize, Arc redirect cell, header cache).
- **R20:** Remote-ZIP reparse-checked destination root with verified publish
  claim, partial-extraction surfacing with cancel honouring and concurrency
  gating, dynamic selective budget with shared Arc index, batch disk snapshot
  and main_view label caches, unlocked append-only diag writes with lock-failure
  cooldown, and cross-origin release redirect rejection. (One R20 slice,
  `fix(diag,update)` `f7a4dbc`, was explicitly UNVERIFIED-compile on the phone.)
- **R21:** LG-R21-002 delta/update binding — pre-existing packages hashed through
  the locked staged handle before download (mismatch quarantined), delta-branch
  `.nuspec` manifest identity (id/PackageId/version) bound to the signed feed,
  `pending.PackageId == PACK_ID` required; remote-ZIP extraction outcome
  (`ZipExtractionOutcome`) with CRC-verified skip of already-present entries,
  snapshot preview destination root, and skipped-CRC retries; engine harness2
  Variant D single-adds plus state-load baseline/realistic-URL variants.
  `mainExe` is deliberately **not** pinned yet (PC fixture pending, see §4).

## 3. Full PC gate checklist

Run on Windows (PowerShell 7) from a clean checkout of the merged tree
(integration rebased/merged onto current `origin/main` first, §1).
Everything is UNVERIFIED until observed there.

1. Fetch and confirm refs:
   `git fetch origin --tags`, then compare `origin/main`,
   `rolarocka/leanget-integration-r10`, and the merge-base against §1.
2. Full gate: `.\scripts\verify.ps1` (quiet-on-pass; covers `cargo fmt --check`,
   clippy `--all-targets` `-D warnings`, `cargo test`, every node suite,
   trailing-whitespace grep, release build, portable smoke). It must pass
   end-to-end on the merged tree, not on the pre-merge integration tree.
3. Explicit Rust gates (repeat even if verify.ps1 passed, for the record):
   `cargo fmt --check`,
   `cargo clippy --locked --all-targets -- -D warnings`,
   `cargo test --locked`.
4. Node suites — the pinned expected set (11):
   `extension\badge.test.js`, `extension\batch.test.js`,
   `extension\content.test.js`, `extension\eligibility.test.js`,
   `extension\popup.test.js`, `extension\protocol.test.js`,
   `extension\router.test.js`, `extension\sender.test.js`,
   `extension\timeout.test.js`, `packaging\sign-release-feed.test.js`,
   `packaging\gen-third-party-licenses.test.js`.
   A missing/renamed/extra suite must fail the pin in both
   `scripts/verify.ps1` and `.github/workflows/ci.yml`.
5. Ignored measurement harnesses (opt-in, run explicitly, record numbers):
   - `cargo test --release --lib measure_hash_extract_cost -- --ignored --nocapture`
   - `cargo test --release --lib measure_publish_snapshot_cost -- --ignored --nocapture`
   - `cargo test --release --lib measure_state_load_cost -- --ignored --nocapture`
   - `cargo test --release --lib measure_batch_intake_cost -- --ignored --nocapture`
   - `cargo test --release --lib measure_state_persist_cost -- --ignored --nocapture`
   - `cargo test --release measure_attempt_header_setup -- --ignored --nocapture`
   - `cargo test --release --lib row_index_map_clone_timing_5k -- --ignored --nocapture`
   (Follow the docstring above each harness in
   `src/core/archive.rs`, `src/core/engine/tests.rs`, `src/core/state_persist.rs`,
   `src/core/ranged/tests.rs`, `src/ui/main_view/tests.rs` for the exact
   MED-3 / MED-6 / LOW-9 measurement protocols; the harness comments are the
   protocol of record — record machine, build profile, and raw numbers.)
6. CI dry-runs: one `workflow_dispatch` of CI and one of Release (no tag) on the
   merged tree; confirm the new ci.yml suite pin and release.yml lock/hero
   asserts pass against the merged website/version (see §1 caveat).

## 4. Manual checks (PC only, UNVERIFIED until observed)

- **DACL elevated:** elevated LeanGet (Run as administrator) + browser download
  via extension → non-elevated native host still connects; non-elevated host
  must refuse a wrong-template DACL discovery file.
- **Junction plants:** planted junction/reparse points at download, extraction,
  update-package, and diag paths must be refused (no write through the link);
  old planted-link tests in the tree must pass under `cargo test`.
- **Tray spoof:** tray icon/tooltip reflects real state only; rapid tray clicks
  and close/mini hammering during quit leave no zombie windows or hangs.
- **FUS two-session:** two concurrent Windows sessions/fast-user-switching —
  second session's instance must not steal the first session's primary claim;
  stale-claim takeover only after the heartbeat owner is verifiably dead.
- **Velopack delta fixture + LG-R21-002 experiment:** build a real delta-update
  fixture (base install + delta package), verify a tampered/mismatched staged
  package is quarantined, a delta-reconstructed package whose `.nuspec`
  id/version disagrees with the signed feed is rejected, and a correct delta
  applies cleanly. Decide and record: (a) whether `mainExe` should now be
  pinned in `manifest_identity_matches` once a real fixture manifest exists
  (currently deliberately unpinned, `src/core/app_update.rs` LG-R21-002 notes);
  (b) the record-sealing decision (R22 candidate): whether sealed_v1-style
  sealing should extend to any remaining plaintext credential/referrer records,
  following the R17 `sealed_v1` marker pattern in `src/config.rs`.

## 5. Landing order

1. PC: merge/rebase integration onto current `origin/main`, resolve the §1
   conflicts, reconcile version/website (0.5.4 line wins unless the owner says
   otherwise).
2. PC gates §3 + manual checks §4 green on the merged tree.
3. Land integration → `main` (merge commit preferred; keep the integration
   branch until the merge is pushed and CI is green).
4. Tag/release: **owner-gated only** — no tag, version bump, or release publish
   without explicit owner approval.

## 6. Cleanup (after landing)

- Delete all slice branches (`rolarocka/leanget-r10-*`, `r11-*`, `r12-*`,
  `r13-*`, `r14-*`, `r15-*`, `r16-*`, `r17-*`, `r18-*`, `r19-*`, `r20-*`,
  `r21-*`, `leanget-secfix-*`, `leanget-perf-*`, fix/p2/p3 leftovers) locally
  and on the remote, after confirming each is fully contained in the landed
  merge (use `git branch --merged origin/main` as the check, not assumption).
- Remove the slice worktrees (phone `/tmp/opencode/leanget-*` and any PC
  equivalents) once their branches are deleted; the handoff worktree
  `/tmp/opencode/leanget-handoff` goes with them.
- Keep `docs/PC_TODO_2026-12-21.md` and `docs/WINDOWS-VERIFICATION.md` as the
  historical record; update them with observed PC results rather than
  rewriting history.

## 7. Push record (phone, 2026-12-27)

- Owner instruction: "commit Push alles" — push the integration branch and
  every other local-only branch without an upstream (excluding `main`,
  excluding `gone`-upstream branches, no force-push). Exact per-ref
  success/failure and the final remote integration tip are reported with the
  handoff message that accompanies this commit; verify independently with
  `git ls-remote origin` before trusting it.

## 8. Version 1.0 bump (owner suggestion 2026-12-27)

**Why 1.0 is justified:** R10–R21 (§2) layered a full security/perf/engine/
UX hardening pass — twelve gated rounds plus the blocked-patch integration —
on top of the owner's 0.5.x line: new hardening surface across IPC/trust,
update feed, and release gates, not a patch increment. This section invents
no changelog entries: the PC fills `[1.0.0]` from actual commits —
`git log origin/main..integration` plus origin's own 0.5.2–0.5.4 commits
since the merge-base.

**Sequencing (non-negotiable) — bump ONLY during landing, AFTER all of:**
(a) integration merged onto current `origin/main` (0.5.4 base, resolving the
30 content conflicts in §1); (b) full PC gates (§3 `verify.ps1`, cargo
test/clippy on Windows, node suites; §4 manual checks) green on the merged
tree; (c) hero-selector recheck on the redesigned website (§1). **Never
bump on the stale 0.5.1 base** this branch still carries.

**Bump checklist** (presence verified on the integration tree 2026-12-27;
re-verify on the merged tree):

- `Cargo.toml`: 0.5.4 → 1.0.0 from the landing merge result (integration
  alone reads 0.5.1; `origin/main` reads 0.5.4).
- `Cargo.lock`: `cargo update -w` (or `-p leanget`) on the PC, never
  hand-edit; its `leanget` entry must match `Cargo.toml`.
- `extension/manifest.json`: `version` → 1.0.0.
- `website/index.html`: current strings only (nav `<span class="ver">`,
  `heroMeta` paragraph + its two i18n variants; grep `0.5.`). Historical
  `<dt>v0.5.x</dt>` entries stay.
- `packaging/leanget.iss`: **absent on this base and on `origin/main`**
  (2026-12-27; Velopack-based packaging). Recheck after merge; bump only
  IF present.
- `CHANGELOG.md`: new `## [1.0.0]` from the real commits named above.
- `docs/RUNBOOK.md`: current-version refs only (header, version-sites
  table); historical release entries stay.

**Release-gate checks after the bump:** `packaging\go-live-check.ps1`
version consistency for 1.0.0 (Cargo = lock = manifest, `## [1.0.0]`,
website nav + hero) and Velopack-pin coherence (pin ≠ app version, so it
is unchanged by this bump); `packaging\verify-release-feed.ps1` feed↔asset
agreement for the 1.0.0 assets; `release.yml` version-sync gate in full —
incl. the Cargo.lock parse from patch `d17bc45` and the website hero
asserts, adapted to the redesigned site per (c) and kept positive at their
hero locations, never weakened to anywhere-in-file.

**Tag/publish stays OWNER-GATED:** no `v1.0.0` tag or publish without the
owner's explicit go at landing time; unsigned/Velopack steps per RUNBOOK.

**Fallback:** if gates reveal blockers making 1.0.0 premature, ship a
**0.6.0** bump with this same checklist — the owner decides at landing.

## 7. PC execution results (2026-12-27, desktop, pwsh 7)

Executed on DESKTOP-6V79KQF (Windows 11 IoT Enterprise LTSC, i7-12650H) from the in-progress Step-1 merge on `rolarocka/leanget-integration-r10`. No push, no merge into `main`, no tag/release, no 1.0 bump (all owner-gated, section 5).

- **Step 1 (merge): DONE locally.** `git merge origin/main` into the integration branch (no rebase, pushed history preserved); all 31 conflicted files resolved, then amended into the single local merge commit `6c28ef6d1ea89fc0dcdd0898d356705bf1b7f0d0` (parents: 42aeadcd + 1014142). Branch is 45 ahead of `origin/rolarocka/leanget-integration-r10`, 0 behind. Version/website follow the 0.5.4 line. Notable resolutions: `AGENTS.md` conflict (dynamic-suite wording, flagged as a standing-rule file), semver strict-triplet delegating to `app_update::parse_version_tuple` with main prerelease precedence, `is_activation_key` call sites removed (0.5.4 duplicate-activation fix wins), Remote ZIP handle-open MotW kept with R20 cancel/reparse gates, IPC `owner_is_dead` guard kept with handle-verified delete (parse-aware pipe-name compare), most-specific site-rule match, and clippy allows for the established `too_many_arguments`/`result_large_err` shapes. Three extension merge splices lost closing braces (badge.test.js, eligibility.js siteHost, content.test.js) and were repaired; protocol host text follows LG-012 (`Update extension` when the app is newer) with an integer guard in `protocolTooNew`.
- **Step 2 (gates): PASS on the merged tree.** `.\scripts\verify.ps1` 19/19 gates in 199.9s: fmt --check, clippy --locked --all-targets -D warnings, cargo test --locked (728 lib tests + integration suites, 7 ignored harness tests excluded), 11 Node suites (badge, batch, content, eligibility, popup, protocol, router, sender, timeout, sign-release-feed, gen-third-party-licenses), whitespace, public-hygiene, release build, smoke, crt-static. The pinned 11-suite set matches in both `scripts/verify.ps1` and `.github/workflows/ci.yml` (9 extension + 2 packaging; missing/renamed/extra fails both pins). Release.yml asserts checked locally: Cargo.toml 0.5.4, CHANGELOG `## [0.5.4]`, website heroMeta v0.5.4 at its hero location, Velopack pin 1.2.161 coherent across Cargo.toml/release.yml/release-local.ps1; hero asserts were not weakened.
- **Ignored harnesses (release profile, this machine):** `measure_hash_extract_cost` 4x256KiB hash 219us extract 3.00ms / 16x1MiB 307us / 12.96ms; `measure_publish_snapshot_cost` 100 rows 2.2us, 1000 rows 12.9us, 5000 rows 52.0us, 10000 rows 120.9us (held snapshot 143.7us); `measure_state_load_cost` 10k plaintext 163ms, sealed-distinct DPAPI 1.304s, engine construct 13.0ms, realistic-URL load 246ms; `measure_batch_intake_cost` single-add empty 51us/add, single-add over 10000 paused 2.77ms/add, batch variants 12us-475us/add; `measure_state_persist_cost` 1000 rows avg 19.2ms; `measure_attempt_header_setup` x100000 legacy 242ms / factored 165ms / cached 0.35ms; `row_index_map_clone_timing_5k` 9.9us per 5000-entry clone.
- **CI dry-runs: BLOCKED awaiting push approval** (section 3 item 6 needs a push): `gh workflow run ci.yml --ref rolarocka/leanget-integration-r10` and `gh workflow run release.yml --ref rolarocka/leanget-integration-r10` (no tag).
- **Section 4 manual checks: UNVERIFIED-BLOCKED** (needs elevated/non-elevated hosts, a second session, GUI interaction, or a real delta fixture): DACL elevated + wrong-template refusal, live junction plants at download/extraction/update/diag (planted-link unit tests pass under cargo test), tray spoof/rapid clicks, FUS two-session, Velopack delta fixture + LG-R21-002 experiment.
- **Decisions for the owner (APPROVAL-NEEDED):** (a) pin `mainExe` in `manifest_identity_matches` once a real fixture manifest exists (currently deliberately unpinned, LG-R21-002); (b) record-sealing R22 candidate - extend sealed_v1-style sealing to remaining plaintext credential/referrer records following the R17 pattern in `src/config.rs`.
- **Landing verdict:** Step 1+2 green locally; landing (push -> CI dry-runs -> merge integration to main -> CI green) is ready to execute on owner approval. Exact next owner decision: approve push of `rolarocka/leanget-integration-r10` (local HEAD `6c28ef6`) so the two workflow_dispatch dry-runs above can run.

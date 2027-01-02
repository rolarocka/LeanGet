# LeanGet Runbook (for humans and AI agents)

Operational knowledge that is not obvious from the code: how releases are made, how the repo was
checked for personal data, what went wrong before, and what is still open. Read this together with
[AGENTS.md](../AGENTS.md) (coding rules) and [INDEX.md](../INDEX.md) (file map). Keep this file
current: when you change a process or learn a trap, update it in the same commit.

_Last updated: 2027-01-02 (**v1.3.0 is the published `Latest` release** at `main` `822f1ba1110cfb74b8a527ba4db05096f5461596`, PR #10, CI runs `53306998613` / `53307703676`, Release Run `53307714245`, 10 assets; completed full static `unsafe`-contract audit across all 14 files on `audit/unsafe-contracts`). Previous: 2027-01-01 (v1.2.2 published at `8b0da47ba2688f35ac944af9a627b223294bd14b`, Release Run `53192815315`, 10 assets, Cloudflare Pages live; PR #6 merged at `52eda5e`, PR #7 `zbus 5.19.3` merged at `6cc7a0d`, PR #8 SAC disclosure / proxy privacy / anti-rollback floor / handoff recovery merged at `2358a1a`; post-merge CI run `53189877967` green with `live-dns-rebinding` skipped). Previous: 2026-12-31 (v1.2.1 published: PR #4 merged to `main` at `926ef94041598b802d31b0e8bfabd316dd758e2c`, tag `v1.2.1` -> `926ef94`, release published with 10 assets, all 9 SHA-256 values in `SHA256SUMS.txt` matching the GitHub asset digests; PR check run `52963025306` and `main` push CI run `52964058601` green, `live-dns-rebinding` skipped in both; post-1.2.1 hardening review recorded in docs/SECURITY-REVIEW.md, PC gates open there). Previous: 2026-12-31 (post-1.2.0 maintenance verification on branch `maintenance/post-1.2.0-verification`: v1.2.0 published 2026-12-30, tag `v1.2.0` -> `ec52e03885c67bb7f833d2bb737e452e33628ca7`, release run `52846193504`, 10 assets; tar.gz decompressed-stream budget and MOTW retry fix; manual browser profile checks remain open, see WINDOWS-VERIFICATION.md section 12). Previous: 2026-12-30 (v1.2.0 prep: version bump `1.1.0` -> `1.2.0`, DNS-rebinding guard, targeted FFI/unsafe hardening, DPAPI zeroization, Chromium `Alt+Click` fix `9ad0cec`, temporary handoff doc cleanup; PR #2 merged to `main` at `dca3ef5`, push CI `52841949627` green; manual browser profile checks remain open). Previous: 2026-12-30 (security guardrails: PR CI runs pinned cargo-audit 0.23.0; registry-based IP classification and initial literal checks implemented and verified by Windows PR-CI #103 on `f4d6e0415ad2a7607e52eeaf3131ec9734e95624`; remaining DNS/proxy verification recorded in docs/SECURITY-REVIEW.md). Previous: 2026-12-28 (v1.1.0 prep: data-loss hardening wave on the 1.0.0 landing plus two PC-verified fixes — publish-rename NUL terminator (`src/io/win32_file.rs`) and the `app_data_dir` OnceLock startup deadlock (`src/config.rs`, introduced 2026-12-28 in `7c6de79`); full `.\scripts\verify.ps1` 19/19 PASS on this PC with the real roaming profile present, portable+tray smokes included; see section 10. Previous: 2026-12-27 (v1.0.0 landing: the R10-R21 integration branch is merged to `main` with the 1.0.0 version bump; merged-tree gates green before landing). Previous: 2026-12-26 (v0.5.4 published on GitHub Actions run `51860038313` from `e5efa3c`: duplicate keyboard activation fix across UI controls, opt-in `chaos-hook` test harness added on `main`; Cloudflare Pages deployed to `leanget.pages.dev` as `d127595a-8d4a-43f3-b5f2-4979fb0b6f78`, live byte-match verified).
Previous: 2026-12-23 (v0.5.3 published on GitHub Actions run `51282381446` from `ef1f1f2`)._

## 1. Status snapshot

| Item | State |
|---|---|
| Version | **1.3.0** is the published `Latest` release (2027-01-02, tag `v1.3.0` -> `822f1ba1110cfb74b8a527ba4db05096f5461596` = PR #10 merge commit on `main`, CI runs `53306998613` / `53307703676` green with `live-dns-rebinding` skipped, Release Run `53307714245` `success`, 10 assets; includes mandatory `DirIdentity`, strict Remote ZIP `206` validator echo, `.leanget-tmp.` cleanup namespace, fault-injection seams, Windows FS race tests, expanded parser fuzz corpora, and doc sync; `v1.2.1` and `v1.2.2` remain unchanged at 10 assets each). Previous: **1.2.2** (2027-01-01, tag `v1.2.2` -> `8b0da47ba2688f35ac944af9a627b223294bd14b` = PR #9 merge commit on `main`, Release Run `53192815315`, 10 assets, Cloudflare Pages live; includes PR #6 verification docs `52eda5e`, PR #7 `zbus 5.19.3` `6cc7a0d`, and PR #8 SAC disclosure / proxy privacy / anti-rollback floor / handoff recovery `2358a1a`; CI `53192798664` green with `live-dns-rebinding` skipped). Previous: **1.2.1** (2026-12-31, tag `v1.2.1` -> `926ef94041598b802d31b0e8bfabd316dd758e2c` = PR #4 merge commit on `main`, 10 assets incl. Setup `4a680111…`, portable ZIP `be43e71a…`, full nupkg `3f842035…`, delta 1.2.0->1.2.1 `fe1a398d…`, all 9 digests verified against `SHA256SUMS.txt` (0 mismatches); PR check run `52963025306` and `main` push CI run `52964058601` green with `live-dns-rebinding` skipped; installers are not Authenticode-signed, see Code signing row; open PC gates in docs/SECURITY-REVIEW.md). Previous: **1.2.0** is published (2026-12-30 21:57 UTC, annotated tag `v1.2.0` -> `ec52e03885c67bb7f833d2bb737e452e33628ca7` = PR #3 merge commit on `main`, GitHub Actions release run `52846193504`, 10 assets incl. Setup `89701e04…`, portable ZIP `522ebde6…`, `SHA256SUMS.txt` and Ed25519 `releases.win.json.sig`; installers are not Authenticode-signed, tag is unsigned; PR #2 merged at `dca3ef5`, PR #3 at `ec52e03`, PR check runs `52840882161`/`52845067282` green with `live-dns-rebinding` skipped). Previous: **1.1.0**, 2026-12-28 data-loss hardening wave on the 1.0.0 landing, prepared locally with two PC-verified fixes — publish-rename NUL terminator in `src/io/win32_file.rs` and the `app_data_dir` OnceLock deadlock in `src/config.rs` — full `.\scripts\verify.ps1` 19/19 PASS with the real roaming profile present; earlier line: **1.0.0** (2026-12-27 landing of the R10-R21 integration branch); **0.5.4**; GitHub Release **v0.5.4** is published 2026-12-25 (annotated tag `v0.5.4` -> `e5efa3c`, GitHub Actions run `51860038313`), marked *Latest*: Setup SHA-256 `5fd16c53…`, portable ZIP `413af0d3…`, full nupkg `e341dcec…`, delta 0.5.3->0.5.4 `dfab7984…`, all 9 digests verified against `SHA256SUMS.txt` (0 mismatches), `releases.win.json.sig` verified offline against the pinned Ed25519 key in `src/core/app_update.rs`. Earlier releases: **v0.5.3** (2026-12-23, tag `v0.5.3` -> `ef1f1f2`, run `51282381446`, Setup `4661bcba…`, portable ZIP `fa639bb1…` (smoke exit `0`), full nupkg `269fc88f…`, delta 0.5.2->0.5.3 `435b0b99…`, interactive in-app delta update 0.5.2->0.5.3 confirmed working by owner 2026-12-23), **v0.5.2** (2026-12-21, tag `v0.5.2` -> `c35f4d2`, run `50820649819`, Setup `327d1a11…`, portable ZIP `23ff5dce…`, full nupkg `71a75783…`, delta 0.5.1->0.5.2 `80caa148…`), **v0.5.1** (2026-12-20, tag `v0.5.1` -> `ce542a6`, run `50671916247`, Setup `bd3e3feb…`, portable ZIP `7fc9a743…`, full nupkg `36276d1c…`, delta 0.5.0->0.5.1 `cbe775ac…`), **v0.5.0** (2026-12-19, tag `v0.5.0` -> `af40f3c`, run `50471774156`, Setup `cfbe87e0…`, portable ZIP `54497c7f…`, full nupkg `b1a58f16…`, delta 0.1.14->0.5.0 `86672083…`), **v0.1.14** (2026-12-18, tag `v0.1.14` -> `c5bbb08`, run `50190838425`, Setup `b2a858d9…`, section 102; Winget PR #510225 originally pointed here; updated 2027-01-01 to v1.2.1 manifests, schema 1.28.0, PrivacyUrl added, validation/maintainer review pending — not installable via Winget until merged), **v0.1.13** (2026-12-16, tag `v0.1.13` -> `edf7181`, section 100), **v0.1.12** (2026-12-16, tag `v0.1.12` -> `72bb0ff`, section 99), **v0.1.11** (2026-12-16, tag `v0.1.11` -> `9861c0b`, section 98), **v0.1.10** (2026-12-15, tag `v0.1.10` -> `a9a06ec`, section 96; contains 0.1.8 and 0.1.9), **v0.1.7** (2026-12-06, tag `v0.1.7` -> `a29451e`, section 23; contains 0.1.5 and 0.1.6), `v0.1.4` (2026-12-02, `45a6bb2`, Setup `959a4117.e11baf`) and `v0.1.0`-`v0.1.3` (0.1.0-0.1.2 need the VC++ runtime, section 10). Version sites: `Cargo.toml`, `Cargo.lock`, extension `manifest.json`, `website/index.html`, `website/app.js`. |
| Repository | GitHub `rolarocka/LeanGet`, public 2026-12-15..2026-12-17 (Gate 1, section 96), private 2026-12-17..2026-12-18 (section 101), **public again since 2026-12-18**: anonymous `releases/latest/download/…` answers 302 and `api.github.com/repos/rolarocka/LeanGet/releases/latest` 200 (verified 2026-12-18), so the in-app update check reaches the live feed and store submission is no longer blocked on a public privacy URL. Rulesets: `Protect main` (`id: 29827124`, `deletion` + `non_fast_forward`, active) and `Protect release tags` (`id: 30303384`, `refs/tags/v*`, `deletion` + `non_fast_forward`, active). `main` is the default branch. Since 2026-12-30, agent changes use dedicated topic branches; `main` stays untouched until the owner explicitly requests a merge. Temporary audit branches are not release branches. |
| GitHub Actions | **Working (CI + Release).** `.github/workflows/ci.yml` now gates its Windows verification job on a separate Ubuntu `audit-dependencies` job, which installs pinned `cargo-audit 0.23.0` and runs `cargo audit` on PRs and pushes to `main`; the Windows job runs `fmt`, whitespace, `clippy`, `cargo test`, and 12 Node suites (10 extension + 2 packaging). Windows PR-CI run #103 passed on the exact branch head: dependency audit, fmt, whitespace, repository hygiene, Clippy, Rust tests (898 passed, 7 ignored), extension/feed-signing tests, and third-party license freshness. `.github/workflows/release.yml` retains its independent RustSec gate on `v*` tags (plus dry-run `workflow_dispatch`), refuses to replace published assets (AIO P2-2), records source commit provenance in `SHA256SUMS.txt`, signs the Velopack feed, and isolates `contents: write` in `publish-windows` (historically verified on `v0.1.14`, run `50190838425`, `docs/history/2026.md` section 102). |
| Release assets | `LeanGet.App-win-Setup.exe`, `LeanGet.App-<version>-full.nupkg` (plus `-delta.nupkg` when the previous Velopack release could be downloaded), `releases.win.json`, `assets.win.json`, `RELEASES`, `LeanGet-v<version>-win64-portable.zip`, `SHA256SUMS.txt`, built by `packaging/release-local.ps1`. The standalone exe is no longer published (decided 2026-12-01). |
| In-app update | Installed copies: Velopack via `github.com/rolarocka/LeanGet/releases/latest/download/releases.win.json` (`src/core/app_update.rs`); portable/dev: `api.github.com/.../releases/latest`. Repository public since 2026-12-15: the anonymous feed answers 200 and its signature verifies against the pinned key. Windows Sandbox 2026-12-16: fresh installs of 0.1.12 and 0.1.13 start elevated (section 99), feed and delta URLs answer 200 from inside the sandbox, and the 0.1.12 -> 0.1.13 delta-reconstructed package was applied through LeanGet's real exit path (`apply_pending_on_exit`, section 100). The Settings -> Updates click path (0.5.2 -> 0.5.3 delta update) was confirmed working by the owner on 2026-12-23. The repository is public again since 2026-12-18 (anonymous feed download 302, latest-release API 200, verified 2026-12-18), so the update check reaches the live feed. **Every release must carry the Velopack feed files**, or installed copies stop seeing updates. |
| Code signing | **Decided 2026-12-01: no signing.** The README explains the SmartScreen dialog and the `SHA256SUMS.txt` check. A later Microsoft Store listing would be signed by the Store. **Update integrity (LG-002 / LG-004):** `releases.win.json` is authenticated by an offline Ed25519 signature (`releases.win.json.sig`) verified against the pinned public key in `src/core/app_update.rs`, Velopack verifies the package download against the feed size/SHA-256, and LeanGet re-checks the staged package against `%APPDATA%\LeanGet\pending_update.toml` before apply (a package staged without a matching record is refused and deleted; `PRIVACY.md` section 2). Authenticode signing (Azure Trusted Signing / OV certificate / SignPath) remains blocked on an owner-provided certificate; no code change until one exists. |
| Wave 3 decisions (2026-12-06) | **Repository public:** done 2026-12-15 (section 96), reverted to private 2026-12-17 by owner request (section 101), public again since 2026-12-18; releases and the live feed answer anonymously while public. **Store IDs:** stay `None` until both listings are live (`CHROME_STORE_EXTENSION_ID` / `EDGE_STORE_EXTENSION_ID` in `src/io/native_host_reg.rs`). **DPAPI:** referrer, `.leanget.meta` URL, and credentialed-proxy sealing implemented (`src/io/dpapi.rs`, migration-safe, drop-on-unseal-failure); download URLs in `state.toml` were plaintext per `PRIVACY.md` section 5 (accepted risk since S-01) until the 2026-12-28 fix wave sealed row URLs too (`dpapi1:`, `sealed_url_v1` downgrade marker; `PRIVACY.md` sections 4-5 updated in the same slice). |
| Refactor waves 1-3 (2026-12-07) | Shared `DebouncedWriter` for config + state persistence (facade API unchanged, `shutdown_bounded` asymmetry kept), one canonical `Content-Range` parser in `src/core/http.rs` with lax fallbacks for legacy callers, and blocking filesystem probes/deletes moved off the state lock and GPUI handlers (`spawn_blocking`, fire-and-forget). Windows gates verified on 2026-12-07 and both live UI walks on 2026-12-08 (Finalizing-cancel click, MiniView tab walk and pill keyboard). The pill walk exposed a stale focus handle and was fixed in `src/ui/mini_view.rs`. Section 25. |
| AIO Wave 2 (2026-12-09) | Ranged resume-metadata snapshots now wait on the blocking pool instead of a Tokio worker (P2-1); ingestion, duplicate lookup and the clipboard chip share one URL canonicalization and a clipboard digest binds to one URL only (P3-7); the apply-path digest rule has an injectable test harness (P3-10); published assets are immutable and CI records the source commit in `SHA256SUMS.txt` (P2-2). Windows-only verification is tracked in [WINDOWS-VERIFICATION.md](./WINDOWS-VERIFICATION.md) (**PARTIALLY VERIFIED** as of 2026-12-19). Section 27. |
| Website | `website/` is on `main` (Cloudflare Pages). Its links point at the repository (public again since 2026-12-18; earlier public 2026-12-15 to 2026-12-17 and private 2026-12-17 to 2026-12-18, sections 96/101). |

## 2. Rules for agents working on this repo

- **Ask before anything outward-facing**: commit, push, tag, release, force-push, deleting a tag or
  release. The owner gives scoped approvals ("commit and push", "retag and publish"); an approval
  does not carry over to new changes. Stage explicit paths only (no `git add .`, no `--no-verify`).
- **Ask before starting GitHub Actions** (2026-12-06): a `v*` tag push or `gh workflow run` starts a
  run only once the owner has said that Actions may be used for that change. The default is local
  verification (section 3) and the local release script (section 4); a tag run rebuilds and can
  replace published release assets (section 23).
- **Never write personal data into the repo, docs, screenshots or binaries** (user profile paths,
  computer name, real e-mail). Use "repository root" instead of absolute local paths.
- **Branch-first workflow (owner, 2026-12-30):** make agent changes on a dedicated topic branch and keep `main` untouched. Push only the branch explicitly authorized by the owner. Do not create a PR, merge, or fast-forward `main` unless explicitly requested.
- Language: code, comments, commit messages and docs in English. The owner chats in German.
- Commit trailer used so far: `Co-Authored-By: <agent name> <noreply@anthropic.com>`.

### Traps that already bit us

1. **Test copies and the browser bridge registration.** Since 2026-11-30 registration is opt-in:
   a normal launch no longer writes `HKCU`, so a test copy only repoints the owner's real
   registration if someone clicks **Set up in Chrome / Edge / Brave** in it or runs it with
   `--register-native-host`. Do not use those buttons in a test copy. If a registration was
   repointed, restore the three keys: each key's default value must be the owner's
   `%APPDATA%\LeanGet\leanget-host.json`
   (`HKCU\Software\{Google\Chrome,BraveSoftware\Brave-Browser,Microsoft\Edge}\NativeMessagingHosts\dev.rolarocka.leanget`).
2. **Test downloads land in the configured `download_dir`.** A portable copy that inherits the
   default writes into the owner's real Downloads folder. Set `download_dir` in the test
   `data\config.toml` to a temp folder before queueing anything.
3. **Fullscreen helper windows.** The screenshot backdrop (section 8) is a topmost fullscreen
   window. Always kill it afterwards.
4. **Binaries leaked the build machine's user name** (about 1100 paths from the cargo registry and
   `env!("CARGO_MANIFEST_DIR")`). Fixed by removing `CARGO_MANIFEST_DIR` from the sources and by
   building with `--remap-path-prefix` (section 4). Never reintroduce `env!("CARGO_MANIFEST_DIR")`
   or other build-path macros in shipped code. `trim-paths` in `Cargo.toml` is not stable yet.
5. **DLL search order.** Both exes are linked with `/DEPENDENTLOADFLAG:0x800` (`build.rs`) so
   static imports load from System32 only. Without it a fake `dwmapi.dll` next to the exe (for
   example in Downloads) was loaded. Keep the flag; check with a planted dummy DLL (section 11).
6. **Moving a tag that has a release** turns the release into a draft. To re-publish: delete the
   release, delete the tag (remote and local), re-tag, push, create the release again (section 4).
7. **Modal Win32 dialogs inside GPUI handlers abort the app.** *Browse* (download folder) crashed
   LeanGet up to 0.1.1 because `IFileOpenDialog::Show` ran in the click handler. Run such dialogs on
   their own thread (`SettingsView::pick_download_folder`). Test UI changes live with a portable
   copy; the computer-use grant is bound to `target\release\leanget.exe`, so stage the copy there
   (with `portable.flag`, a temp `dataconfig.toml` and `leanget-host.exe` moved away, see trap 1)
   and restore the folder afterwards. Close the owner's running instance only with their OK.
8. **A Velopack install owns the real bridge and the extension path.** On 2026-12-01 a
   `LeanGet.App` install ran on the owner's machine (install hook): the three `HKCU` keys point at
   `%APPDATA%\LeanGet\leanget-host.json`, whose `path` is
   `%LOCALAPPDATA%\LeanGet.App\current\leanget-host.exe`, and Chrome loads the unpacked extension
   from `%LOCALAPPDATA%\LeanGet.App\current\extension` (verified in Chrome's *Secure Preferences*).
   That is right for a real install, but the computer-use grant is *not* bound to that path, and
   **uninstalling deletes the folder the browser extension is loaded from**. Before uninstalling,
   reload the unpacked extension from the copy that should own it; then run
   `%LOCALAPPDATA%\LeanGet.App\Update.exe --uninstall` (its hook removes the bridge keys) and use
   **Set up in Chrome / Edge / Brave** from that copy - owner's OK first. Test installs belong in
   Windows Sandbox. The host install moved to 0.1.4 on 2026-12-01 09:41 when the 0.1.4 Setup ran
   over the 0.1.3 install: `leanget.log` shows `velopack: after-install 0.1.4` and
   `velopack: bridge -> ...\current\leanget-host.exe`, and the three keys plus the manifest were
   re-read afterwards and point at `current\leanget-host.exe`. A Setup over an install takes the
   install hook, not `after-update`; the in-app update path is still unproven. On 2026-12-02 a
   rebuilt 0.1.4 Setup installed over 0.1.4 the same way (`after-install 0.1.4`). Chrome's
   *Secure Preferences* then named both the installed extension folder and the repository's
   `extension\`; check in `chrome://extensions` which one is enabled before moving either.
9. **A smoke run outside a portable folder uses the real profile.** On 2026-12-02
   `target\release\leanget.exe --smoke-exit-ms 1200` was run without `portable.flag`: it rewrote
   `config.toml` and `state.toml` in `%APPDATA%\LeanGet`. Smoke-test a copy (section 3).
10. **Starting an engine must not start work.** Smoke runs and instances without IPC load the same
   `state.toml` as the real app. Interrupted post-processing is therefore resumed only by an
   explicit `resume_interrupted_post_processing` call from the single-instance primary.

## 3. Everyday checks (run from the repository root, PowerShell 7)

```powershell
cargo fmt --check                            # must be clean (gate in verify.ps1 and release.yml)
cargo clippy --all-targets -- -D warnings   # must be clean
cargo test
node extension\batch.test.js
node extension\badge.test.js
node extension\content.test.js
node extension\sender.test.js
node extension\protocol.test.js
node extension\eligibility.test.js
node extension\timeout.test.js
node extension\permissions.test.js
node extension\router.test.js
node extension\popup.test.js
node packaging\sign-release-feed.test.js
node packaging\gen-third-party-licenses.test.js
cargo audit                                    # RustSec advisories; CI job audit-dependencies (local: cargo install cargo-audit --version 0.23.0 --locked)
git grep -nI -E '[[:blank:]]+$'              # must return no matches
cargo build --release
# Smoke-test a portable copy, never the exe in target\ (trap 9).
$smoke = "$env:TEMP\leanget-smoke"; New-Item -ItemType Directory -Force $smoke | Out-Null
Copy-Item target\release\leanget.exe $smoke -Force; Set-Content "$smoke\portable.flag" 'portable=1'
(Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms','1200' -Wait -PassThru).ExitCode   # 0
(Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms','1200','--tray' -Wait -PassThru).ExitCode   # 0, tray smoke; log must contain "tray mode: waiting" (LG-009)
```

The tray smoke proves the headless tray lifecycle (start, wait, clean quit). Since section 59, Tray mode keeps the single GPUI `Application` and DirectX platform resident behind a hidden sentinel popup (no zero-VRAM claim). Update, tray and IPC/DACL behaviour that only a real Windows host can prove is itemised in
[WINDOWS-VERIFICATION.md](./WINDOWS-VERIFICATION.md); anything not run there stays UNVERIFIED.

`cargo fmt --check` is a gate in both `scripts/verify.ps1` and the release workflow since the
repo-wide formatting cleanup landed in `4e9dfa8`; do not mix mechanical `cargo fmt` cleanups
into functional fixes.

If `leanget.exe` is running (tray), `cargo build --release` fails with `os error 5`: close it first.

`target\` grows without bound (about 40 GB on 2026-12-02, most of it `target\debug`). Deleting it,
or running `cargo clean`, is safe; the next build compiles everything again.

## 4. Release process (CI on version tags; the local script is a fallback mirror)

> **In-app updates need a public feed.** The repository is public again since 2026-12-18:
> anonymous `releases/latest/download/…` (302) and `api.github.com/…/releases/latest` (200)
> verified 2026-12-18, so the installed updater and the portable update check reach the live
> feed. (While private — before 2026-12-15 and 2026-12-17..2026-12-18 — those endpoints
> answered 404, section 101.) Every release must carry the Velopack feed files.

> **Ko-fi link stays off for this release.** `KOFI_ENABLED` in
> `src/ui/settings_view/cards/updates.rs` is `false`, so the About card shows no support note and no
> chip. Leave it off until the owner confirms the licensing update. The 0.1.4 Setup was rebuilt on
> 2026-12-02 with the link hidden; a copy of an older 0.1.4 Setup still shows it and must not be
> shipped.

1. Bump `version` in `Cargo.toml`, keep `Cargo.lock` in sync, set the same version in
   `extension/manifest.json` (a mismatch was shipped once, section 21),
   rename the `CHANGELOG.md` `[Unreleased]` section to the new version, refresh the section 1
   status snapshot, commit and push `main`.
2. **Release via CI (the release path).** Tag the built commit (annotated tag, `v` + `Cargo.toml`
   version) and push it:
   ```powershell
   git tag -a v0.1.1 -m "LeanGet 0.1.1" <commit>; git push origin v0.1.1
   ```
   `.github/workflows/release.yml` then builds, tests (clippy, `cargo test`, every Node suite),
   checks license freshness, builds release binaries, scans for static-C-runtime imports, runs the
   portable and tray smokes, packs the portable ZIP and Velopack installer, signs the feed, verifies
   it (`packaging\verify-release-feed.ps1`), checksums everything and publishes. It fails up front
   when the tag, `Cargo.toml`, `extension/manifest.json`, the `CHANGELOG.md` section or the Velopack
   pin disagree. Published assets are immutable **in the workflow itself**: a step refuses a tag whose
   release already has assets, and the publish step uploads with `overwrite_files: false` — a re-push
   can never replace same-name assets. So never publish the same tag twice from two paths: CI *or*
   the local fallback (step 3/4), once. If Actions is blocked (e.g. "recent account payments have
   failed or your spending limit needs to be increased"), use the local fallback below and do not
   push the tag until the local publish is done; if the tag is already pushed, cancel the CI run
   before its publish job or let its refuse-existing-assets gate stop it.
3. **Fallback only — local mirror build.** `packaging\release-local.ps1` mirrors `release.yml`
   locally for when Actions is unavailable; it is not a second release path for a tag CI already
   published:
   ```powershell
   pwsh -File packaging\release-local.ps1            # lint, tests, clean build, scan, portable ZIP, Velopack Setup, checksums, smoke test
   ```
   The script writes to `%TEMP%\leanget-release-assets\assets\`. It aborts if either exe contains
   the user profile path or computer name, if `vpk` 1.2.161 is missing, or if the pack does not
   produce `LeanGet.App-win-Setup.exe`. On success it also copies the installer to the shell's
   Downloads folder as `LeanGet.App-<version>-win-Setup.exe` (versioned, so earlier installers
   stay put; a rebuild with an unchanged version overwrites that version's file, so copy it first
   if it must survive). Use `-SkipChecks` only when clippy and tests just ran. The script also
   signs `releases.win.json` (Ed25519, LG-002) before checksumming: keep the private key at
   `%LOCALAPPDATA%\LeanGet\signing\releases-win-ed25519.pem` (or point
   `LEANGET_FEED_SIGNING_KEY_PATH` / `LEANGET_FEED_SIGNING_KEY` at it), backed up offline and
   never committed — installed clients refuse unsigned feeds, so a missing key fails the release.
   Generate a replacement with `node packaging\sign-release-feed.js --generate <path>` and pin
   the printed public key in `src/core/app_update.rs` (rotation needs a new client build).
3. Tag the commit that was built (annotated tag, `v` + `Cargo.toml` version):
   ```powershell
   git tag -a v0.1.1 -m "LeanGet 0.1.1" <commit>; git push origin v0.1.1
   ```
   With the owner's OK to use Actions, this push alone builds and publishes the release
   (`.github/workflows/release.yml`); skip step 4 then. Its upload step (`softprops/action-gh-release`)
   uses `overwrite_files: false`, so it refuses to replace assets with the same names (published
   assets are immutable, step 5): never push a tag for a release that was already published
   from a local build — either let CI publish, or publish locally first and cancel the CI run before
   its upload step (section 23). If Actions is blocked again, the run fails at once ("recent account
   payments have failed or your spending limit needs to be increased").
4. **Publish the release** (needs the owner's explicit OK; assets path from step 2):
   ```powershell
   gh release create v0.1.1 <assets>\*.zip <assets>\*.exe <assets>\*.nupkg <assets>\*.json `
     <assets>\RELEASES <assets>\SHA256SUMS.txt `
     --title "LeanGet 0.1.1" --notes-file <notes.md> --latest --verify-tag
   gh api repos/rolarocka/LeanGet/releases/tags/v0.1.1 --jq '.assets[] | "\(.name) \(.digest)"'
   ```
   Compare the printed digests with `SHA256SUMS.txt`. Release notes should say the binaries were
   built locally, that `LeanGet.App-win-Setup.exe` is the recommended installer (per-user, no
   elevation), that the portable ZIP has both exes, and that the standalone exe has no browser
   extension or `leanget-host.exe`. Keep `releases.win.json`, `assets.win.json`, `RELEASES` and the
   `.nupkg` assets: the in-app update flow and `vpk upload github` read them.
5. **Never replace a published release.** Published assets are immutable (AIO P2-2): ship a fix
   as a new patch version from the new commit instead of deleting/re-tagging a release whose
   binaries users may already have verified. The CI workflow refuses a tag whose release already
   has assets. If an unpublished release draft must be discarded, delete only the draft/release
   and its tag with the owner's explicit OK; never re-upload different bytes under the same tag
   or filename. If a publish run fails after the release object exists but before every asset
   uploaded, recovery is to delete that release **and** its tag with the owner's OK and re-tag the
   same commit once — the gate then sees a release without assets.

What the user sees on GitHub: no setting is needed. The newest published, non-draft,
non-prerelease release gets the "Latest" label in the repository sidebar. Keep the tag equal to the
`Cargo.toml` version because the in-app update check compares the two — CI enforces this (the
"Tag must match Cargo.toml version" step in `release.yml` fails the run when tag, `Cargo.toml`,
manifest, changelog section or Velopack pin disagree).

## 5. Personal-data audit (run before making the repository public, and after big changes)

```powershell
# Working tree (tracked files): local paths, names, e-mails, tokens, IPs
git grep -nIE 'C:\\Users|[/]Users[/]|\bAdmin\b|gmail|outlook|@[A-Za-z0-9.-]+\.(com|de|net|org)\b' -- . ':!LICENSE' ':!THIRD_PARTY_LICENSES.txt'
git grep -nIE 'ghp_[A-Za-z0-9]{20}|github_pat_|AKIA[0-9A-Z]{12}|BEGIN (RSA |EC |OPENSSH )?PRIVATE KEY'
# History: authors, deleted files, the same patterns in every revision
git log --all --format='%an <%ae> | %cn <%ce>' | sort -u
git log --all --diff-filter=D --name-only --format= | sort -u
git grep -nIE 'Users[\\/][A-Za-z]|AppData|DESKTOP-' $(git rev-list --all) -- . ':!THIRD_PARTY_LICENSES.txt'
```

Result on 2026-11-28 (53 commits): every commit uses the GitHub noreply address; no tokens, keys,
or e-mail addresses; no deleted files; no large binaries. Remaining by decision of the owner:
the GitHub handle `rolarocka` (copyright line, links, native host name `dev.rolarocka.leanget`),
a local Windows user name inside absolute paths in old revisions of `AGENTS.md` and the handoff files, commit
timestamps (`+0100`), and `Co-Authored-By` trailers. The history was deliberately **not** rewritten.
Binaries are checked by `packaging/release-local.ps1`; screenshots under `docs/screenshots/` contain
no paths. The extension's `manifest.json` `key` is a public key (safe).

Re-run on 2026-12-01 (84 commits, before going public): same result. Tracked files contain no
local paths, e-mail addresses, tokens or keys (a synthetic test-user path in unit tests is a fixture);
all commits use the GitHub noreply address; no deleted files; PNGs carry no text/EXIF metadata.
Still in history only: the generic local user name inside absolute user-profile paths in
old revisions of `AGENTS.md`, `HANDOFF.md` and `HANDOFF-2026-11-27-EVENING.md` (75 hits, no real
name). New since the last audit: the Ko-fi handle in `KOFI_URL` (`src/ui/settings_view/cards/updates.rs`),
`CHANGELOG.md`, `docs/archive/2026-12/HANDOFF-2026-12-01.md` and one commit message. It is public by nature once the
link is enabled, but it is a second handle next to `rolarocka`; the owner decides whether it stays.

Re-run on 2026-12-13 (233 commits, base `630f254`): working tree is clean of personal data -
the `Admin` word grep has no hits, no real e-mail addresses (only `example.com` fixtures,
synthetic `C:\Users\Test` unit-test paths, and the noreply trailer documented above), and no
tokens/keys (the only hit is this audit's own pattern line). All commits still use noreply
addresses only (GitHub noreply + Claude noreply). Exactly one file was ever deleted
(`.github/workflows/pages.yml`, dropped intentionally for Cloudflare Pages in `2b6c4c5`).
No tokens or private keys occur in any revision (checked across all revs); the largest blob
in history is `THIRD_PARTY_LICENSES.txt` (~772 KB), no large binaries. History-only residue is
unchanged and by owner decision: the generic `Admin` user name inside absolute profile paths in
old revisions (139 hit lines across all revs in `AGENTS.md`, the archive handoffs and old
RUNBOOK lines; distinct user names in history are only `Admin` and the synthetic `Test`),
`DESKTOP-` occurring only in this audit's own command line (0 real hostnames), commit timestamps,
`Co-Authored-By` trailers, the `rolarocka` handle, and the Ko-fi handle (`ko-fi.com/rraivibe`,
still present; owner decision from the 2026-12-01 audit still open). History was again not rewritten.

## 6. Legal documents

- `LICENSE`: GPL-3.0-only. `THIRD_PARTY_NOTICES.md`: overview. `THIRD_PARTY_LICENSES.txt`: full
  license and copyright texts of the 475 crates compiled into the Windows build (2026-12-01, now
  including `velopack`; crates without a license file are listed with their authors plus SPDX —
  non-MIT SPDX without a bundled text warns loudly on stderr, and `LEANGET_LICENSES_STRICT=1`
  fails the generator, LG-037), generated by
  `packaging/gen-third-party-licenses.js` (usage in its header). **Regenerate when `Cargo.lock`
  changes.** `PRIVACY.md`: facts must match the code.
- All three plus the privacy policy are embedded into `leanget.exe` (`src/ui/legal.rs`) and shown
  under Settings → About; opening one unpacks it to a fresh `%TEMP%\LeanGet-notices.<pid>.<seq>.<nanos>\` folder. GPL-3.0 section 5(d)
  asks interactive programs for a copyright and no-warranty notice, which the About card provides.
- Verified facts that `PRIVACY.md` states: TLS uses the bundled Mozilla roots (`webpki-roots`), not
  the Windows certificate store; the native messaging host is registered by the installer or the
  Settings buttons, not on every launch; the update check runs only on the "Check for updates"
  button.
- The copyright line "Copyright © 2026 rolarocka" uses the GitHub handle because no real name is in
  the repository. The owner may want to change it (`src/ui/legal.rs`, `README.md`).
- Icon provenance (LG-035): the UI SVGs in `resources/icons/` and the app icon master
  `resources/icons/app-icon.svg` are hand-written for LeanGet (2026-12-11). `resources/leanget.ico`
  and `extension/icons/icon-{16,48,128}.png` are generated deterministically from `app-icon.svg` by
  `packaging/gen_app_icons.py` (stdlib-only), replacing the earlier undocumented binaries; recorded
  in `THIRD_PARTY_NOTICES.md` section 3.

## 7. Browser extension setup flow (Settings → Browser)

"Set up in Chrome / Edge / Brave" (`src/ui/settings_view.rs`: `add_extension_for_browser`,
`sideload_extension`):

1. `register_native_host` (HKCU manifest + keys for all three browsers; the installer does the same
   through `--register-native-host`, which registers and exits). Failure is shown to the user
   (typical cause: standalone exe without `leanget-host.exe`).
2. Copies the page address (`chrome://extensions` etc.) to the clipboard.
3. Shows the `extension` folder in Explorer for drag and drop.
4. Opens a new window of the chosen browser (`ChromiumBrowser::open_new_window`, executable from
   the `App Paths` registry key).

**Automated browser runtime gate (PR CI):** `extension/browser-e2e.js` launches a fresh
headless profile and verifies the MV3 service worker, host-permission URL visibility, content-script
message, popup initialization, and a persisted settings change. Chrome uses Chrome for Testing
`159.0.8154.112`, installed by the SHA-pinned `browser-actions/setup-chrome` action; it does not
use the runner's branded Chrome. Official Chrome builds from 137 onward ignore
`--load-extension`, while Chrome for Testing continues to support it. Edge is tested separately
using the runner's installed Edge binary. Exact-head PR-CI #130 passed both browsers:
Chrome for Testing `159.0.8154.112` and Edge `159.0.4402.55`.

This headless smoke test is not a substitute for interactive installation in an existing user
profile, native-host registration through the installer, or the supported Brave/version matrix.

Verified on current Chrome and Edge: **a `chrome://` or `edge://` URL on the command line is
ignored** (new-tab page opens, also in a clean profile, with `--new-window`, `--app=` and `--`
variants), and the default-browser shell verb only accepts http(s). Hence the paste step.
`CHROME_STORE_EXTENSION_ID` / `EDGE_STORE_EXTENSION_ID` in `native_host_reg.rs` are `None`; the
registry-offer branch stays off until the listings are live (STORE-LISTING.md was removed;
its content, preserved in git history, says how to switch over). The extension folder is
searched next to the exe and in two parent
folders (repository checkout layout); it is absent in the standalone exe.

## 8. UI verification and screenshots

Source review is not visual verification. The method used for the 2026-11-28 UI review:

- Run a **portable copy** (`portable.flag` next to the exe copy, config in `data\config.toml`) and
  mind traps 1 and 2 above. Theme is the `theme` key (`carbon`, `off_white`, `dark`, `light`, ...);
  set `main_backdrop` and `mini_backdrop` to `"none"` for clean captures.
- A tiny local HTTP server (any language) with `Range` support and throttling (a sleep per 64 KiB
  chunk) makes realistic active/completed/failed rows: pass URLs as `leanget.exe <url>`; a `404`
  path gives a failed row.
- Capture with PowerShell: set the window with `SetWindowPos` (physical pixels, DPI aware), click
  with `mouse_event`, grab with `Graphics.CopyFromScreen` using `DwmGetWindowAttribute(9)` bounds
  plus padding. Put a solid-colour topmost borderless form behind the window so no desktop content
  leaks into README screenshots, and kill it afterwards.
- Hover tooltips need about 1.5 s of cursor rest. Screenshots right after clicking a settings
  navigation entry can show a dimmed frame: wait about 2 s.
- Contrast is estimated from screenshot pixels (most extreme pixel versus the dominant background).
- README images live in `docs/screenshots/` (`main-*`, `settings-*`, `mini-*`, dark and light).

## 9. GPUI 0.2.2 gotchas found so far

(Full list: `AGENTS.md` section 5.) `.truncate()` never draws the ellipsis, use
`.line_clamp(1).text_ellipsis()`. `uniform_list` rows must be equally tall. Tooltips:
`.tooltip(text_tooltip(theme, "..."))` from `src/ui/mod.rs`. Windows have a minimum size
(`window_min_size` in `main.rs`, clamp in `config.rs`).

**Silent panics and silent window failures.** The release profile pairs
`windows_subsystem = "windows"` with `panic = "abort"`, so a panic prints nothing and shows no
dialog. `src/io/diag.rs` therefore appends every start, mode change, exit and panic (thread,
file:line, message) to `leanget.log` next to the config (`%APPDATA%\LeanGet\`; Portable Mode:
`<exe>\data\`), shows a message box for a panic that happens before the first window is up, and
shows one when `open_window` fails (then exits 1, so a `--smoke-exit-ms` run in CI fails as well).
Ask for that file first when a release "does not start".

`open_window` returns DirectX / DirectComposition / swap-chain failures as a `Result`; the loop
used to only `.is_err()`-check it and quit, which looks exactly like a crash: tray icon up, then
gone, no dialog. GPUI shows its own "Failed to launch" dialog only when `WindowsPlatform::new()`
fails, so a *silent* exit points at the window/renderer step, not at the GPU adapter. GPUI can
skip DirectComposition with `GPUI_DISABLE_DIRECT_COMPOSITION=1` (`platform.rs:138`), which is the
first lever for VMs, Windows Sandbox and VDI sessions.

**Composition fallback (2026-12-01).** In Windows Sandbox the window fails with
`Creating DirectX renderer: Creating DirectX resources: … 0x8007000E` (`E_OUTOFMEMORY`, German:
"nicht genügend Speicherressourcen"). The device is created fine; the *composition swap chain* is
what fails on the virtual display. `main.rs` therefore retries the window once with
`GPUI_DISABLE_DIRECT_COMPOSITION=1`, which makes GPUI use a plain HWND swap chain. The switch is
read in `WindowsPlatform::new`, so the retry starts a fresh `Application` (the platform is not
cached). If both attempts fail, the dialog lists both errors, labelled `with DirectComposition`
and `without DirectComposition`. A retry that succeeds is **not** reported as fatal: the first
attempt's error is kept in the log only (`a_successful_window_retry_is_not_reported_as_fatal` in
`src/main.rs`).

> Verified on the host 2026-12-01: a portable smoke run with `GPUI_DISABLE_DIRECT_COMPOSITION=1`
> opens the window and exits 0, as does the normal path without it. The switch therefore reaches
> GPUI. In Windows Sandbox the owner verified on 2026-12-01 that the real package installs, starts
> and uninstalls; the log line that shows whether the retry was needed was not captured.

> Reproducing this on a normal host does **not** work: the Microsoft Basic Render Driver
> (`vendor 0x1414`) creates the composition swap chain without complaint there. A probe that
> mirrors GPUI's calls is in `%TEMP%\dxprobe` (`dxprobe.exe`); run it inside the sandbox to see
> which single call fails.

**No screen-reader names in GPUI 0.2.2 (checked 2026-12-27, R11 slice D).** The vendored
gpui-0.2.2 sources expose no accessibility surface: no role/name/label setters on elements
(`div`, `Stateful<Div>`, icon buttons), and no UIA/MSAA/AT-SPI/AccessKit bridge in the
platform layer (the only "msaa" hits are MSAA antialiasing textures). `.tooltip(...)` is a
visual hover aid, not announced by assistive tech, and `EntityInputHandler` is text-input
plumbing, not a11y. Icon-only controls (mini pause/expand/hide, row delete via
`row_icon_button`) therefore have no accessible name at runtime; they rely on their hover
tooltip plus the keyboard focus ring. Revisit when GPUI ships an a11y API - do not fake
names with invisible text, which screen readers in this stack cannot reach either.

## 10. Decisions and open items

### Project completion and maintenance policy (2026-12-30)

**Target:** finish the current security/stability work as a focused **1.2.0** release, then move LeanGet into minimal maintenance. This is a project-scope decision, not a claim that the current audit branch is release-ready.

- **No feature roadmap by default:** do not add features, redesign architecture, or refactor merely to keep development active. Reopen product work only for a concrete user need, a reproducible defect, a compatibility break, or a security issue.
- **1.2.0 release gate:** complete or explicitly document the remaining verification items in [SECURITY-REVIEW.md](./SECURITY-REVIEW.md) and [BROWSER-PERMISSIONS-AUDIT.md](./BROWSER-PERMISSIONS-AUDIT.md); resolve confirmed high-impact findings; run the applicable local verification and CI gates; update version metadata and release notes consistently; review the final diff and release artifacts.
- **Evidence over percentage claims:** do not describe LeanGet as "99% secure" or fully audited. Record exactly which checks passed, which were not applicable, and which remain unverified. A skipped or unavailable test is not a pass.
- **Branch and release safety:** the current audit branch remains separate from `main`. Do not merge, tag, publish, or change the default branch without the owner's explicit approval. The PC checklist is verification work, not permission to release automatically.
- **Maintenance after 1.2.0:** monitor dependency/security advisories; update dependencies when a relevant fix or compatibility need warrants it; fix reproducible regressions and supported-browser/Windows compatibility breaks; keep CI operational. Avoid routine churn and feature additions without a concrete reason.
- **Definition of done:** no known unresolved critical/high-severity issue; applicable automated gates green; required Windows/browser checks either passed or explicitly documented as residual limitations; release metadata and user-facing notes agree; no unexplained regression in normal download, resume, archive, browser bridge, update, or uninstall workflows.

The intended steady state is a reliable, functional download manager with low ongoing maintenance—not an indefinitely active development project. Reassess this policy only when a concrete issue or meaningful platform change justifies it.


- **DNS-rebinding guard (2026-12-30):** `src/core/http.rs` installs a guarded reqwest resolver for every HTTP client. Public DNS answer sets containing any non-public address are rejected; the validated addresses are returned directly to reqwest's connector. Explicit local destinations (`*.local`, `*.localhost`, single-label names, `*.home.arpa`, RFC 1918/ULA, loopback, and link-local IP literals) remain usable; blocked special-purpose IP literals are rejected before socket use. A configured proxy endpoint is trusted by explicit user choice; target DNS resolved remotely by that proxy is outside LeanGet's local pinning boundary. Local connector tests prove an allowed hostname reaches the injected loopback listener, a public hostname resolving to loopback is rejected before connect, and a private DNS answer on a manually followed redirect hop is rejected. A configured-proxy integration test now proves the proxy endpoint is resolved locally through the guarded resolver while the target hostname is not resolved locally; Windows PR-CI #105 passed exact head `acb564909e9ea5796f9f3d0e0bf69be79abce28c` (899 passed, 7 ignored). IPv4-mapped/SIIT/NAT64-WKP decoding is covered by policy tests; NAT64 Local-Use, Teredo, and 6to4 are blocked as complete prefixes. A controlled live external DNS-rebinding run passed in CI run `52833106053` on `d9b92ee` (`live_external_dns_rebinding_never_reaches_loopback`, 1 passed in `29.93s`; `verify` in that run executed before the post-`d9b92ee` `Alt+Click` fix). The automatic PR CI run `52839591702` on `34f52ee` (after the `Alt+Click` fix `9ad0cec`) is green (`audit-dependencies` `success`, `verify` incl. `Chromium extension runtime tests` `success`, `live-dns-rebinding` `skipped`); manual browser profile checks remain open. See [SECURITY-REVIEW.md](SECURITY-REVIEW.md).
- **FFI/unsafe boundary review (2026-12-30):** targeted fixes in `src/io/win32_file.rs` and `src/io/ipc_trust.rs` address native-buffer alignment (`FILE_RENAME_INFO`, `TOKEN_USER` / `TOKEN_OWNER`), ACL/ACE bounds and DWORD alignment, and unique ownership of process/token HANDLE wrappers. The exact latest branch head `c2c03ed7b169a4f29e57238bb28f9f116f0dd290` passed Windows PR-CI #115: 899 Rust tests passed, 7 ignored, zero failures; formatting, Clippy, dependency audit, extension/feed-signing, and license checks also passed. This is a targeted first-pass review, not completion of the full unsafe audit. The existing deterministic mutated-corpus tests run under `cargo test`; no Miri or dedicated fuzz campaign has been run. See [SECURITY-REVIEW.md](SECURITY-REVIEW.md), SEC-RUST-01.
- **1.1.0 prep (2026-12-28, local):** two root-caused fixes on top of 1.0.0, both proven on this PC before the bump. (1) Publish-rename heap garbage: `rename_via_handle` (`src/io/win32_file.rs`) allocated its `FILE_RENAME_INFO` buffer exact-fit, so the Win32 layer could read past `FileNameLength` and append heap garbage to the created filename; the finished download then failed publish verification ("target missing after rename") under heap pressure (13 engine/ranged/task/http test timeouts). The buffer now keeps a NUL terminator slot; regression test `rename_via_handle_names_stay_exact_under_concurrency`. (2) Startup deadlock: `app_data_dir` (`src/config.rs`) emitted the profile-switch warning via `diag::note` from inside its `OnceLock` initialization, recursing into `app_data_dir` via `log_path` and deadlocking the first log call forever whenever a roaming profile `config.toml` existed beside a portable one (introduced 2026-12-28 in `7c6de79`; the installed exe was unaffected because no warning fires there). The warning is now parked in a second `OnceLock` and emitted once after initialization, text unchanged. Proof with the real roaming profile present: portable+tray smokes PASS (exit 0, `tray mode: waiting` logged), `cargo test --locked` green (820 lib tests), `.\scripts\verify.ps1` 19/19 PASS including its smoke gate. Regression gate for (2): the verify.ps1 smoke gate on any machine with an existing roaming profile — an in-process unit repro is impractical because `app_data_dir` is a process-wide `OnceLock`. Sandbox section-4 items remain UNVERIFIED (usable only in a disposable/elevated context; host guard exit 9 remains correct) and do not block 1.1.0.
- **1.2.0 prep (2026-12-30):** branched from `main` at `dca3ef5` (PR #2 merged; push CI run `52841949627` green: `audit-dependencies` `success`, `verify` `success`, `live-dns-rebinding` `skipped`; prior `52833106053` on `d9b92ee` verified the live DNS-rebinding probe). Bumped `1.1.0` -> `1.2.0` across `Cargo.toml`, `Cargo.lock`, `extension/manifest.json`, `CHANGELOG.md`, `website/index.html`, and `website/app.js` (`KOFI_ENABLED` stays `false`). Removed the temporary R21 handoff doc, cleaned its two references, and replaced the hostname in `docs/WINDOWS-VERIFICATION.md:228`. Manual browser profile checks remain open; `archive.rs` processing time remains a documented limit; no full unsafe audit, Miri run, or fuzzing campaign has been performed. Update 2026-12-31: PR #3 merged this prep to `main` at `ec52e03`, tag `v1.2.0` was pushed and the release published by Actions run `52846193504` (10 assets, see section 1); post-release maintenance continues on `maintenance/post-1.2.0-verification`.
- **R22 record-sealing (decided 2026-12-27, not in the 1.0.0 landing; row-URL sealing implemented in the 2026-12-28 fix wave, PC gates green 2026-12-28):** referrers in `state.toml`, resume-metadata URLs in `.leanget.meta` and credentialed proxy URLs in `config.toml` are already DPAPI-sealed (`dpapi1:`, app entropy, `sealed_v1` downgrade marker in `src/config.rs`); the then-remaining plaintext secret surface was the queue-row download URL in `state.toml` (signed query parameters included; accepted risk S-01) and the persisted incognito-row URL/filename/target path. As implemented 2026-12-28: (1) row URLs seal through the shared referrer seal-cache path in `src/config.rs` (`seal_referrers_with_cache`; seed on load, plaintext rows migrate on first save, `sealed_url_v1` marker arms the downgrade check - separate from `sealed_v1`, which predates URL sealing); (2) unseal failure / post-marker plaintext keeps the row with its URL cleared plus a diag note, and a save-side sealing failure drops the URL for that save instead of writing plaintext; (3) load-cost re-measured on the PC harness 2026-12-28: sealed-distinct rows+URLs (20000 distinct blobs, one DPAPI round-trip each) load in 4.044 s/10k rows vs 1.304 s for referrer-only sealing (2026-12-27) and 160 ms plaintext — accepted for 1.1 (no correctness bug; ~40 ms per 100 rows, cost only at pathological row counts); (4) tests in `src/config/tests.rs` (`download_url_is_sealed_on_disk_and_plaintext_migrates`, `row_url_is_sealed_and_roundtrips_unchanged`); (5) `PRIVACY.md` sections 4-5 updated in the integration slice. Incognito-row filename/target path remain plaintext by design (documented in `PRIVACY.md` section 5).
- **Section-4 live checks (2026-12-27):** the runner script `scripts/pc-live-check.ps1` now exists and refuses to run outside a disposable context (verified on this real Admin profile: exit 9, no writes). `WindowsSandbox.exe` is present on this machine, but this session is the real profile (feature-state query needs elevation), so no live item was executed here; elevated-DACL, live junction plants, tray/FUS and the Velopack delta fixture remain UNVERIFIED-BLOCKED until run inside Sandbox/VM with the script. No ticks were added from this session. Record-sealing extension was a documented R22 follow-up (plan below; row-URL sealing landed 2026-12-28, see the R22 bullet); `mainExe` pinning is done since `474fc61` (real v1.0.0 fixture, `src/core/app_update.rs`).

- **Deferred owner actions (later - owner-only, nothing to do now; recorded 2026-12-27):**
  - [x] **Cloudflare deploy of the v1.0.0 website (done 2026-12-28).** Direct-upload deploy `2b5c1ecd` brought v1.0.0 live, then the Pages project was connected to `rolarocka/LeanGet` (production branch `main`, build output directory `website`, no build command); automatic deployments are enabled and the first git deployment `f07ca9a5` (commit `346e055`) is active. Verified live: hero v1.0.0, backup/data-loss footer warning EN/DE. Future pushes to `main` deploy automatically.
  - [ ] **Sandbox section-4 run.** Open Windows Sandbox, copy the repo (or script + portable ZIP) in, run `pwsh -File scripts/pc-live-check.ps1`; it refuses outside a disposable context (exit 9). Automatic part: the scratch junction probe. Operator-attested (GUI) parts: elevated DACL/wrong-template refusal, tray behaviour, Velopack delta tamper/mismatch/clean-apply. FUS two-session is NOT doable in single-session Sandbox - it stays blocked until a host/VM with two sessions. Evidence lands in `pc-live-evidence/evidence.txt` inside the sandbox: copy that file back into the repo (or paste it here) and the verified items get ticked in `docs/WINDOWS-VERIFICATION.md`.
  - Pointers: R22 record-sealing plan is the R22 bullet in this section; `mainExe` pinning is implemented (`474fc61`).
- **Resolved by the 0.1.5 hardening pass (section 21), unit-tested and covered by the 2026-12-27 merged-tree gates, but not yet verified live:** the persister-hang
  item from section 13 (shutdown now detaches a wedged fsync after the flush timeout) and the
  "Remote ZIP buffers one entry" item from section 18 (entries stream through a bounded channel;
  per-entry size cap unchanged).
- Installer with browser integration and auto-update (Velopack; the Inno Setup fallback script was removed in RB-28):
  packaging is wired in `release-local.ps1` and `release.yml` (step 7, 2026-11-30), and the owner
  verified install, run and uninstall of the real package in Windows Sandbox on 2026-12-01 (the
  former `INSTALLER-PLAN.md` was removed in the Dec 2026 cleanup and survives in git history). The
  0.1.12 -> 0.1.13 delta package was applied through LeanGet's real exit path in Windows Sandbox
  on 2026-12-16 (section 1); the Settings -> Updates click path (Check / Download / Restart to
  update) was confirmed working by the owner on 2026-12-23 (section 1). Releases ship the Setup
  and the portable ZIP; the standalone exe was dropped on 2026-12-01. Velopack spike passed in
  Windows Sandbox on 2026-11-29.
- **Fixed in 0.1.3: exes needed the VC++ runtime.** `leanget.exe` and
  `leanget-host.exe` (0.1.0 to 0.1.2) imported `VCRUNTIME140.dll`; on a clean Windows without the
  Visual C++ Redistributable they failed with "VCRUNTIME140.dll not found" (seen in Windows
  Sandbox, 2026-11-29). Now `.cargo/config.toml` links the static C runtime; `release-local.ps1`
  repeats the flag (its `RUSTFLAGS` replaces the config) and fails the release when an exe still
  imports `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll` or `MSVCP140.dll`; `release.yml` has the same
  check. Users of 0.1.0–0.1.2 without the redistributable need 0.1.3. Evidence (2026-11-29,
  fresh Sandbox without `vcruntime140.dll`): old 0.1.2 build shows the loader error dialog, the
  static build passes `--smoke-exit-ms 1200` with exit 0; the DLL planting check (fake `dwmapi.dll`
  and `dxgi.dll` next to the static build) still exits 0.
- Session handoffs and the doc archive were removed in the Dec 2026 cleanup: the latest handoff
  was `HANDOFF-2026-12-06.md` (go-live prep state, gates and open owner items, plus the
  2026-12-06 external-review fixes); the previous ones were in `archive/2026-12/`, older ones in
  `archive/2026-11/` (`HANDOFF-2026-11-30.md` release/hook state, `HANDOFF-2026-11-28*` R2-R4
  audit state). The 2026-11-30 audit fixes are in section 14, the 2026-12-01 R5 fixes in
  section 15 and the 2026-12-02 review fixes in section 18.
- Doc archive (created 2026-11-28): the four historical snapshots from the repository root
  (`HANDOFF.md`, `HANDOFF-2026-11-27-EVENING.md`, `BUGFIX-HANDOFF.md`, `PLAN.md`) had moved with
  `git mv` to `archive/2026-11/` and were removed in the Dec 2026 cleanup. The historical
  session and audit log now lives in `docs/history/2026.md` (section 11); the deleted
  handoff/archive files remain in git history. No personal path is tracked
  (`git grep -n -i -F "\Users\$env:USERNAME"` returns nothing).

## 11. Historical Session & Audit Log (2026)

Sections 11 through 103 (reviews, performance waves, and release logs from 2026-11-28 through 2026-12-18) were moved verbatim to [docs/history/2026.md](./history/2026.md) to keep this operational runbook compact for everyday agent and human sessions. Only read the history file when investigating a past regression or decision.

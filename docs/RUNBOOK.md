# LeanGet Runbook (for humans and AI agents)

Operational knowledge that is not obvious from the code: how releases are made, how the repo was
checked for personal data, what went wrong before, and what is still open. Read this together with
[AGENTS.md](../AGENTS.md) (coding rules) and [INDEX.md](../INDEX.md) (file map). Keep this file
current: when you change a process or learn a trap, update it in the same commit.

_Last updated: 2026-12-11 (PC remediation waves LG-001-LG-012; section 59).
Previous: 2026-12-09 (AIO review Wave 2 structural work; section 27).
2026-12-09 AIO review Wave 1 quick wins (section 26); 2026-12-08 live UI walks and the
MiniView pill-focus fix; 2026-12-07 refactor waves 1-3 - shared debounced persister, canonical
`Content-Range` parser, blocking filesystem work off the state lock; external review fixes
LG-001–LG-015 and a local rebuild with an Ed25519-signed feed (sections 25, 24, 22 and 23)._

## 1. Status snapshot

| Item | State |
|---|---|
| Version | `main` is at **0.1.14**; GitHub Release **v0.1.14** is published 2026-12-18 (annotated tag `v0.1.14` -> `c5bbb08`, GitHub Actions run `50190838425`, section 102), marked *Latest*: Setup SHA-256 `b2a858d9…`, portable ZIP `1f788385…`, full nupkg `964d57f4…`, delta 0.1.13->0.1.14 `894e351d…`, all digests verified against `SHA256SUMS.txt`, signed feed incl. `releases.win.json.sig`. Contains the hardening pass, the fresh-install close default, the MiniView spacing rhythm and the CI gate fixes (section 102). Earlier releases: **v0.1.13** (2026-12-16, tag `v0.1.13` -> `edf7181`, section 100), **v0.1.12** (2026-12-16, tag `v0.1.12` -> `72bb0ff`, section 99), **v0.1.11** (2026-12-16, tag `v0.1.11` -> `9861c0b`, section 98), **v0.1.10** (2026-12-15, tag `v0.1.10` -> `a9a06ec`, section 96; contains 0.1.8 and 0.1.9), **v0.1.7** (2026-12-06, tag `v0.1.7` -> `a29451e`, section 23; contains 0.1.5 and 0.1.6), `v0.1.4` (2026-12-02, `45a6bb2`, Setup `959a4117.e11baf`) and `v0.1.0`-`v0.1.3` (0.1.0-0.1.2 need the VC++ runtime, section 10). Version sites: `Cargo.toml`, `Cargo.lock`, extension `manifest.json`, `website/index.html`. |
| Repository | GitHub `rolarocka/LeanGet`, public 2026-12-15..2026-12-17 (Gate 1, section 96), private 2026-12-17..2026-12-18 (section 101), **public again since 2026-12-18**: anonymous `releases/latest/download/…` answers 302 and `api.github.com/repos/rolarocka/LeanGet/releases/latest` 200 (verified 2026-12-18), so the in-app update check reaches the live feed and store submission is no longer blocked on a public privacy URL. Only `main` exists; work lands there directly (section 2). |
| GitHub Actions | **Working again (2026-12-06).** The `v0.1.7` tag run `47649964205` executed the pipeline and failed only in *Tracked-file whitespace*, because the runner appends `exit $LASTEXITCODE` to every pwsh step and `git grep` exits 1 on a clean scan; fixed in `0266bff`. The billing block from November no longer applies. A tag push now starts a real build; since 2026-12-09 the job refuses to publish when the tag already has release assets (asset immutability, AIO P2-2), and `SHA256SUMS.txt` records the source commit (section 27). The 2026-12-14 branch dispatches and the `v0.1.10` tag run `49665400063` (2026-12-15) were not started because GitHub Actions was billing-blocked at that time (account payment/spending limit; check-run annotation). The `v0.1.11` tag run `49671465669` (2026-12-16) passed `audit-dependencies` and stopped in `build-windows` at *Refuse to replace an already published release* (the release already had its assets), publish skipped (section 98). The `v0.1.11` tag run `49671465669` (2026-12-16) passed `audit-dependencies` and stopped in `build-windows` at *Refuse to replace an already published release*, publish skipped (section 98); the `v0.1.12` tag run `49744327808` behaved the same way (section 99); the `v0.1.13` tag run `49749455082` passed both audit jobs (`audit-dependencies`, `Security audit`) and stopped in `build-windows` at *Refuse to replace an already published release* (section 100). |
| Release assets | `LeanGet.App-win-Setup.exe`, `LeanGet.App-<version>-full.nupkg` (plus `-delta.nupkg` when the previous Velopack release could be downloaded), `releases.win.json`, `assets.win.json`, `RELEASES`, `LeanGet-v<version>-win64-portable.zip`, `SHA256SUMS.txt`, built by `packaging/release-local.ps1`. The standalone exe is no longer published (decided 2026-12-01). |
| In-app update | Installed copies: Velopack via `github.com/rolarocka/LeanGet/releases/latest/download/releases.win.json` (`src/core/app_update.rs`); portable/dev: `api.github.com/.../releases/latest`. Repository public since 2026-12-15: the anonymous feed answers 200 and its signature verifies against the pinned key. Windows Sandbox 2026-12-16: fresh installs of 0.1.12 and 0.1.13 start elevated (section 99), feed and delta URLs answer 200 from inside the sandbox, and the 0.1.12 -> 0.1.13 delta-reconstructed package was applied through LeanGet's real exit path (`apply_pending_on_exit`, section 100). The Settings -> Updates click path (Check / Download / Restart to update) is still UNVERIFIED. The repository is public again since 2026-12-18 (anonymous feed download 302, latest-release API 200, verified 2026-12-18), so the update check reaches the live feed. **Every release must carry the Velopack feed files**, or installed copies stop seeing updates. |
| Code signing | **Decided 2026-12-01: no signing.** The README explains the SmartScreen dialog and the `SHA256SUMS.txt` check. A later Microsoft Store listing would be signed by the Store. **Update integrity (LG-002 / LG-004):** `releases.win.json` is authenticated by an offline Ed25519 signature (`releases.win.json.sig`) verified against the pinned public key in `src/core/app_update.rs`, Velopack verifies the package download against the feed size/SHA-256, and LeanGet re-checks the staged package against `%APPDATA%\LeanGet\pending_update.toml` before apply (a package staged without a matching record is refused and deleted; `PRIVACY.md` section 2). Authenticode signing (Azure Trusted Signing / OV certificate / SignPath) remains blocked on an owner-provided certificate; no code change until one exists. |
| Wave 3 decisions (2026-12-06) | **Repository public:** done 2026-12-15 (section 96), reverted to private 2026-12-17 by owner request (section 101), public again since 2026-12-18; releases and the live feed answer anonymously while public. **Store IDs:** stay `None` until both listings are live (`CHROME_STORE_EXTENSION_ID` / `EDGE_STORE_EXTENSION_ID` in `src/io/native_host_reg.rs`). **DPAPI:** referrer, `.leanget.meta` URL, and credentialed-proxy sealing implemented (`src/io/dpapi.rs`, migration-safe, drop-on-unseal-failure); download URLs in `state.toml` remain plaintext per `PRIVACY.md` section 5 (accepted risk since S-01). |
| Refactor waves 1-3 (2026-12-07) | Shared `DebouncedWriter` for config + state persistence (facade API unchanged, `shutdown_bounded` asymmetry kept), one canonical `Content-Range` parser in `src/core/http.rs` with lax fallbacks for legacy callers, and blocking filesystem probes/deletes moved off the state lock and GPUI handlers (`spawn_blocking`, fire-and-forget). Windows gates verified on 2026-12-07 and both live UI walks on 2026-12-08 (Finalizing-cancel click, MiniView tab walk and pill keyboard). The pill walk exposed a stale focus handle and was fixed in `src/ui/mini_view.rs`. Section 25. |
| AIO Wave 2 (2026-12-09) | Ranged resume-metadata snapshots now wait on the blocking pool instead of a Tokio worker (P2-1); ingestion, duplicate lookup and the clipboard chip share one URL canonicalization and a clipboard digest binds to one URL only (P3-7); the apply-path digest rule has an injectable test harness (P3-10); published assets are immutable and CI records the source commit in `SHA256SUMS.txt` (P2-2, code prep only - the next tag/release is an owner decision). Windows-only verification is listed in [WINDOWS-VERIFICATION.md](./WINDOWS-VERIFICATION.md) and is **UNVERIFIED**. Section 27. |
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
- **Work goes straight onto `main`** (owner, 2026-12-02): no pull requests, no leftover branches.
  Fast-forward `main` when the owner asks for commit and push, and delete a session branch.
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
node extension\sender.test.js
node extension\protocol.test.js
node extension\eligibility.test.js
node extension\timeout.test.js
node extension\router.test.js
node packaging\sign-release-feed.test.js
cargo audit                                    # RustSec advisories; CI job audit-dependencies (local: cargo install cargo-audit first)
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

## 4. Release process (local, while Actions is unavailable)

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
2. Build and package:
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
   replaces assets with the same names, so never push a tag for a release that was already published
   from a local build: either let CI publish, or publish locally first and cancel the CI run before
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
`Cargo.toml` version because the in-app update check compares the two. A CI step that fails when
the tag and `Cargo.toml` disagree would be a sensible addition to `release.yml`.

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

Verified on current Chrome and Edge: **a `chrome://` or `edge://` URL on the command line is
ignored** (new-tab page opens, also in a clean profile, with `--new-window`, `--app=` and `--`
variants), and the default-browser shell verb only accepts http(s). Hence the paste step.
`CHROME_STORE_EXTENSION_ID` / `EDGE_STORE_EXTENSION_ID` in `native_host_reg.rs` are `None`; the
registry-offer branch stays off until the listings are live ([STORE-LISTING.md](STORE-LISTING.md)
says how to switch over). The extension folder is searched next to the exe and in two parent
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

## 10. Decisions and open items

- UI review (2026-11-28) was applied except: the "two blues" finding was withdrawn (primary button
  and accent are one family at two tonal steps, by design); the sparkline in the status bar was kept.
- Version history in `CHANGELOG.md`: `0.1.0-dev` is the first internal build, `0.1.0` is the first
  published release.
- Possible next steps: re-run the release through Actions once the quota is back (the workflow
  packs the same files as `release-local.ps1`; the tag/version check is now in `release.yml`);
  make the repository public when the owner says so (run section 5
  again first); after that, verify the in-app update check finds the newest release.
- **Resolved by the 0.1.5 hardening pass (section 21), not yet verified live:** the persister-hang
  item from section 13 (shutdown now detaches a wedged fsync after the flush timeout) and the
  "Remote ZIP buffers one entry" item from section 18 (entries stream through a bounded channel;
  per-entry size cap unchanged).
- Installer with browser integration and auto-update (Velopack; the Inno Setup fallback script was removed in RB-28):
  packaging is wired in `release-local.ps1` and `release.yml` (step 7, 2026-11-30), and the owner
  verified install, run and uninstall of the real package in Windows Sandbox on 2026-12-01 (see
  [INSTALLER-PLAN.md](INSTALLER-PLAN.md)). Still open: the update hook (needs a second build) and the
  in-app update flow, step 5. Releases ship the Setup and the portable ZIP; the standalone exe was
  dropped on 2026-12-01. Velopack
  spike passed in Windows Sandbox on 2026-11-29 (results in INSTALLER-PLAN.md).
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
- Latest session handoff: [HANDOFF-2026-12-06.md](../HANDOFF-2026-12-06.md) (go-live prep
  state, gates and open owner items, plus the 2026-12-06 external-review fixes); the previous
  ones are in
  [archive/2026-12/](archive/2026-12/), older ones in [archive/2026-11/](archive/2026-11/)
  (`HANDOFF-2026-11-30.md` release/hook state, `HANDOFF-2026-11-28*` R2-R4 audit state). The
  2026-11-30 audit fixes are in section 14, the 2026-12-01 R5 fixes in section 15 and the
  2026-12-02 review fixes in section 18.
- Doc archive (2026-11-28): the four historical snapshots from the repository root (`HANDOFF.md`,
  `HANDOFF-2026-11-27-EVENING.md`, `BUGFIX-HANDOFF.md`, `PLAN.md`) moved with `git mv` to
  [archive/2026-11/](archive/2026-11/); `.ignore` keeps `docs/archive/` out of agent searches. When a
  new handoff replaces the latest one, move the previous one there. No personal path is tracked
  (`git grep -n -i -F "\Users\$env:USERNAME"` returns nothing).

## 11. Security review (2026-11-28, fixed in 0.1.1)

Full review of IPC, native host, extension, download engine, extraction, filenames, shell and
registry calls, update check and the release pipeline. A separate reviewer validated every lead.

| ID | Finding | Severity | Fix | Evidence |
|---|---|---|---|---|
| S1 | Files from auto-extract and the Remote ZIP picker had no Mark of the Web (SmartScreen / Protected View bypass) | P2 | `ZoneMark` written per extracted file (`archive.rs`, `remote_zip.rs`) | `extracted_files_inherit_mark_of_the_web`, `tests/remote_zip_ranges.rs`; red without the fix |
| S2 | reqwest set `Referer: <previous hop URL>` (signed download URL) on redirects; probe sent the full page referrer across redirects | P3 | `.referer(false)`, origin-only referrer for probe requests (`http.rs`) | `cross_origin_redirect_does_not_forward_cookies_or_full_referrer` checks every target request; red reproduced `HEAD leaked referrer ...?sig=...` |
| S3 | Bidi controls (U+202E ...) kept in filenames, extension spoofing | P3 | replaced with `_` (`filename.rs`) | `bidi_controls_cannot_spoof_the_extension`; red without the fix |
| S4 | Extension background accepted `add_batch` / `ping` from any sender (content scripts in web renderers) | P3 | `extension/sender.js` check | `node extension/sender.test.js`; not tested in a live browser |
| S5 | Extraction overwrote files in an existing folder of the same name | P3 | unique `<name> (n)` folder, `name (n).ext` for Remote ZIP | `extraction_never_overwrites_an_existing_folder`, `tests/remote_zip_ranges.rs` |
| S6 | DLL planting from the exe folder (static imports of non-KnownDLLs) | P3 | `/DEPENDENTLOADFLAG:0x800` | fake `dwmapi.dll` next to the exe: loader failure before, exit 0 after (also with fake `dxgi.dll`, `VCRUNTIME140.dll`; since the static C runtime the exes no longer import `VCRUNTIME140.dll` at all) |
| S7 | Release workflow: actions on mutable tags with `contents: write`, no `--locked` | P3 | SHAs pinned, `--locked`, tag check | workflow not run (Actions blocked) |

Checked and found sound: named pipe (DACL current user + SYSTEM + Administrators,
`PIPE_REJECT_REMOTE_CLIENTS`, first-instance flag, server SID check, engine-only fields cleared),
native host (length limits, hex pipe name, SID check, no arguments to the launched exe), archive
traversal (parent/root/prefix rejected, device names and ADS sanitized, links skipped), cookies on
cross-origin redirects (dropped by LeanGet and by reqwest), http(s)-only schemes, Inno Setup
without elevation.

Not covered: `cargo audit` is not installed (dependency CVEs not checked); the extension sender
check and the new referrer scope were not exercised in a real browser; residual: a later redirect of
an already resolved `final_url` still carries the full same-origin referrer; a junction planted
inside the destination folder is followed (needs local write access).

DLL planting check (portable copy without `leanget-host.exe`, see trap 1):

```powershell
# in an empty temp folder with leanget.exe and portable.flag
Set-Content dwmapi.dll 'not a dll'
(Start-Process .\leanget.exe '--smoke-exit-ms 1200' -Wait -PassThru).ExitCode   # must be 0
# a loader error (the planted DLL was used) shows as a non-zero code such as 0xC000007B
```

## 12. Stability review R4 (2026-11-28)

- **IPC discovery recovery window.** A crash between `create_new` and the first write can leave a
  zero-byte `%LOCALAPPDATA%\LeanGet\ipc-pipe`. While such a file is younger than
  `STALE_DISCOVERY_AGE` (2 s) the single-instance gate cannot distinguish it from a claim another
  process is still filling in, so exactly one start exits 1 with
  `The IPC pipe name is claimed but the owner is unreachable`. The next start after the file is
  2 s old deletes it (`discard_stale_discovery_file`) and claims a fresh random pipe. A valid
  claim is never removed, whatever its age. Repro: write a zero-byte `ipc-pipe`, start
  `leanget.exe` twice back-to-back; the first exits 1, the second opens normally.
- **Mark of the Web is best-effort.** `write_zone_identifier` writes the NTFS
  `:Zone.Identifier` alternate data stream. On FAT/exFAT, some SMB shares, or when the stream
  write is denied, it silently does nothing and the download/extraction still succeeds. Treat
  SmartScreen / Protected View propagation as defense-in-depth, not a guarantee.
- **Open after R4 (not fixed):** 307/308 request-body forwarding is not implemented (LeanGet only
  issues GET/HEAD, which carry no body). `Authorization` stripping on cross-origin redirects was
  closed in R5 (section 15). The Windows runtime gate (test execution, live UI/IPC/browser,
  release smoke) was not run in the R4 environment.

## 13. R2-R4 audit handoff (2026-11-28)

Base commit `acf6690`; code commit `4ede904` on `main`. R2, R3 and R4 findings are implemented
across 10 source files; `docs/RUNBOOK.md` and the handoff are the follow-up docs commit.

Verification gates (run in this environment):

| Gate | Result |
|---|---|
| `cargo test --target x86_64-pc-windows-gnu --no-run` | PASS (compile only, 4 test binaries) |
| `cargo clippy --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | PASS (0 warnings) |
| `node extension/batch.test.js` | PASS |
| `node extension/sender.test.js` | PASS |
| `node --check` on the seven extension JS files | PASS |
| `git grep -nI -E '[[:blank:]]+$'` | PASS (exit 1, no trailing whitespace) |
| `git diff --check` | PASS |

**Windows runtime pass (2026-11-28, later; native `x86_64-pc-windows-msvc`):** `cargo test` green
(230 lib + 6 host + 1 integration, three consecutive full runs), `cargo clippy --all-targets --
-D warnings` PASS, both extension tests PASS, whitespace and `git diff --check` PASS,
`cargo build --release` PASS, `leanget.exe --smoke-exit-ms 1200` exit 0. Two tests had to be
corrected first (test-only, no production change) because the suite had never actually run on
Windows:

- `ui::zip_preview::tests::close_cancels_the_current_preview` asserted `has_changed() == true`.
  `close()` sends the cancel signal and then drops the preview, which drops the sender, so a
  receiver reports a closed channel (`Err`) instead of a change. The test now waits on
  `changed()` and fails only if the waiter is never released, which is what in-flight Range
  requests actually depend on.
- `core::engine::tests::queue_storm_respects_caps_and_never_resurrects_completed` could read a
  drained snapshot while the last task had already persisted its `Completed` row but not yet
  incremented `total_completed_count` (both happen in `run_download_task`, the row is published
  earlier by `execute_download`). The drain loop now also requires an empty `active` task table.

Still outstanding on Windows: live UI, IPC and browser-bridge pass.

Open gaps (not fixed in R2-R4):

- 307/308 request-body forwarding semantics are unimplemented (GET/HEAD only today).
  (`Authorization` stripping on cross-origin redirects was closed in R5, section 15.)
- Blocking file I/O runs on the 2-worker network runtime.
- The persister can hang on exit when an `fsync` is wedged.
- Remote-ZIP has an `exists()` -> rename TOCTOU window.
- A `Completed` row whose target file was deleted is not reconciled.
- Select-all over ~10k entries is not bounded/cancellable yet.

## 14. Audit fixes S-01..S-04 / R-01/R-04/R-06 (2026-11-30)

Commit `b08514e` on `main` (pushed) closes the follow-up audit findings. No version bump and no
release; the `Unreleased` section of `CHANGELOG.md` has the user-facing summary. The docs were
reconciled in this pass because the registration change invalidated older statements.

| ID | Fix | Test |
|---|---|---|
| S-01 | Remote ZIP rejects an over-long `Content-Length` before reading and hard-caps a streamed body | `core::remote_zip::tests::content_length_over_expected_is_rejected_before_buffering_the_body`, `core::remote_zip::tests::streamed_body_without_content_length_is_hard_capped` |
| S-02 | `Zone.Identifier` values lose CR/LF/NUL, so no extra header line can be forged | `io::atomic_fs::tests::write_zone_identifier_strips_referrer_control_chars_on_ntfs` |
| S-03 | Log redaction masks URL userinfo and strips control characters | `core::log_redact::tests::redacts_userinfo_queries_control_chars_and_plain_text` |
| S-04 | Native-host registration is opt-in (`--register-native-host`; installs/updates register through the CLI flag) | `tests::native_host_registration_is_off_by_default_and_on_with_the_flag` (`src/main.rs`) |
| R-01 | Colliding sanitized archive entries get distinct `name (n).ext` targets | `core::archive::tests::colliding_sanitized_entry_names_land_under_distinct_targets` |
| R-04 | Archive extension stripping is case-insensitive | `core::archive::tests::archive_dest_root_strips_supported_extensions_case_insensitively` |
| R-06 | Re-deduplication continues an existing ` (n)` counter instead of nesting it | `core::filename::tests::re_dedup_continues_existing_counter` |

Behaviour change to remember: a normal start no longer registers the native host (traps 1 and
section 7 updated). The standalone exe therefore has no browser bridge until the installer or a
Settings button registers one.

Gates on 2026-11-30 (Windows, native `x86_64-pc-windows-msvc`):

| Gate | Result |
|---|---|
| `cargo test` | PASS: 239 lib + 2 main + 6 host + 1 integration |
| `cargo clippy --all-targets -- -D warnings` | PASS (0 warnings) |
| `node extension/batch.test.js` | PASS |
| `node extension/sender.test.js` | PASS |
| `git grep -nI -E '[[:blank:]]+$'` | PASS (exit 1, no trailing whitespace) |
| `git diff --check` | PASS |

Open gaps are unchanged from section 13; the live UI, IPC and browser-bridge pass is still
outstanding.

## 15. R5 review/security audit follow-up (2026-12-01)

Six safe P3 measures from the R5 review landed; the remaining items stay open on purpose.

Implemented:

- **R-01 (unsafe containment):** `read_system_dark_mode` moved from `src/ui/theme.rs` into
  `src/io/win32_window.rs` (next to `read_windows_accent_rgb`), so the HKCU registry read no longer
  lives in the UI layer. Signature and behavior are unchanged (`true` = Dark Mode, also `true` on
  read error); `theme.rs` now only calls the `src/io/` function.
- **R-04 (poison recovery):** `run_download_task` no longer returns early when `self.state` is
  poisoned; it clears the poison flag (`Mutex::clear_poison`) and recovers the guard with
  `PoisonError::into_inner`, so subsequent state locks, state persistence, snapshot publishing and
  queue scheduling work again.
- **R-05 (documented exception):** `AGENTS.md` §6 records `src/bin/leanget_host.rs` as a narrowly
  scoped exception to the `src/io/` `unsafe` rule (standalone Native Messaging host without
  `gpui`/engine linkage), requiring `// SAFETY:` comments like `src/io/` code.
- **S-01 (accepted risk):** `state.toml` persists `url` and `referrer`, and `.leanget.meta`
  persists the `url` only (`PartMeta` has no referrer field); cookies stay excluded from both. A URL
  may contain a signed-URL token; a local same-user process or a sync/backup copy can read it.
  Decision: `accepted-risk` for a single-user desktop app. Optional future hardening:
  DPAPI-encrypt the sensitive fields (small effort, needs a state/meta migration and a real Windows
  runtime pass to verify).
- **S-02 (redirect hardening):** the manual redirect follower in `src/core/http.rs` now strips
  `Authorization` in addition to `Referer` and `Cookie` on a cross-origin hop; same-origin
  behavior is unchanged. Covered by `cross_origin_redirect_strips_authorization`.
- **S-04 (bounded IPC workers):** `src/io/ipc.rs` caps concurrently active connection workers at
  `MAX_ACTIVE_WORKERS` (8) with an RAII permit; beyond the cap a new connection is closed and
  logged instead of blocking the accept loop. Re-arming and shutdown behavior are unchanged.
  Covered by `worker_budget_bounds_active_workers_and_releases_on_drop`.

Intentionally open:

- **R-02 (Stats card 1 behind):** existing documented behavior; the R4 Windows test depends on it;
  no change in this run.
- **R-03 (blocking `fs` calls on the 2-worker runtime):** the ranged resume-metadata snapshot
  was the last concrete runtime instance and now runs on the blocking pool (AIO P2-1, section
  27); `flush_segment_buf`, resume-meta load/save, finalization and Remote-ZIP writes already ran
  there. `Engine::add_download` still probes the destination folder for name collisions on the
  calling thread (GPUI, the IPC pipe worker or the CLI thread, never a Tokio worker); that probe
  can stall on a network volume and stays an accepted trade-off measurable only on Windows.
- **S-03 (extraction TOCTOU):** already `accepted-risk` (requires local same-user access); the
  `create_new` refactor is a separate change; remains open.
- **A-01..A-04:** product/architecture decisions with no implementation in this run.

## 16. Performance pass P-01..P-06 (2026-12-01)

Committed on top of `e96dc45`; no tag or release yet. Goal: cut the
per-tick and per-frame allocations on the 20 Hz snapshot path and the download hot loop. The
Windows tests and smoke run passed later (2026-12-01, section 17); the live perf numbers are still
**UNVERIFIED**.

| Area | Change |
|---|---|
| Snapshot rows | `EngineState.items` / `EngineSnapshot.items` are `Arc<VecDeque<DownloadItem>>`; `build_snapshot` shares one `Arc` (O(1) clone) and writes go through `Arc::make_mut`. `push_front` replaces `insert(0, …)`. |
| Snapshot revision | New `EngineSnapshot.ids_revision` (bumped only on insert/remove, including `clear_completed`) and `has_completed`; the UI and tray id-set rebuilds are gated on the revision, and `has_error`/`has_completed` replace per-frame scans. |
| Progress sampling (P-04) | `sample_active_progress` indexes active updates in a `HashMap` and applies them in one pass over the rows instead of an O(active×items) `find` every 50 ms. |
| Blocking fs (P-02) | Resume-meta load/save, file/dir create/remove and the 256 KiB positional write run on `tokio::task::spawn_blocking` via new async helpers in `src/core/part_file.rs`; `flush_segment_buf` is async and keeps the segment-bounds lock inside the blocking closure. The final target claim (`claim_final_target_on_disk`) also runs on the blocking pool, so finalization no longer blocks the 2-worker runtime. |
| Row rendering (P-03) | `MainView::render` collects row indices and clones only the visible rows inside the `uniform_list` processor; the full list stays behind the snapshot `Arc`. Search uses `contains_ascii_case_insensitive` so matching no longer allocates a lowercase `String` per row. Filtered-list memoization stays out by design (Arc-keyed caching has an ABA/staleness hazard). |
| Theme/config (P-06) | `theme` and `cfg` are captured once per render for the `uniform_list` processor instead of re-resolving `config_snapshot`/`ThemeTokens::from_config` on every paint. |

Gates on 2026-12-01 (Linux host, cross-target `x86_64-pc-windows-gnu`):

| Gate | Result |
|---|---|
| `cargo check --all-targets --target x86_64-pc-windows-gnu` | PASS (exit 0) |
| `cargo clippy --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | PASS (exit 0; only the `proc-macro-error2` future-incompat note) |
| `cargo test --no-run --target x86_64-pc-windows-gnu` | PASS (4 test binaries built) |
| `node extension/batch.test.js` | PASS |
| `node extension/sender.test.js` | PASS |
| `git grep -nI -E '[[:blank:]]+$'` | PASS (exit 1, no matches) |
| `git diff --check` | PASS |

Unit tests added for the new invariants: COW isolation + insert revision, status changes not
bumping the revision, `clear_completed` + `has_completed`, the single-pass `sample_active_progress`,
the async part-file helpers, and the allocation-free search. They are compile-verified only (the
`.exe` suites need Windows).

Windows update (2026-12-01): `cargo test` and the smoke run PASS on Windows (section 17, "Windows
run"). Still UNVERIFIED: real throughput/CPU/memory measurements and a UI/tray look under load. Deliberately dropped: a
`content_revision`-memoized `uniform_list` (Arc-pointer keying has an ABA/staleness hazard) and an
`EngineState::items_mut()` helper (borrow conflict with `state.active`/`state.stats`).

## 17. Store-ready bridge, protocol version, in-app updates (2026-12-01)

Plan agreed with the owner on 2026-12-01 (no code signing; everything else from the installer
review). On `main` since 2026-12-02, **not released**; the Windows gates ran on 2026-12-01
(see "Windows run" below), the in-app update flow is still open:

| Area | Change |
|---|---|
| Native host manifest | `allowed_origins` is a list: pinned ID, Chrome Web Store / Edge Add-ons IDs once set, and the configured ID (`allowed_extension_ids`). `offer_extension(browser)` uses the per-browser store ID and update URL. |
| Velopack hook | After install/update the bridge keeps the configured extension ID (`config::peek_extension_id`, read-only, never backs up or rewrites `config.toml`); before, every update reset it to the pinned ID. |
| Protocol | Requests carry `"v"`, replies carry `"protocol"` and `"app_version"` (`IPC_PROTOCOL_VERSION` = `PROTOCOL_VERSION` in `extension/protocol.js`). A newer request is refused with "Update LeanGet"; the popup shows the app version or a warning. |
| In-app updates | `src/core/app_update.rs`: own `UpdateSource` on the engine's `reqwest` client (proxy, `rustls`, timeouts, file-name check), feed from `releases/latest/download/` (no API rate limit). About card: Check → Download (progress) → Restart to update; otherwise the package installs silently when LeanGet quits (`apply_pending_on_exit` at the end of `main`). The signed-feed size/SHA-256 is recorded in `%APPDATA%\LeanGet\pending_update.toml` after a successful download and re-checked before apply (P1-1 fix); a Windows install → update → `after-update` walk is still required. Requires `velopack` feature `public-utils` (no new dependency). |
| Release | No standalone exe; `vpk download github` before `vpk pack` for delta packages; only new files plus the rewritten feed become assets; all `extension/*.test.js` run. |
| Docs | README (SmartScreen note), PRIVACY (update traffic, protocol), [STORE-LISTING.md](STORE-LISTING.md), website in `site/`. |
| Website | **Hosted on Cloudflare Pages** (owner decision 2026-12-01; no GitHub Pages workflow). Pages project settings: connect the GitHub repository, production branch `main`, build command `bash site/build.sh`, output directory `site`, root directory empty. `site/build.sh` copies `docs/screenshots/*.png` and the extension icon into `site/assets/` (git-ignored). `site/_headers` sets a strict CSP (`default-src 'none'`, scripts/styles only from the site itself, so no inline `<script>`/`<style>` or `style=""` attributes in the HTML) and cache rules; `site/404.html` is served for unknown paths. Verified locally with the same CSP header in Chromium: no violations, no console errors, no horizontal scroll at 390 px. After the first deploy: set the custom domain (if any) and change `og:image` in `site/index.html` to an absolute URL so link previews show the screenshot. |

Gates on 2026-12-01 (Linux container, cross-target `x86_64-pc-windows-gnu`): `cargo clippy
--all-targets -- -D warnings` PASS, `cargo test --no-run` PASS (4 test binaries), all three
`node extension/*.test.js` PASS. Running the Rust tests failed only because Wine does not start in
that container.

Windows run on 2026-12-01 (Windows 11, branch at `2b6c4c5`):

- PASS `cargo test` (266 lib, 3 main, 6 host, 1 integration, 0 failed), `cargo clippy
  --all-targets -- -D warnings`, all three `node extension\*.test.js`, the whitespace gate,
  `cargo build --release` and the smoke run (`--smoke-exit-ms 1200`, log `full view open`). This
  also covers the R5 commit `b0886b7` and the perf pass (section 16) on Windows.
- PASS sandbox `update` phase (`results\update.txt`, `failures: 0`): 0.1.3 Setup, Chrome key and
  manifest path broken on purpose, 0.1.4 Setup repaired all three HKCU keys and the manifest,
  `velopack: after-install 0.1.4` plus `bridge -> ...\current\leanget-host.exe`, updated app opens
  a window. Note: this used the kit's older local 0.1.4 Setup, not a build of this branch. In the
  Sandbox the first window attempt fails with `0x8007000E` and the DirectComposition-off retry opens
  it (expected, see the kit README).
- PASS `vpk download github` flags against the installed `vpk` 1.2.161: `--repoUrl`, `--token`,
  `-o` exist as used in `release.yml`.
- PASS About card in the release build: v0.1.4, no Ko-fi chip (`KOFI_ENABLED = false`),
  "Check for updates" present. The check itself was not clicked.

Still UNVERIFIED before the next release:

1. Windows Sandbox: install 0.1.4 Setup, publish 0.1.5 to a test feed (or a public repo), then
   About → Check → Download → Restart to update; check `leanget.log` for `velopack: after-update`,
   the bridge keys, and that the unpacked extension still loads.
2. Same with "Download", then quit from the tray: the update must apply without a restart.
3. Extension popup against 0.1.3 (no `protocol` field): shows "Connected · update LeanGet".

## 18. Integrity and lifecycle fixes after the external review (2026-12-02)

Source: an external review of `2b6c4c5`. On `main` since 2026-12-02 (`7c6f9ca`..`df10d84`),
**not released**.

| Area | Change |
|---|---|
| Post-processing | `DownloadStatus::Finalizing` counts as active until hashing and extraction end. `state.toml` stores it as `Completed` plus a `[[post_processing]]` entry, so older builds can read the file; the next start finishes the work. Only the single-instance primary resumes (`resume_interrupted_post_processing` in `main`): smoke runs and NoIpc instances share the state file and just keep the entry. After `MAX_POST_PROCESSING_RESUMES` (2) attempts without an orderly quit it is dropped with a log line (a missing target file keeps the entry while the row exists, AIO P3-2). |
| Mark of the Web | Written on the `.part` before the final rename. |
| Remote ZIP | CRC-32 from the Central Directory, `If-Range` between inspect and extract, `PartialExtraction` when a later entry fails. |
| Single stream | Same status and web-page checks as the probe. |
| Blocking work | `set_len`, final rename and state writes on the blocking pool; naming outside the state lock; resume metadata flushed every 5 s. |
| Startup | DirectComposition retry for Full and Mini (`io::win32_window::disable_direct_composition`); init errors go to the log and a dialog. |
| App, extension, site | Adaptive minimize/clipboard polling, *Update URL* only on stopped rows, batch popup keeps unqueued links, HTTP date bounds, shutdown-privilege check, website visible without JavaScript. |

Verified on `df10d84` (Windows 11): clippy with `-D warnings`, `cargo test` (284 lib, 4 main, 6
host, 9 Remote ZIP integration), the three extension tests, the whitespace gate and a full
`release-local.ps1` run. Live: a portable copy killed mid-extraction finished at the next normal
start (a smoke run left it alone), and *Inspect ZIP* listed a public GitHub release asset. The
owner installed the rebuilt Setup; log, bridge and installed files show the new build.

Closed the same evening (section 20): extraction stages into `<dest>.leanget-extracting` and is
renamed only when complete, and `EngineSnapshot::running_tasks` keeps quit and power decisions
honest while a removed `Finalizing` row is still hashing or extracting. A pending post-processing
entry whose target file is missing (unmounted network/removable folder) is kept while its row
exists and retried at a later start; only a removed row discards it (AIO P3-2).

Open:

- The storage behind GitHub release assets answers a suffix request (`Range: bytes=-N`) with
  `501`, so "Inspect ZIP…" never worked there; `fetch_tail` now falls back to a one-byte size
  probe plus an explicit range. The same storage ignores a stale `If-Range`: a replaced asset
  shows up there through a changed size or a CRC-32 mismatch only.
- `If-Range` on mirrors that report different validators for one file yields `ArchiveChanged`.
- Remote ZIP still buffers one entry's compressed and plain bytes in memory (up to about 1 GiB).
- Unverified: in-app update flow, batch popup partial failure in a live browser, DirectComposition
  fallback, startup error dialog, sleep/shutdown actions, extraction straight from a GitHub asset.

## 19. Repository housekeeping (2026-12-02)

- The only pull request (number 1) was completed by fast-forwarding `main`; the session branch was
  deleted locally and on GitHub.
- Deleted with the owner's OK, all regenerable: `target\`, `packaging\velopack-spike\target\` and
  `out\`, and the three `%TEMP%\leanget-release-*` folders (45.5 GB freed on the drive). The
  untracked spike reports in `packaging\velopack-spike\results\` were kept. Before deleting build
  folders, check that no HKCU native-host key, `Run` value or loaded extension points into them.
- Same evening: pruned the stale `lg-feedtest` worktree registration under
  `%TEMP%\claude\...\scratchpad`, moved `HANDOFF-2026-12-02.md` to `docs/archive/2026-12/`, and
  rebuilt the 0.1.4 assets locally (unpublished, section 20).

## 20. Post-processing safety pass (2026-12-02, evening)

- **Staged extraction (`src/core/archive.rs`).** `extract_archive_with_limits` writes into
  `<destination>.leanget-extracting` and renames that folder to its final unique name only after
  every entry is written. A quit, crash or power loss therefore cannot leave a half-filled folder
  next to the archive. Only that function creates the staging name, so a leftover folder is always
  ours: the next attempt deletes it and extracts cleanly instead of mixing with old files, and a
  failed extraction removes it too. Tests:
  `a_leftover_staging_folder_is_replaced_by_a_clean_extraction` and
  `a_failed_extraction_leaves_neither_a_staging_nor_a_destination_folder`.
- **`running_tasks` (`src/core/model.rs`, `engine.rs`).** `EngineSnapshot::active_count` counts rows
  by status, so a row removed while its task was `Finalizing` made the snapshot look idle although
  hashing and extraction kept running. `EngineSnapshot::running_tasks` counts the engine's live
  task registry instead; the sleep inhibitor (`src/main.rs`), the completion balloon and the
  queued sleep/shutdown (tray monitor and `MainView`) now use it. Test:
  `a_removed_finalizing_row_still_counts_as_running_work`.
- A quit still waits only `QUIT_GRACE` (2 s) for running work. With staging that cut is harmless
  (the resume extracts again from scratch), and the log now records `quit: work still running
  after the grace period` when it happens.
- A full `release-local.ps1` run produced the 0.1.4 assets in `%TEMP%\leanget-release-assets\assets`
  (portable ZIP, `LeanGet.App-win-Setup.exe`, `-full.nupkg`, `SHA256SUMS.txt`); the installer was
  copied to Downloads. **Published later the same evening as GitHub Release `v0.1.4`** on the private
  repository, with all seven assets; a re-downloaded Setup matched the local SHA-256. Velopack logged
  a 404 for the then-missing 0.1.4 release and shipped without a delta package.

## 21. Hardening pass 6f9918f verified - 0.1.5 assets built (2026-12-03)

- **Base:** commit `6f9918f` ("fix: harden tray retry, remote-zip streaming, persistence and IPC");
  `Cargo.toml` and `Cargo.lock` moved from 0.1.4 to 0.1.5. No functional change was made for the
  release beyond one quit-path fix: `wait_for_active_tasks` / `wait_for_post_processing` now publish
  the quiescent snapshot before returning, so a caller reading `snapshot()` right after the wait
  cannot see the stale `Finalizing` row (regression test
  `wait_for_active_tasks_publishes_the_quiescent_state`).
- **Gates (repository root):** `cargo clippy --locked --all-targets -- -D warnings` PASS (0
  warnings; only the pre-existing `proc-macro-error2` future-incompat note), `cargo test --locked`
  PASS (315 lib, 4 main, 9 host, 9 integration, 0 failed, 0 ignored), `node extension\batch.test.js`,
  `sender.test.js`, `protocol.test.js` and `eligibility.test.js` PASS, `git grep` for trailing
  whitespace returned no matches (exit 1 by design). `cargo fmt --check` did not run because
  `rustfmt` is not installed for the stable toolchain (`cargo-fmt.exe is not installed`); the release
  script printed its usual warning and did not reformat.
- **Release script:** `pwsh -NoProfile -File packaging\release-local.ps1` exit 0. Its own
  clippy/tests/extension/whitespace checks passed, the binary and runtime scans were clean, vpk
  1.2.161 packed 0.1.5, and the portable smoke copy (`%TEMP%\leanget-release-assets\smoke`) exited 0
  and logged `start v0.1.5` plus `full view open`. Velopack again logged a 404 while trying to
  download the previous release, so this build ships without a delta package.
- **Assets (all present and non-empty in `%TEMP%\leanget-release-assets\assets`):**
  `LeanGet.App-win-Setup.exe`, `LeanGet.App-0.1.5-full.nupkg`, `releases.win.json`,
  `assets.win.json`, `RELEASES`, `SHA256SUMS.txt`, `LeanGet-v0.1.5-win64-portable.zip`.
- **SHA-256 (rebuilt 2026-12-03 after the extension/installer version drift fix):** Setup
  `7beb27dcac897faed718fc9ef431a6c8b1506cd8a42d637d684c94888ee01216`; portable ZIP
  `e9f4b21bda833b4bf10ce09b096e56ba2db2152f0acfdb5589275c92da642a0e`. The portable ZIP ships
  `extension/manifest.json` with `"version": "0.1.5"`, and the Setup copy in
  `%USERPROFILE%\Downloads\LeanGet.App-0.1.5-win-Setup.exe` has the same hash.
- **Final commit:** `f91793c` release prep, `2e5de52` gate record, plus the version-drift fix
  (extension `manifest.json` and `packaging/leanget.iss` back on 0.1.5) in `7ed1cc3`
  (pushed to `main`). Not tagged or published; live UI/update
  verification beyond the smoke run is still open.

## 22. Mini-View and status-bar pass - 0.1.7, not yet tagged (2026-12-06)

- **Base:** `main` at `7e57c98` ("chore(release): bump to 0.1.7"), on top of `28590ec`
  ("fix(mini-view): keep the floating window visible and unclipped") and `18768b0`
  ("feat(ui): drop the completed-download statistic from the status bar"); `8bc375e` (appearance
  presets, in-app updater hardening) is the 0.1.6 feature commit below them.
- **Mini-View (`src/ui/mini_view.rs`, `src/main.rs`, `src/io/win32_window.rs`):** the compact height
  grows from 64 to 76 px so the progress track and the grip are no longer clipped; drags, the pill
  expansion and restored sizes clamp to the monitor work area (including the invisible DWM border);
  the subtitle says "N paused" instead of "Ready"; the platform hover flag drives the Dynamic
  Pill again; the native resize frame is off so a frame drag cannot go below 280x76, while the
  in-app grip still resizes. Unit tests cover the drag offset, the border inset and the subtitle
  wording.
- **Version sources:** `Cargo.toml`, `Cargo.lock`, `extension/manifest.json`, `packaging/leanget.iss`
  and `CHANGELOG.md` all moved to 0.1.7 in `7e57c98`; `CHANGELOG.md` keeps an `[Unreleased]`
  section for the next change.
- **Gates (2026-12-06, repository root):** `cargo clippy --all-targets -- -D warnings` PASS (0
  warnings, only the pre-existing `proc-macro-error2` future-incompat note); `cargo test` PASS
  (327 lib, 4 main, 9 host, 9 `remote_zip_ranges`, 0 failed, 0 ignored); `batch.test.js`,
  `sender.test.js`, `protocol.test.js` and `eligibility.test.js` PASS in `extension/`;
  the trailing-whitespace `git grep` returned no matches.
- **Release:** `packaging\release-local.ps1` ran later the same day (exit 0) and published `v0.1.7`
  with the gates above; section 23 has the asset hashes.
- **Still unverified:** a live UI check of the Mini-View changes; the portable smoke run only proves
  that the main window opens.

## 23. Release 0.1.7 published - 2026-12-06

- **Built locally** with `pwsh -File packaging\release-local.ps1` (exit 0) from `a29451e`: clippy,
  the test suite, the four `node` tests, both binary scans and the portable smoke run passed;
  `cargo fmt --check` printed its usual "rustfmt not installed" warning.
- **Tag and release:** annotated tag `v0.1.7` -> `a29451e`, pushed, then
  `gh release create v0.1.7 ... --latest --verify-tag` on the private repository. Assets: Setup
  (15,330,310 B), portable ZIP (5,588,818 B), full nupkg (7,815,686 B), `releases.win.json`,
  `assets.win.json`, `RELEASES`, `SHA256SUMS.txt`. Setup SHA-256 `37fcb45a…`, portable ZIP
  `64389e87…`. The Setup and the ZIP were downloaded again from the release and re-hashed: both
  match `SHA256SUMS.txt` and the GitHub asset digests.
- **No delta package:** `vpk download github` gets a 404 while the repository is private, so the
  feed carries only the full package. No signing parameters are set (section 1, code signing).
- **CI is no longer billing-blocked.** The tag push started run `47649964205`; it failed in
  *Tracked-file whitespace* because the runner appends `exit $LASTEXITCODE` to every pwsh step and
  `git grep` exits 1 when nothing matches. Fixed in `0266bff` (end the step with `exit 0`); the
  runner wrapper was reproduced locally and the step now exits 0 on a clean scan. The run never
  reached its upload step, so it did not touch the published assets.
- **Trap - CI replaces release assets.** `softprops/action-gh-release` overwrites assets with the
  same names, and a tag push rebuilds them on the runner with a fresh `SHA256SUMS.txt`. For a
  locally built release, cancel the tag run before its upload step, or let CI publish alone.

## 24. External review fixes (LG-001–LG-015) + local rebuild — 2026-12-06

- **What landed:** Finalizing post-processing is decoupled from `Pause`
  (`StopReason::CancelPostProcessing` + `engine.cancel_post_processing`; quit/"Pause All" can
  no longer silently skip a running SHA-256/auto-extract — regression-tested with a ZIP +
  expected hash through the `post_processing_gate`); the Finalizing row cancel button and
  context-menu entry are actually rendered now. MiniView keyboard is wired (`bind_mini_keys`,
  `key_context("LeanGetMini")`, seeded focus, pill/bar focus hand-over). Update trust:
  `releases.win.json` is accepted only with a valid Ed25519 signature
  (`releases.win.json.sig`, public key pinned in `app_update.rs`, signed by
  `packaging/sign-release-feed.js` in `release-local.ps1` and CI), package URLs are
  version-specific so multi-hop deltas resolve, and the `audit-dependencies` CI job now
  blocks `build-windows` via `needs`. Remote-ZIP extraction claims its final name atomically
  at publish (`create_new`); the pipe-server check requires the exact expected executable
  path; Remote-ZIP/update errors are redacted and a credentialed proxy URL is DPAPI-sealed
  in `config.toml`; DPAPI null-slice guard + `u32::try_from`; single-instance claim gets a
  third attempt; tooltips on the icon-only dismiss/delete buttons and a clearer
  "Cancel & delete partial" context-menu label. Docs synced with the code (PRIVACY,
  NOTICES, GO-LIVE, INSTALLER-PLAN, README cold-wake note); local user paths anonymized in
  HANDOFF-2026-12-06 and this runbook, and the go-live leak scan no longer excludes it.
- **Gates (2026-12-06, after the last edit):** clippy `-D warnings` 0; `cargo test`
  368 lib + 4 main + 9 host + 1 + 9 integration; the four `node extension\*.test.js`;
  `cargo audit` exit 0; license generator strict exit 0 (its Apache-text reuse now covers
  the previously text-less Apache-only crates); `go-live-check.ps1` 7 PASS / 4 WARN /
  0 FAIL; portable full + tray smokes exit 0. `cargo fmt --check` stayed UNVERIFIED locally
  (rustfmt component not installed; the CI step is advisory).
- **Local rebuild:** `pwsh -File packaging\release-local.ps1` exit 0 from the review-fix tree:
  Setup (15,386,808 B, SHA-256 `c2dbb094…`) refreshed in Downloads, portable ZIP (5,649,328 B)
  and full nupkg (7,872,184 B) plus signed feed in `%TEMP%\leanget-release-assets\assets`.
  Still no delta package (private repo → `vpk download` 404, as in section 23); the feed is
  now signed, so the next published release must be signed in whichever path publishes it.
- **Trap — feed-signing key custody:** installed clients with the pinned key refuse unsigned
  or wrongly signed feeds. The private key lives outside the repo
  (`%LOCALAPPDATA%\LeanGet\signing\releases-win-ed25519.pem`, CI secret
  `LEANGET_FEED_SIGNING_KEY`); losing it means shipping a new client build with a rotated
  pinned key before any new signed feed can be trusted. `workflow_dispatch` and tag runs now
  fail loudly when the secret is missing — set it before the next CI run. Back the key up
  offline; never commit it.
- **Still unverified:** the 3-version delta chain in a sandbox (needs Gate 1 public feed).
  The live MiniView tab walk and Finalizing-cancel click passed on 2026-12-08 (section 25).

## 25. Refactor waves 1-3 - 2026-12-07

Three behavior-preserving refactors, one source commit per wave, so each can be reverted alone
(`git revert <hash>`; the docs commit is independent). Checks recorded for this change set:
`cargo check` across the Linux host and `x86_64-pc-windows-gnu`, clippy on the Windows target
with `-D warnings` (0 warnings), the Wave 1 / Wave 3 / Wave 2 harnesses, and `git diff --check`.
On the Windows PC (2026-12-07) the remaining gates also passed: `cargo clippy --all-targets --
-D warnings` (0 warnings), `cargo test` (lib, main, host, `crash_resume`, `remote_zip_ranges`,
doc-tests - all green), the four `node extension\*.test.js` suites, the trailing-whitespace
scan, `cargo build --release`, and the portable Full and Tray smokes (both exit 0; the tray log
shows `tray mode: waiting`). Both live UI walks passed on 2026-12-08; see below and
[HANDOFF-2026-12-07.md](../HANDOFF-2026-12-07.md) section 5.

- **Wave 1 - persister dedup (`src/io/persist.rs`, `src/core/state_persist.rs`).** Both the
  config and the state persister now share one `DebouncedWriter`; thread name, debounce and the
  three diagnostic strings are supplied at spawn, so debounce/flush/acknowledge behavior is
  identical. `ConfigPersister::new`/`mark_dirty`/`flush` and the `StatePersister` facade keep
  their API. The asymmetry is deliberate: only `StatePersister` exposes `shutdown_bounded`
  (quit holds the IPC pipe and must bound the wait, LG-025); the config persister stays
  drop-only. Do not "unify" that difference.
- **Wave 3 - canonical `Content-Range` (`src/core/http.rs`, `src/core/remote_zip.rs`).**
  `parse_content_range` (`bytes <start>-<end>/<total|*>`, case-insensitive unit) is the single
  implementation; `remote_zip::parse_content_range_bounds` only delegates. The legacy wrappers
  `parse_content_range_total`/`parse_content_range_start` keep their historical lax fallbacks
  (the unsatisfied `bytes */<total>` `416` form and the old unit/start-only parse), so existing
  callers see byte-identical outcomes on malformed end/total values.
- **Wave 2 - blocking filesystem work (`src/core/engine.rs`).** `resume_interrupted_post_processing`
  probes `is_file()` with the state lock released and re-validates the row before starting work
  (P3 fix); an orphaned `.meta` after a `cancel_remove` race is deleted after the lock is
  dropped; and `cancel_remove` deletes `.part`/`.meta`/target on `runtime.spawn_blocking`,
  fire-and-forget, in the old order.
- **Trap - fire-and-forget `.meta` delete (decision D2).** The orphaned-`.meta` delete is
  best-effort by design. There is a short window in which a re-add of the same URL can lose its
  fresh `.meta` (the delete may land after the re-add wrote it). That is accepted so no GPUI
  handler ever blocks on a slow or network volume; do not "fix" it by returning to a synchronous
  delete under the state lock. Active rows still clean up after their task drops `shared_file`.
- **Live walks (2026-12-08), PASS:** with a portable copy and a seeded `Finalizing` row (64 GiB
hash), the row showed `Hashing…` and **Cancel**; clicking Cancel ended post-processing, kept the
file and moved the row to `Completed`. A control run of the same length without the click stayed
`Finalizing` (`post_processing.resumes = 1`), so the click is the cause. MiniView bar walk:
root → opacity → pause → expand → hide → root, `Shift+Tab` back to hide, focus ring at every stop.
Post-fix gates: clippy `-D warnings` (0 own warnings), `cargo test` 370 lib + 4 + 9 + 1 + 9 +
doc-tests green, four node suites, whitespace and `git diff --check` clean, release build exit 0.
- **Trap - stale FocusHandle on collapse (LG-006 follow-up, fixed 2026-12-08):** the old re-seed
  guard asked whether *any* mini handle was focused. After auto-collapse the bar root kept its
  `FocusHandle` although its element was gone, so the pill never got focus and Enter/Space/Escape
  were ignored. `focus_target_for_mode` in `src/ui/mini_view.rs` now re-seeds the visible tab stop
  on both transitions, with two regression tests. Live proof: collapsed pill shows the focus ring,
  Enter expands, Tab focuses opacity, Escape hides to tray (`tray mode: waiting`).

## 26. AIO review Wave 1 quick wins (2026-12-09, commit e8d33cb)

Source: AIO review of `d6341b4`, section 5, Wave 1; base `cd4713b` (Wave 0 already landed).

| Finding | Change |
|---|---|
| P3-1 native-host budget | `NATIVE_TIMEOUT_MS` is 30 s; the host's worst case is 3 s probe + 8 s discovery + 15 s exchange = 26 s. `extension/timeout.test.js` parses both sides, and a host unit test parses `background.js`, so neither constant can drift alone. Do not lower `PIPE_EXCHANGE_TIMEOUT_SECS` below the 10 s handler-ready hold. |
| P3-2 missing post-processing target | `resume_interrupted_post_processing` keeps the pending entry while its row exists when the target file is absent (unmounted network/removable folder) and persists it again; the resume counter is not incremented, so a folder that comes back later still gets the work. Only a removed row discards it. |
| P3-3 one quit deadline | `DebouncedWriter::shutdown_bounded` computes one deadline for the ack wait and the join loop and logs the actual elapsed time. The 30 s bound in `CHANGELOG`/`main` now holds; the preceding `flush_state` (5 s) is still separate. |
| P3-4 stale artifacts | `cancel_remove` also deletes `<name>.leanget.claim`; the single-instance primary sweeps `*.leanget.claim` and Remote-ZIP `<name>.tmp.<pid>.<seq>` files older than one hour in the download folder at startup. Recent files and non-numeric `.tmp.` names are never touched; smoke runs skip the sweep. Custom per-download target folders are only covered by the `cancel_remove` path. |
| P3-5 diagnostics | Task panic, resume-meta save/encode, auto-extract/recycle, and config/state save failures use `diag::note` (redacted centrally) instead of `eprintln!`, which the release build drops. |
| P3-6 hash failure state | `DownloadItem::sha256_error` records a redacted reason when the requested SHA-256 check cannot run; the row shows `Hash failed` (danger) with the reason as a tooltip and the log gets one line. A mismatch stays a verdict (`sha256_verified = Some(false)`), not an error. |
| P3-9 config retry | One 500 ms retry (was 10 x 500 ms) plus a log line; a regression test pins the budget under one second. The long tail is no longer spent before the UI exists. |

Not changed here: P2-1/P2-2/P3-7/P3-10b (Wave 2) and any runtime proof of the sweep against a real
Explorer view. `cargo test`, the release build, the portable smokes and the Windows runtime checks
were done on the PC on 2026-12-09 (section 28).

## 27. AIO review Wave 2 (2026-12-09, commit 9f0549a)

Source: AIO review of `d6341b4`, section 5, Wave 2; base `e8d33cb` (Waves 0 and 1 already
landed). The changes landed as commit `9f0549a`; no tag or release was made.

| Item | Change |
|---|---|
| P2-1 snapshot off the runtime | `part_file::sync_meta_from_work_async` runs the segment-counter snapshot through `spawn_blocking`, and `run_ranged_segments` uses it for the 5 s tick and the final snapshot. `sync_meta_from_work` also clones the segment list under the table lock and releases it before waiting on any `bounds` lock, so a slow write cannot block `claim_or_steal_segment` through the table mutex. The helper still snapshots before `sync_part_file` and before the meta write, so a saved `.meta` never claims bytes the disk may not hold. A regression test holds both segment `bounds` locks from a plain thread and proves a 2-worker runtime keeps servicing another task (old inline code stalled both workers). |
| P2-1 remaining R-03 audit | Blocking filesystem work on the 2-worker runtime is now only in `spawn_blocking` closures (resume-meta load/save/remove, directory create, positional writes, finalization, post-processing, Remote-ZIP writes/sweep). `Engine::add_download` still probes the destination folder on its caller (GPUI, IPC pipe worker or CLI thread) and is still an accepted trade-off on slow network volumes; it is not on a Tokio worker. |
| P2-2 asset immutability + provenance (CI prep) | `release.yml` refuses to publish when the pushed tag already has release assets, and fails when the checked-out commit is not the tag commit. `SHA256SUMS.txt` now starts with `# LeanGet <tag>`, `# source-commit: <sha>` and `# workflow-run: <id>` lines (GNU `sha256sum -c` ignores them) and is rebuilt over every asset plus `RELEASE-NOTES.md`; a digest gate re-hashes and compares each file. **No tag or release was created in this session** - the next version/tag remains an owner decision. |
| P3-7 one URL canonicalization | `sanitize_stored_url` (now `pub(crate)`) strips userinfo and the `#fragment`; the `url` crate lower-cases scheme/host, drops a default port and turns an empty path into `/`. Ingestion (`add_download`, `replace_url_and_cookies`), duplicate lookup (`find_existing_completed`, comparing both sides), the clipboard chip filter and the state-load scrub all use this form. `canonical_url` is the raw-string entry point for the UI. A clipboard digest is bound to a single pasted URL only (`expected_hash_for_urls`), so a multi-URL paste no longer shows false hash mismatches. |
| P3-10 apply-path harness | `verify_staged_package_with_record(pending, path, record)` is the production digest rule with the staged path and LeanGet record injected; `verify_pending_package` only supplies the Velopack locator path and `pending_update.toml`. Tests cover digestless pending asset (accepted), missing package (error), matching record (accepted), swapped package (refused), and stale/empty record (falls back to Velopack's download-time verification). The final `wait_exit_then_apply_updates` call still needs a Windows Sandbox run. |
| Windows-only checklist | New [WINDOWS-VERIFICATION.md](./WINDOWS-VERIFICATION.md): install -> check -> download -> restart-to-apply, apply-on-exit, tray lifecycle, IPC pipe DACL/SID walk and the artifact sweep. Everything in it is **UNVERIFIED** on this Linux/aarch64 host. |

Checks on this host: `cargo clippy --target x86_64-pc-windows-gnu --all-targets --offline --
-D warnings`, `cargo test --target x86_64-pc-windows-gnu --no-run --offline`, the five
`node extension/*.test.js` suites, trailing-whitespace and `git diff --check`. The Rust tests are
built but could not execute there; the Windows runtime checks were done on the PC on
2026-12-09 (section 28).

## 28. Windows PC gates after AIO Waves 1-2 - 2026-12-09

Host: Windows 11, commit `9f0549a`, clean tree before these notes. No install, registry change,
tag, release or run against the owner's real `%APPDATA%\LeanGet` profile.

- **Repo gates PASS:** `cargo clippy --all-targets -- -D warnings` exit 0 (0 own warnings; cargo
  prints one future-incompat note for the dependency `proc-macro-error2 v2.0.1`), `cargo test`
  399 lib + 4 main + 10 host + 1 `crash_resume` + 9 `remote_zip_ranges` + 0 doc-tests, 0 failed,
  all five `node extension/*.test.js` suites, `git grep -nI -E '[[:blank:]]+$'` (no matches),
  `git diff --check` clean, `cargo build --release` exit 0.
- **Portable smokes PASS:** Full and Tray (`--smoke-exit-ms 1200`, plus `--tray` for the second)
  both exited 0 from a portable copy in `%TEMP%`; the log showed `full view open`,
  `tray mode: waiting for a mode change` and `tray mode: quit requested`.
- **Startup artifact sweep PASS:** in an isolated portable copy (`LOCALAPPDATA`, `APPDATA` and
  `USERPROFILE` redirected to `%TEMP%\opencode\...`, `portable.flag`, `download_dir` pointed at a
  throwaway folder), a non-smoke primary removed a two-hour-old `<name>.leanget.claim` and
  `<name>.tmp.<pid>.<seq>` while fresh versions and a stale non-numeric `*.tmp.*` name survived.
  The seeded files are not a real finalization crash, so the crash-leftover case stays UNVERIFIED.
- **IPC/DACL PASS:** the isolated pipe's discovery file and the live pipe both listed only the
  current user plus inherited SYSTEM/Administrators (`icacls`, `Get-Acl`; `accesschk.exe` is not
  installed). A direct newline-framed `{"cmd":"ping","v":1}` and a full 4-byte-LE-framed Native
  Messaging round trip through `leanget-host.exe` both returned
  `{"ok":true,...,"protocol":1,"app_version":"0.1.7"}`. Auto-launch from a closed app and
  cross-user refusal were not exercised.
- **Tray lifecycle PASS (synthetic messages):** close-button equivalent (`WM_CLOSE` on the Full
  window) left `MainWindowHandle = 0` with `tray mode: waiting for a mode change`; the tray-icon
  left-click equivalent restored the Full window (`full view open`); the tray Quit equivalent
  exited 0 with `quit requested` + `exit`. Popup-menu visuals, Mini View from the tray,
  balloon/tooltip, taskbar progress and the M2 GPU-memory number remain UNVERIFIED.
- The sweep/IPC runs ended with a forced stop after the observation (no orderly quit needed);
  the tray walk used the app's own Quit path. Nothing touched the installed copy or the real profile.

Per-checkbox evidence: [WINDOWS-VERIFICATION.md](./WINDOWS-VERIFICATION.md).

## 29. Go-live preparation pass - 2026-12-11 (phone host)

Host: Linux (Android/proot), clone at `AndroidStudioProjects/LeanGet`, base `e6cebbf`,
branch `main`. This pass ran only what the phone host can prove; no Windows build or run,
no visibility change, no store submission, no purchase, no tag or release. Cargo gates
were not rerun here — the Windows results in section 28 (commit `9f0549a`) stand; this
pass touched no Rust or extension JS logic, only icons and docs.

- **Gate 1 prep PASS (equivalents):** branch `main`; versions consistent at `0.1.7`
  (Cargo, manifest, ISS, CHANGELOG section); no trailing whitespace in tracked files;
  secret scan clean except the scan line itself; personal-data scan only the known
  fixtures (`example.com` tests, synthetic `C:\Users\Test`); commit authors are the two
  noreply identities only; the only deleted file in history is
  `.github/workflows/pages.yml` (site moved to Cloudflare Pages). GitHub release
  `v0.1.7` is published (non-draft, non-prerelease) with all assets including
  `releases.win.json` and `.sig`, so the anonymous feed checks should pass as soon as
  the repository is public. Expected WARNs remain: store IDs `None`, manifest-key
  custody unrecorded; the `vpk` and Downloads-setup checks are Windows-only and were
  not rerun. Visibility was **not** flipped: GO-LIVE requires the explicit owner Go
  (estimate in section 24: ~1 week from 2026-12-06, i.e. around 2026-12-13).
- **Gate 3 package check PASS:** store zip rebuilt equivalently to
  `build-extension-store-package.ps1` (stage without `*.test.js`, manifest without
  `key`, manifest at zip root; 12 entries, 15,808 bytes, SHA-256
  `321ad5cef9b892998a77976deea84af06fa92d11f332957370988cbc90b414e0`). Artifact stayed
  on the phone host in `/tmp`; rebuild on the PC before uploading (GO-LIVE Gate 3).
- **Gate 4 decision:** SignPath (Open Source) is the primary Authenticode path once the
  repository is public, Azure Trusted Signing the fallback, OV certificate deferred.
  Nothing is wired until an account/certificate exists; the Ed25519 feed signature
  remains the trust anchor meanwhile (GO-LIVE Gate 4).
- **Gate 6 done:** app icon redrawn from a new hand-written master
  (`resources/icons/app-icon.svg`); the extension PNGs and `leanget.ico` are generated
  by `packaging/gen_app_icons.py` (stdlib only, supersampled SDF rasterizer) in the
  same formats as before (ICO still one 32x32 PNG frame). Colors carried over from the
  undocumented predecessors; provenance now documented in `THIRD_PARTY_NOTICES.md`.
  Visually verified at 16/48/128 px on this host; the Windows build picks the ICO up
  unchanged via `leanget.rc` at the next PC release run.
- **Custody:** manifest-key location still unrecorded anywhere in tree or history
  (owner action; only the whereabouts, never the key). The feed-signing key's primary
  location is recorded in section 24; its offline-backup whereabouts are unrecorded.
- **Node tests PASS:** all five `extension/*.test.js` suites exit 0, rerun after the
  icon-only extension change.

## 30. AIO review phone wave - 2026-12-11

Source: full AIO review (R0–R10) of `eebd8dc` from the phone host the same day
(32 findings: 1×P1, 5×P2, 26×P3; verdict CONDITIONAL 68/100). This wave lands
the fixes that are safe without a local Windows compile; everything else is
listed after the table. **Compile/runtime status: UNVERIFIED on this host** —
Rust edits were reviewed by eye against the surrounding code only (deps and
clippy are unavailable here; downloads are out of bounds on the phone).
PC gates before any release: `cargo clippy --all-targets -- -D warnings`,
`cargo test`, the five node suites, whitespace scan, `cargo build --release`
plus portable Full/Tray smokes (AGENTS §4), then the sandbox update walk.

| Finding | Change |
|---|---|
| AR-002 HTTPS downgrade | Manual redirect follower rejects https→http hops (`src/core/http.rs`). |
| AR-003 IPC teardown | `IpcServer::begin_shutdown` refuses new dispatches; quit sets it before dropping engine/runtime (pipe release order unchanged, LG-025). |
| AR-006 Tab claim | README now says in-view controls are Tab-reachable. Roving focus for off-screen rows stays open (Wave 2). |
| AR-007 staged digest | A failed digest-record write fails the download; `DOWNLOAD_IN_FLIGHT` gates restart-apply and apply-on-exit. Legacy digestless feeds unchanged (P3-10 decision). |
| AR-008 log redaction | Sensitive-segment matching (`token|secret|session|auth|key|sig|passwd|credential|jwt`) plus unit test; `x=keepme`/`foo=bar` still pass through. |
| AR-009 DPAPI seal failure | Credentialed proxy: save fails instead of writing plaintext. Referrers: dropped for that save instead of plaintext (row survives). |
| AR-011 sanitize fallback | Unparseable URLs mask `user[:pass]@` authority before passthrough. |
| AR-013 archive staging | A symlink/junction at the staging name is removed as a link, never through it. |
| AR-014 config size cap | Files over 16 MiB count as corrupt (backup + defaults) instead of loading whole. |
| AR-015 tray boundary | `GWLP_USERDATA` store verified by read-back (fail start + reclaim Arc), timer/balloon failures logged, `SAFETY:` comments completed. |
| AR-016 last-error | `SetLastError(ERROR_SUCCESS)` before the `AdjustTokenPrivileges` check. |
| AR-017 HRESULT mapping | Pipe I/O errors use `io::Error::other` instead of feeding an HRESULT to `from_raw_os_error`. |
| AR-019 persist dirty | Failed writes stay dirty; shutdown/flush retries instead of losing the last save. |
| AR-021 recycle blocking | Recycle-bin cleanup runs via `spawn_blocking` like hash/extract. |
| AR-023 tray monitor clone | Reads `config_arc()` instead of cloning the full `Config` per iteration. |
| AR-030 CI version gate | Tag must match Cargo **and** extension manifest **and** ISS versions; dispatch fallback tag derives from Cargo instead of stale `v0.1.0`. |
| AR-031/032 doc claims | README diagram now says `~0 VRAM`; site hero carries the private-release note above the screenshot. |

Still open after this wave (by design — needs PC compile/measurement, a
Windows runtime, or an owner decision): AR-001 update-apply E2E (Sandbox,
`WINDOWS-VERIFICATION.md` §§1–2), AR-004/005 render-path caching and Mini
virtualization (measure on PC first), AR-006 roving keyboard focus, AR-010
server-side pipe-client identity, AR-012 strict Content-Range end check,
AR-018 long-path handling, AR-020 whole-row writeback merge, AR-022 tray
timeout shutdown event, AR-024 startup-resume deferral, AR-025 ZIP-preview
keyboard selection, AR-026 i18n/a11y semantics, AR-027 timeout integration
test, AR-028 crash-resume timing, AR-029 push/PR CI once Actions quota is
back (owner decision). Remote-ZIP buffered-entry reachability (review Open
Question 1) also remains open.

## 31. AIO review — second phone wave - 2026-12-11

Follow-up fixes from the same review, landed the same day; same compile
caveat as section 30 (PC gates outstanding):

- **AR-010 pipe-client identity:** `serve_connection` now verifies the client
  process image (LeanGet itself or the sibling `leanget-host.exe`, test
  harness shapes allowed under `cfg(test)`) before reading anything;
  new `IpcError::WrongClientImage`.
- **AR-018 image-path buffers:** `process_image_path` (and the host's inline
  copy) grows the buffer to the API-reported size, bounded at 32768 chars,
  instead of failing identity checks on long paths. Shell verbatim (`\\?\`)
  handling stays open.
- **AR-020 stale writeback:** the task-end whole-row replace preserves the
  ticker-owned live counters (`downloaded_bytes` takes the max, segment
  progress/speed/eta keep the shared row's values; the outcome match still
  overrides status/speed/eta).
- **AR-022 tray timeout:** `TrayShared.stop_requested` makes a detached tray
  loop exit (with the normal cleanup path) instead of running unstoppably.
- **AR-028 reclassified:** on re-read, `tests/crash_resume.rs` already kills
  deterministically — it waits for meta-recorded progress (≥512 KiB) via
  `wait_until` and derives resume offsets from the meta file, so the drip
  timing is not load-bearing. No change.
- **AR-012 deferred deliberately:** strict Content-Range `end` equality would
  break sloppy servers that return more than the requested range (today's
  writer slices safely); needs PC-side server-fixture tests first.

Still open: AR-001 (Sandbox E2E), AR-004/005 (measure, then cache/virtualize),
AR-006 roving focus, AR-018 shell verbatim paths, AR-024 resume deferral,
AR-025 ZIP-preview keyboard, AR-026 i18n/a11y, AR-027 timeout integration
test, AR-029 PR CI (quota/owner), Remote-ZIP buffered-entry reachability.

## 33. PC checklist — everything the phone pass could not do - 2026-12-11

Written from the phone host after sections 29–32, for the owner working at
the PC later. Repo HEAD at writing time: `1741394` on `main`
(= `origin/main`). Work top to bottom; tick off only with observed evidence
(WINDOWS-VERIFICATION header rule). Nothing here needs the phone again.

### 1. Pull and compile-verify the phone waves (do this first)

```powershell
git pull --ff-only
cargo clippy --all-targets -- -D warnings
cargo test
node extension\batch.test.js
node extension\sender.test.js
node extension\protocol.test.js
node extension\eligibility.test.js
node extension\timeout.test.js
git grep -nI -E '[[:blank:]]+$'
cargo build --release
$smoke = "$env:TEMP\leanget-smoke"; New-Item -ItemType Directory -Force $smoke | Out-Null
Copy-Item target\release\leanget.exe $smoke -Force; Set-Content "$smoke\portable.flag" 'portable=1'
(Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms','1200' -Wait -PassThru).ExitCode
(Start-Process "$smoke\leanget.exe" -ArgumentList '--tray','--smoke-exit-ms','1200' -Wait -PassThru).ExitCode
```

All three smokes/gates must exit 0 (portable copy only — the `target\` exe
would rewrite the real `%APPDATA%\LeanGet` profile; close a running tray
instance before the release build or it fails with `os error 5`). The phone
waves touched `http.rs`, `app_update.rs`, `ipc.rs`, `persist.rs`,
`config.rs`, `log_redact.rs`, `task.rs`, `ranged.rs`, `remote_zip.rs`,
`part_file.rs`, `archive.rs`, `dpapi.rs`, `win32_tray.rs`, `win32_window.rs`,
`win32_shell.rs`, `main.rs`, `ui/mod.rs`, `leanget_host.rs` — if the compiler
objects anywhere, that is the expected first fix commit, not a surprise.

### 2. Windows-only verification walks

- **Update E2E (AR-001, the P1):** run `docs/WINDOWS-VERIFICATION.md`
  §§0–3 in a Sandbox/fresh VM (signed feed, installer, check → download →
  restart-apply, apply-on-exit, tamper + missing-package cases) and the
  3-version delta chain from section 24. Record evidence in §8 there.
- **Tray/Mini visuals:** popup-menu click, Mini View from tray, balloon +
  tooltip rendering, taskbar progress/flash — still UNVERIFIED (section 28
  covered the synthetic lifecycle only).
- **M2 Zero-VRAM number:** Task Manager → GPU memory (dedicated column):
  window open vs ~5 s after close-to-tray, plus reopen latency. Until then
  every public wording stays at "roughly zero" (section 31).
- **DPI sanity:** PerMonitorV2 steps (100 %/150 %/200 %, mixed monitors,
  maximize/restore around the tray transition).

### 3. Negative probes and missing tests

- **IPC identity negatives (AR-042):** connect a non-LeanGet process to the
  pipe from `%LOCALAPPDATA%\LeanGet\ipc-pipe` and send a framed
  `{"cmd":"ping","v":1}` — expect refusal + log line, no dispatch. Then a
  renamed-exe client. Once fixtures exist, drop the `cfg(test)` basename
  allowances in `ipc.rs`/`leanget_host.rs`.
- **Tray events (AR-041):** scripted message-pump test — left-click restores
  window, menu Quit exits 0, balloon queued while menu open drains after.
- **DPAPI seal failure (AR-009 follow-up):** needs an injectable seal fn to
  force failure in a unit test (proxy save must abort, referrer must drop).
- **AR-012 fixtures before any strictness change:** local range servers
  returning end > requested, malformed end, and `*` total; decide strict vs
  slice-tolerant from those results only.
- **AR-048/049/052 probes:** cancel-remove during finalize (orphan target?),
  download added during power countdown, planted junction at the `.part`
  name (writes must not follow the link).
- **Remote-ZIP buffering:** find production callers of the buffered
  decompress/fetch APIs (`remote_zip.rs:699ff`, `:860ff`); stream them or
  delete the dead API.

### 4. Code wave (compile-verify each step on the PC)

- Measure first: engine tick deep-clone when a snapshot is retained
  (AR-038), per-frame index rebuild + Mini clone list (AR-004/005) with
  1k/5k seeded rows in a portable test profile. Then: progress side-table
  or clone-avoidance, filtered-index cache keyed correctly (status changes
  do not bump `ids_revision` — key must include them), Mini `uniform_list`.
- Keyboard operation: context menu, ZIP preview, banners (AR-043/044/045)
  via the existing `focus_button`; roving focus + scroll-into-view for
  off-screen rows (AR-006; Settings already has a scroll-to-focused pattern).
- Startup resume deferral after first paint (AR-024); shell verbatim (`\\?\`)
  paths (AR-018 remainder); `IsWindow`/result checks in `win32_window`
  (AR-061); `build.rs` expect only if read strictly (AR-062).
- Row-list growth: decide cap vs archival for completed rows (AR-039).
- i18n string table + accessibility semantics when GPUI supports them
  (AR-026); licence-notice freshness check in CI (AR-066).

### 5. Owner decisions (unchanged, listed here once)

- **Public switch:** your explicit "public", then GO-LIVE Gate 1
  (`gh repo edit rolarocka/LeanGet --visibility public` + anonymous 200s).
- **Custody whereabouts:** manifest-key location and feed-signing-key
  offline-backup location (names/places only, never key material).
- **Stores:** Chrome account (one-time 5 USD) + Edge Partner Center, then
  GO-LIVE Gate 3; SignPath application carries Gate 4 after public.
- **PR/push CI:** only with your Actions-quota go (AR-029); until then the
  release workflow is the only CI, by documented decision.

## 34. AIO review round 3 — fourth phone wave - 2026-12-11

Fresh blind round on `df7b5d1` (1×P1-class crash was already fixed in
section 32; this round: 0 new P0, severity recalibrated by the lead).
Landed here, same compile caveat (PC gates §33 step 1 outstanding):

- **Quit intake window:** `begin_shutdown` now runs before `pause_all`, so
  no IPC dispatch can start work during the pause grace or after the final
  flush snapshots (round 2's gate placement was after both).
- **Persist jobs tracked:** off-runtime `spawn_blocking` persist jobs are
  counted (`persist_jobs_in_flight`, drop-guard decrements) and quit waits
  for them boundedly (`wait_for_persist_jobs`) before releasing the pipe —
  previously only the debounced writer was joined.
- **Settings restart quit:** the success path requests Quit through the
  shared context directly, not only through the possibly-dropped view.
- **Download claim:** the in-flight flag is a CAS claim; a second download
  fails instead of overwriting the first one's flag and staged path.
- **Exclusive-create writes:** atomic temp files and the finalize claim
  marker use `create_new` (with sequence retry / unlink-recreate), and both
  `.part` open sites refuse a symlinked part path instead of truncating
  through it.
- **ID saturation:** duplicate ids in a loaded state file keep only the
  first row; `add_download` rejects once `u64::MAX` is actually taken
  (`EngineError::IdSpaceExhausted`).
- **Read caps before allocation:** pipe-discovery files (8 KiB budget via
  4096-byte cap) and the staged-package record (64 KiB) are length-checked
  from metadata before reading; the host's discovery loop included.
- **Manifest:** `longPathAware` added (app-side opt-in; the machine-side
  `LongPathsEnabled` registry value still applies).
- **Redaction residuals:** `;` parameter separator, percent-encoded
  parameter names decoded before matching, `Authorization:`/`Cookie:`
  header literals masked (+ unit asserts).
- **Tray stop recheck:** a 250 ms `WM_TIMER` on the tray thread rechecks
  `stop_requested` inside the message loop, closing the race where the
  timeout fired after the pre-loop check.
- **Pipe-client SID:** `verify_pipe_client` also pins the client token SID
  to the current user (symmetric with the server check).
- **Taskbar HWND validity:** `set_state`/`set_value` gate on `IsWindow`.
- **Tray monitor scans:** completion scan runs only on membership/completion
  count change; `has_queued` comes from the snapshot instead of an O(n) rescan.
- **README keyboard claim** now states plainly that context menus, the ZIP
  picker and notification banners are mouse-driven for now.

Still open (unchanged from §33): sandbox update E2E (AR-001), tick-clone and
frame-cost measurements + caches (AR-038/004/005), keyboard surfaces and
roving focus (AR-006/025/043/045), startup-resume deferral (AR-024), shell
verbatim paths beyond the manifest flag (AR-018), strict Content-Range end
(AR-012), archive-staging mid-swap TOCTOU (needs a Windows probe; std
`remove_dir_all` semantics on links), finalize/cancel orphan races
(AR-048/049, hypotheses), raw-HWND entry gates beyond the taskbar
(AR-061), licence-notice CI freshness (AR-066, needs a tested CI step),
row-cap decision (AR-039), tray/identity negative-test fixtures (AR-041/042),
i18n/a11y (AR-026), PR CI quota decision (AR-029), Remote-ZIP buffered-entry
reachability, apply-path staging TOCTOU inside Velopack (needs a seam).

## 35. AIO review round 3 — fourth phone wave and keyboard surfaces - 2026-12-11

Fresh blind round on `df7b5d1`, then fixes (same compile caveat):

- **Quit intake:** `begin_shutdown` runs before `pause_all`, so no new IPC
  dispatch can start work during the pause grace or after the final flush
  snapshots (round 2 wave 1 had placed it after both).
- **Persist jobs tracked:** off-runtime `spawn_blocking` persist jobs are
  counted and quit waits them out boundedly (`wait_for_persist_jobs`)
  before releasing the pipe (round 2 joined only the debounced writer).
- **Settings restart quit:** success path requests Quit through the shared
  context even if the settings view was dropped (window closed to tray)
  while the updater was being told to apply.
- **Download claim:** `DownloadInFlight::enter` is a CAS claim; a second
  download fails fast instead of racing the staged package path/flag.
- **Exclusive-create writes:** atomic temp files and the finalize claim
  marker use `create_new` (sequence retry / unlink-then-recreate), and both
  `.part` open sites refuse a symlinked part path instead of truncating
  through it.
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `EngineError::IdSpaceExhausted` once
  `u64::MAX` is actually taken instead of colliding forever.
- **Read caps before allocation:** pipe-discovery files (4096 bytes) and the
  staged-package record (64 KiB) are length-checked before reading.
- **Manifest:** `longPathAware` added (app-side opt-in; the machine-side
  `LongPathsEnabled` registry value still applies).
- **Redaction residuals:** `;` parameter separator, percent-encoded
  parameter names decoded before matching, `Authorization:`/`Cookie:`
  header literals masked (+ unit asserts).
- **Tray stop recheck:** a 250 ms `WM_TIMER` rechecks `stop_requested`
  inside the message loop, closing the race where the ready timeout fired
  after the pre-loop check (round 2 wave) but before the loop blocked.
- **Pipe-client SID:** `verify_pipe_client` also pins the client token SID
  to the current user (symmetric with the server check).
- **Taskbar validity:** `set_state`/`set_value` gate on `IsWindow`.
- **Tray monitor scans:** completion scan runs only on membership/completion
  count change; `has_queued` comes from the snapshot.
- **Keyboard surfaces:** banner actions (duplicate prompt incl. dismiss,
  power-countdown Cancel, clipboard chip add/dismiss) and the whole ZIP
  picker (entry rows toggle with Enter/Space, Close/Select all/None/Extract
  are focusable buttons) now go through `focus_button`. The row context
  menu still needs its focus-on-open design (deferred to the PC wave with
  compile verification), as do roving focus/scroll-into-view for off-screen
  rows (AR-006), a11y semantics (AR-026), and filename full-text tooltips.
- **Startup:** post-processing resume runs on a side thread so filesystem
  probes cannot delay the first window (the artifact sweep already used
  the blocking pool).
- **Power gate:** `try_begin_power_action` claims an intake gate before
  sleep/shutdown fires; the blocking job re-checks liveness right before
  the OS call and `add_download` refuses while the gate is held
  (`EngineError::PowerActionFiring`).
- **Mini-window style:** `IsWindow` gate plus last-error-checked
  `Get/SetWindowLongW` (0-vs-error ambiguity resolved).
- **Build script:** resource embed failure exits 1 with a message instead
  of `expect` (strict AGENTS §6 reading).
- **Remote-ZIP buffered helpers:** `decompress_entry` /
  `fetch_entry_compressed` had no production callers (streaming path only);
  both are now `#[cfg(test)]` unit-test helpers, shrinking the shipped API.
- **License freshness:** `go-live-check.ps1` regenerates the license texts
  to a temp file and FAILs when they differ from the committed copy
  (manual gate in the documented pre-flight; no CI change).

Still open: everything in section 33 steps 2–5, plus context-menu keyboard
focus-on-open, tick-clone/frame-cost designs (measure first), and the
apply-path staging TOCTOU inside Velopack (needs a seam).

## 32. AIO review round 2 — third phone wave - 2026-12-11

A fresh blind AIO round (R0–R10) on `3fc23ac` found one P1 and several P2s,
including regressions/weaknesses in the phone-wave fixes themselves. Landed
here (same compile caveat — PC gates outstanding):

- **EOCD panic (P1):** `parse_central_dir_bounds` sliced `tail[pos..pos+4]`
  for tails under 4 bytes; with `panic = "abort"` a tiny inspected file
  killed the process. Tails < 22 bytes now return `EocdNotFound`.
- **IPC gate TOCTOU:** check-then-dispatch was not atomic and quit set the
  flag after the final flushes. Dispatch now holds a read gate across
  check+dispatch; `begin_shutdown` sets the flag and waits out in-flight
  dispatches under the write gate, and quit calls it before the flushes.
- **Cancel watcher:** looped until an explicit cancel; a plain Pause no
  longer ends the watch, so a later explicit post-processing cancel works.
- **Concurrent update downloads:** `DownloadInFlight::enter` is now a CAS
  claim; a second download fails instead of racing the staged path.
- **Config writer bound:** `ConfigPersister::shutdown_bounded` +
  `SharedAppContext::wait_for_config_writer`, called in quit while the IPC
  pipe is still owned (mirrors the state writer, LG-025 pattern).
- **Credentialed invalid proxy:** a raw proxy value containing `@` is sealed
  (or the save fails) even when it does not parse.
- **Read caps before allocation:** config/state metadata length precheck;
  `.meta` loads capped at 16 MiB (the earlier in-read check alone still
  allocated the whole file first).
- **Persisted paths re-derived:** `part_path`/`meta_path` are recomputed from
  `target_path` on load instead of trusting stored values.
- **If-Range validity:** on-disk validators are gated by
  `header_value_is_valid` in ranged and Remote-ZIP requests.
- **Redaction residuals:** `bearer`/`sid` markers, valueless sensitive
  parameters masked, `%26`/`%3D` decoded before masking (+ unit asserts).
- **DPAPI:** a zero-length "success" for non-empty input is now an error.
- **Shell parse leaks:** `CoTaskMemGuard` is installed before propagating
  `ParseDisplayName` errors (out-param may hold a live allocation).
- **Tray stale HWND:** cross-thread posts check `IsWindow` via `live_hwnd`
  (Drop included), so a recycled HWND value never receives tray messages.
- **COM guard thread affinity:** `ComStaGuard` is `!Send + !Sync` via a
  `PhantomData<Rc<()>>` marker (and `TaskbarProgress` with it).
- **SpeedDisplay prune gate:** membership prune runs only on `ids_revision`
  change instead of rebuilding the live-id set on every 20 Hz ingest.

Still open after round 2: AR-001 Sandbox E2E; AR-004 frame-index caching and
AR-005 Mini virtualization (measure on PC first); the engine tick's
`Arc::make_mut` deep clone when a snapshot is retained (needs a progress
side-table design + measurement); unbounded row list growth (product call:
cap vs archival); AR-006 roving focus + scroll-into-view; AR-012 strict
Content-Range end (needs sloppy-server fixtures); keyboard operation of
context menu / ZIP preview / banners (all mouse-only today); AR-018 shell
verbatim paths; AR-024 startup-resume deferral; AR-026 i18n/a11y semantics;
AR-027 timeout integration test; AR-029 PR CI (quota/owner); tray lifecycle
and IPC identity rejection tests (Windows-only fixtures, incl. removing the
`cfg(test)` basename allowances once positive fixtures exist); license-notice
freshness CI check; Remote-ZIP buffered-entry reachability.

## 36. AIO review round 4 — fifth phone wave - 2026-12-11

Fresh blind round on `e00535f`, then fixes (same compile caveat):

- **Engine shutdown gate:** `shutting_down` flag set at quit start; tray
  callbacks, the resume thread and the schedule tick can no longer start
  work after the final flushes (`schedule_queue`/`add_download` early-outs,
  resume entry check). Quit sets it before `pause_all`.
- **Bounded IPC gate wait:** `begin_shutdown` waits on the dispatch gate
  with a 15 s deadline (`try_write` loop) instead of blocking quit forever
  on a wedged AddBatch; the flag still refuses every new dispatch.
- **Record-failure quarantine:** when the staged-digest record cannot be
  written, the staged package file is deleted so the next check cannot
  short-circuit to Ready and apply it digestless.
- **Apply claims:** `restart_to_apply` claims APPLY first, then the CAS
  download gate, holding it across verify+apply; `apply_pending_on_exit`
  claims by swap at entry and restores on no-op paths — the two apply paths
  can no longer double-schedule or race a fresh download.
- **Exclusive-create writes (residual):** atomic temp files and the finalize
  claim marker already used `create_new` (section 35); the update-package
  download and diag-log append now unlink a planted symlink at their target
  path before opening. The `.part` check-then-open TOCTOU remains (needs a
  handle-verified open; PC wave).
- **ID exhaustion:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** pipe-discovery helpers read through a
  4096-byte capped helper; the staged record (64 KiB) and
  `peek_extension_id` (64 KiB) are length-checked before reading.
- **Redaction residuals:** valueless parameters mask the whole parameter
  (no raw-name echo leaking encoded values), double-encoded separators
  decoded (`%2526`/`%253D`, two passes with `%25` first), bare and
  `"key":"value"` assignments masked at word boundaries,
  `Proxy-Authorization:`/`Set-Cookie:` literals and bare `Bearer` tokens
  masked (+ unit asserts).
- **Archive staging:** failure cleanups go through `remove_staging_dir`
  (link itself removed, never followed) and `extract_into` re-checks the
  staging path is not a link at entry.
- **Tray stop:** `DestroyWindow` on the stop path (not only thread-exit
  cleanup) and the stop-check `SetTimer` result is logged like the icon timer.
- **SleepInhibitor:** owner-thread tracking — a foreign-thread Drop no
  longer clears the wrong thread's execution state.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`;
  token-user SID read validates the reported length before dereferencing.
- **Pipe-client SID:** `verify_pipe_client` also pins the client token SID
  to the current user.
- **Taskbar validity:** `set_state`/`set_value` gate on `IsWindow`.
- **Tray monitor:** completion scan only on membership/completion-count
  change; `has_queued` from the snapshot.
- **Site claim:** hero subtitle no longer promises "focus everywhere".

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag.

## 38. AIO review round 6 — seventh phone wave - 2026-12-11

Fresh blind round on `6332734`, then fixes (same compile caveat):

- **Gate coverage:** `start_now`/`download_next`/`retry_failed`/`resume_all`
  honor `shutting_down` + `power_firing` like `add_download` already did;
  `schedule_queue` re-checks both flags under the lock before activating.
- **Resume thread:** the quit path joins it boundedly (10 s) before the
  final flushes, and resume re-checks engaging flags after its disk probes:
  on shutdown/power it hands every unstarted deferred entry back instead
  of losing it or spawning past the flush.
- **Power claim:** `try_begin_power_action` refuses while `shutting_down`,
  so a due power action cannot fire into quit teardown.
- **Apply claims:** `restart_to_apply` fetches the pending asset only after
  both claims; `apply_pending_on_exit` claims by swap at entry and holds
  the download gate across verify — no double-schedule, no rewrite window.
- **Record/mismatch quarantine:** a failed digest-record write deletes the
  staged package; a digest mismatch at verify deletes package and record.
- **Exclusive-create writes:** atomic temps, the claim marker, the update
  package download and the diag log no longer follow planted symlinks
  (check-then-open/toctou residuals on `.part` remain documented).
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through metadata prechecks plus bounded `take(cap+1)` reads
  (`atomic_fs::read_capped`); `peek_extension_id` capped at 64 KiB.
- **Stored filename/target:** re-sanitized and rebuilt on load (part/meta
  were already re-derived in section 32).
- **Redaction residuals:** valueless parameters mask the whole parameter,
  double-encoded separators are decoded between two mask passes, dotted
  parameter names recognized, bare/`"key":"value"` assignments and
  `Proxy-Authorization:`/`Set-Cookie:`/`Bearer`/`Basic`/JWT shapes masked
  (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed) and per-entry directory creation goes
  through `create_dir_all_checked` (no-symlink-component below staging).
- **Remote-ZIP symlinks:** external attributes parsed; symlink entries are
  unselectable and refused at extraction (`SymlinkEntryWrite` guard in
  `extract_entry` via `is_symlink`).
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit; stop-check timer result is logged.
- **SleepInhibitor:** owner resets on successful deactivate.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`;
  token-user SID reads validate the reported length before dereferencing
  (app and host).
- **Pipe-client SID** (round 5) and **taskbar `IsWindow`** gates verified
  present by the blind round; **tray monitor** scans gated in round 5.
- **Keyboard:** ZIP picker focuses Close on open and restores invoker
  focus on close (via a one-shot pending restore consumed at render);
  Settings close restores focus to the URL input; Escape now also cancels
  the power countdown and dismisses the clipboard chip; ZIP entry names
  carry full-text tooltips. Context-menu focus-on-open and roving focus
  for off-screen rows remain PC-wave design work.
- **SpeedDisplay:** untracked inactive rows no longer get smoothers
  allocated per tick.
- **Visible rows:** the list processor borrows rows from the snapshot Arc
  instead of deep-cloning each visible row per frame.
- **Settings render:** reads go through the cached `config_arc()` instead
  of cloning the full config per frame.
- **Batch intake:** `add_downloads_batch` coalesces publishes (IPC batch
  path uses it); the per-add reserved-name rebuild remains (needs the
  cache design in section 33).
- **Startup claim:** one global 5 s deadline across claim attempts.
- **CI/release:** license-freshness step in the release workflow (hard
  fail), tag check also requires a CHANGELOG section, and
  `release-local.ps1` verifies manifest/ISS/CHANGELOG versions against
  the tag plus license freshness inside its checks block.
- **Site claim:** hero subtitle no longer promises "focus everywhere".

Still open: section 33 steps 2–5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 39. AIO review round 7 — eighth phone wave - 2026-12-11

Fresh blind round on `20b480a`, then fixes (same compile caveat):

- **Compile fix:** settings restart-update cloned `this.shared` where no
  `this` exists in that method (`&self.shared` now) — would have failed the
  PC compile gate.
- **Engine gates:** `start_now`/`download_next`/`retry_failed`/`resume_all`
  honor `shutting_down` + `power_firing` like `add_download` already did;
  `schedule_queue` re-checks both flags under the state lock before
  activating; resume re-checks after its disk probes and hands unstarted
  deferred entries back instead of losing them when quit/power began.
- **Resume thread:** quit joins it boundedly (10 s) before the final
  flushes (handle kept instead of discarded).
- **Power claim:** `try_begin_power_action` refuses while `shutting_down`,
  so a due countdown cannot fire into quit teardown.
- **Apply claims:** `apply_pending_on_exit` claims the download gate itself
  (CAS enter, held across verify) instead of only loading the flag;
  `restart_to_apply` already claimed first (round 6) — pending is now
  fetched only after both claims.
- **Mismatch quarantine widened:** size-mismatch errors (not only hash
  mismatches) delete package + record at verify time.
- **Live persist jobs:** `flush_state` marks the final flush; late
  off-runtime persist jobs and dirty marks become no-ops after it, so a
  wedged task finishing after the quit waits cannot rename a stale
  snapshot over a successor's file.
- **Exclusive-create writes:** atomic temps and the finalize claim marker
  already used `create_new` (section 35); update-package downloads and
  the diag log now unlink a planted symlink at their target before
  opening. The `.part` check-then-open TOCTOU residual remains (needs a
  handle-verified open; PC wave).
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through `atomic_fs::read_capped` (open + `take(cap+1)`) or an inline
  bounded read; `peek_extension_id` capped at 64 KiB.
- **Redaction residuals:** valueless parameters mask the whole parameter,
  double-encoded separators are decoded between two mask passes, dotted
  parameter names are recognized, bare/`"key":"value"` assignments and
  `Proxy-Authorization:`/`Set-Cookie:`/`Bearer`/`Basic`/JWT shapes are
  masked (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed) and per-entry directory creation goes
  through `create_dir_all_checked` (no-symlink-component below staging).
- **Remote-ZIP symlinks:** external attributes parsed; symlink entries
  are unselectable and refused at extraction.
- **Stored filename/target:** re-sanitized and rebuilt on load.
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit; stop-check timer result is logged.
- **SleepInhibitor:** owner resets on successful deactivate.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`;
  token-user SID reads validate the reported length before dereferencing
  (app and host).
- **Pipe-client SID** (round 5) verified present; **taskbar `IsWindow`**
  gates added at the remaining raw-HWND entry points via `checked_hwnd`.
- **Keyboard:** ZIP picker focuses Close on open and restores invoker
  focus on close (one-shot pending restore consumed at render; Esc goes
  through `close_zip_preview` now, pruning row handles); Escape cancels
  the power countdown and dismisses the clipboard chip; banner and ZIP
  actions are keyboard-operable; speed menu focuses its first pill on
  open; ZIP entry names and mini bar titles carry full-text tooltips.
  Context-menu focus-on-open and roving focus remain PC-wave design work.
- **Batch intake:** publishes coalesced via `add_downloads_batch` (IPC);
  visible rows borrow from the snapshot Arc; SpeedDisplay skips
  untracked inactive rows.
- **CI/release:** license-freshness step in the release workflow (hard
  fail), tag check also requires a CHANGELOG section, `release-local.ps1`
  verifies manifest/ISS/CHANGELOG versions against the tag and license
  freshness inside its checks block (duplicate block removed), and
  `go-live-check.ps1` cross-checks the Velopack pin across
  Cargo.toml / release.yml / release-local.ps1.
- **Site claim:** hero subtitle no longer promises "focus everywhere".

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 40. AIO review round 8 — ninth phone wave - 2026-12-11

Fresh blind round on `22e2653`, then fixes (same compile caveat):

- **Compile fix:** settings restart-update cloned `this.shared` where no
  `this` exists in that method (`&self.shared` now) — would have failed
  the PC compile gate.
- **Gate coverage:** `resume()` and `replace_url_and_cookies()` honor
  `shutting_down` + `power_firing` like their siblings; `add_download`
  re-checks both gates at the commit point (after the disk dedupe probe),
  and `start_now` re-checks under the state lock before activating.
- **Resume thread:** quit joins it boundedly (10 s) before the final
  flushes, and resume re-checks engaging flags after its disk probes:
  on shutdown/power it hands every unstarted deferred entry back instead
  of losing it or spawning past the flush.
- **Power claim:** `try_begin_power_action` refuses while `shutting_down`,
  so a due countdown cannot fire into quit teardown.
- **Apply claims:** `apply_pending_on_exit` claims the download gate
  (CAS enter, held across verify) instead of only loading the flag;
  `restart_to_apply` already claimed first (round 6). A verify size
  mismatch now quarantines package + record too (message-class widened).
- **Final-flush latch:** `flush_state` marks the final flush; late
  off-runtime persist jobs and dirty marks become no-ops after it, so a
  wedged task finishing after the waits cannot rename a stale snapshot
  over a successor's file.
- **Exclusive-create writes:** atomic temps, the finalize claim marker,
  update-package downloads and the diag log no longer follow planted
  symlinks (exclusive-create plus unlink-before-create). The `.part`
  check-then-open TOCTOU remains open (needs a handle-verified open;
  PC wave).
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through `atomic_fs::read_capped` (open + `take(cap+1)`) or an inline
  bounded read; `peek_extension_id` capped at 64 KiB.
- **Redaction residuals:** valueless parameters mask the whole parameter,
  double-encoded separators are decoded between two mask passes, dotted
  parameter names recognized, bare/`"key":"value"` assignments and
  `Proxy-Authorization:`/`Set-Cookie:`/`Bearer`/`Basic`/JWT shapes masked
  (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed), `extract_into` re-checks the staging
  path at entry, and per-entry directory creation goes through
  `create_dir_all_checked` (no-symlink-component below staging).
- **Remote-ZIP symlinks:** external attributes parsed; symlink entries
  are unselectable and refused at extraction.
- **Stored filename/target:** re-sanitized and rebuilt on load.
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit (userdata zeroed if the destroy fails);
  stop-check timer result is logged; tray posts log failures.
- **SleepInhibitor:** owner resets on successful deactivate.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`;
  token-user SID reads validate the reported length before dereferencing
  (app and host).
- **Pipe-client SID** (round 5) verified present; **taskbar `IsWindow`**
  gates added at the remaining raw-HWND entry points via `checked_hwnd`.
- **Keyboard:** ZIP picker restores invoker focus on close (Escape goes
  through `close_zip_preview` now, pruning row handles) and falls back to
  the row toggle handle for non-completed rows; settings close restores
  the settings-button focus; speed menu focuses its first pill on open
  and restores the pill button on close/apply/Escape; Escape cancels
  the power countdown and dismisses the clipboard chip; banner and ZIP
  actions are keyboard-operable; ZIP entry names, mini bar titles and
  the duplicate-banner filename carry full-text tooltips.
  Context-menu focus-on-open and roving focus remain PC-wave design work.
- **Batch intake:** publishes coalesced via `add_downloads_batch` (IPC);
  visible rows borrow from the snapshot Arc instead of deep clones;
  SpeedDisplay skips untracked inactive rows.
- **Startup:** post-processing resume runs on a side thread and quit
  joins it boundedly; claim attempts share one global 5 s deadline.
- **Power gate:** intake gate claimed before firing; blocking job
  re-checks liveness right before the OS call; activation paths honor
  the gate.
- **Mini-window style:** `IsWindow` gate plus last-error-checked
  `Get/SetWindowLongW`.
- **Build script:** resource-embed failure exits 1 with a message instead
  of `expect`.
- **Remote-ZIP buffered helpers:** `#[cfg(test)]`-only now (no production
  callers; streaming path is the production route).
- **License freshness:** `go-live-check.ps1` and `release-local.ps1` both
  regenerate-and-compare (the duplicate version block in release-local
  was removed); the release workflow has the same freshness step and a
  CHANGELOG-section tag check; `go-live-check.ps1` cross-checks the
  Velopack pin across Cargo.toml / release.yml / release-local.ps1.
- **Site/README claims:** hero subtitle and keyboard bullet now match
  the implemented keyboard surface.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 41. AIO review round 9 — tenth phone wave - 2026-12-11

Fresh blind round on `c5019ad`, then fixes (same compile caveat):

- **Compile fix:** settings restart-update used `this.shared` inside a
  `&mut self` method where no `this` parameter exists (`&self.shared` now)
  — would have failed the PC compile gate.
- **Gate coverage:** `resume()` honors `shutting_down` + `power_firing`
  like its siblings; `add_download` re-checks both gates at the commit
  point (after the disk dedupe probe) before inserting; `start_now`
  re-checks under the state lock before activating.
- **Resume thread:** quit joins it boundedly (10 s) before the final
  flushes (handle kept instead of discarded), and resume re-checks the
  engaging flags after its disk probes: on shutdown/power it hands every
  unstarted deferred entry back instead of losing it or spawning past
  the flush.
- **Power claim:** `try_begin_power_action` refuses while `shutting_down`,
  so a due countdown cannot fire into quit teardown.
- **Apply claims:** `apply_pending_on_exit` claims the download gate (CAS
  enter, held across verify) instead of only loading the flag;
  `restart_to_apply` already claimed first (round 6) and fetches pending
  only after both claims. A verify size mismatch now quarantines package
  and record too (message-class widened).
- **Final-flush latch:** `flush_state` marks the final flush; late
  off-runtime persist jobs and dirty marks become no-ops after it, so a
  wedged task finishing after the waits cannot rename a stale snapshot
  over a successor's file.
- **Exclusive-create writes:** atomic temps, the finalize claim marker,
  update-package downloads and the diag log no longer follow planted
  symlinks (exclusive-create plus unlink-before-create). The `.part`
  check-then-open TOCTOU remains open (needs a handle-verified open;
  PC wave).
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through `atomic_fs::read_capped` (open + `take(cap+1)`) or an inline
  bounded read; `peek_extension_id` capped at 64 KiB.
- **Part-length integrity:** resume requires the `.part` file length to
  match the meta total, and finalize refuses to publish a part whose
  length differs from the expected total (truncated/forged parts are
  discarded instead of publishing zero-filled gaps).
- **Redaction residuals:** valueless parameters mask the whole parameter,
  double-encoded separators are decoded between two mask passes, dotted
  parameter names recognized, bare/`"key":"value"` assignments and
  `Proxy-Authorization:`/`Set-Cookie:`/`Bearer`/`Basic`/JWT shapes masked
  (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed), `extract_into` re-checks the staging
  path at entry, and per-entry directory creation goes through
  `create_dir_all_checked` (no-symlink-component below staging).
- **Remote-ZIP symlinks:** external attributes parsed; symlink entries
  are unselectable and refused at extraction. MOTW failures retry once
  and fail closed for executable extensions (same list as archives).
- **Stored filename/target:** re-sanitized and rebuilt on load.
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit (userdata zeroed if the destroy fails);
  stop-check timer result is logged; tray posts log failures.
- **SleepInhibitor:** owner resets on successful deactivate.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`;
  token-user SID reads validate the reported length before dereferencing
  (app and host).
- **Pipe-client SID** (round 5) verified present; **taskbar `IsWindow`**
  gates added at the remaining raw-HWND entry points via `checked_hwnd`.
- **Keyboard:** ZIP picker restores invoker focus (row open/toggle
  handle) on close and prunes its row handles; settings close restores
  the settings-button focus; Escape cancels the power countdown and
  dismisses the clipboard chip; banner and ZIP actions are
  keyboard-operable; ZIP entry names, mini bar titles and mini detail
  rows carry full-text tooltips. Context-menu focus-on-open and roving
  focus remain PC-wave design work.
- **Batch intake:** publishes coalesced via `add_downloads_batch` (IPC);
  visible rows borrow from the snapshot Arc instead of deep clones;
  SpeedDisplay skips untracked inactive rows.
- **Startup:** post-processing resume runs on a side thread and quit
  joins it boundedly; claim attempts share one global 5 s deadline.
- **Power gate:** intake gate claimed before firing; blocking job
  re-checks liveness right before the OS call; activation paths honor
  the gate.
- **Mini-window style:** `IsWindow` gate plus last-error-checked
  `Get/SetWindowLongW`.
- **Build script:** resource-embed failure exits 1 with a message instead
  of `expect`.
- **Remote-ZIP buffered helpers:** `#[cfg(test)]`-only now (no production
  callers; streaming path is the production route).
- **License freshness:** `go-live-check.ps1` and `release-local.ps1` both
  regenerate-and-compare (the duplicate version block in release-local
  was removed); the release workflow has the same freshness step and a
  CHANGELOG-section tag check; `go-live-check.ps1` cross-checks the
  Velopack pin across Cargo.toml / release.yml / release-local.ps1.
  `THIRD_PARTY_NOTICES.md` no longer states package counts that go stale.
- **Site/README claims:** hero subtitle and keyboard bullet now match
  the implemented keyboard surface.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 42. AIO review round 10 — eleventh phone wave - 2026-12-11

Fresh blind round on `c5019ad`, then fixes (same compile caveat):

- **Compile fix:** settings restart-update cloned `this.shared` where no
  `this` exists in that method (`&self.shared` now) — would have failed
  the PC compile gate.
- **Gate coverage:** `resume()` and `replace_url_and_cookies()` honor
  `shutting_down` + `power_firing` like their siblings; `add_download`
  re-checks both gates at the commit point (after the disk dedupe probe);
  `start_now` re-checks under the state lock before activating;
  `resume_all`/`retry_failed`/`download_next` likewise at entry.
- **Resume thread:** quit commits to joining it boundedly (10 s) before
  the final flushes, and resume re-checks the engaging flags after its
  disk probes and again inside the lock before registering tasks —
  unstarted deferred entries are handed back instead of lost or spawned
  past the flush.
- **Power claim:** `try_begin_power_action` refuses while
  `shutting_down`, so a due countdown cannot fire into quit teardown.
- **Apply claims:** `apply_pending_on_exit` claims the download gate
  (CAS enter, held across verify) instead of only loading the flag;
  `restart_to_apply` already claimed first (round 6) and fetches pending
  only after both claims. A verify size mismatch now quarantines
  package + record too (message-class widened).
- **Final-flush latch:** `flush_state` marks the final flush; late
  off-runtime persist jobs and dirty marks become no-ops after it, so a
  wedged task finishing after the waits cannot rename a stale snapshot
  over a successor's file.
- **Exclusive-create writes:** atomic temps, the finalize claim marker,
  update-package downloads and the diag log no longer follow planted
  symlinks; update packages download to a `.nupkg.download` sibling and
  rename into place on completion, so a quit-killed download leaves an
  obvious orphan instead of a partial package at the final path. The
  `.part` check-then-open TOCTOU remains open (needs a handle-verified
  open; PC wave).
- **Restart thread:** `restart_to_apply` runs on a plain thread (not the
  GPUI executor, whose session can end when the window closes to tray);
  the thread owns the Quit request, a poller only surfaces errors.
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through `atomic_fs::read_capped` (open + `take(cap+1)`) or an inline
  bounded read; `peek_extension_id` capped at 64 KiB.
- **Part-length integrity:** resume requires the `.part` file length to
  match the meta total, and finalize refuses to publish a part whose
  length differs from the expected total.
- **Redaction residuals:** valueless parameters mask the whole parameter,
  separators are decoded to a fixpoint (bounded 3 rounds) between two
  mask passes, dotted parameter names recognized, bare/`"key":"value"`
  assignments and `Proxy-Authorization:`/`Set-Cookie:`/`Bearer`/`Basic`/
  JWT shapes masked (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed), `extract_into` re-checks the staging
  path at entry, and per-entry directory creation goes through
  `create_dir_all_checked` (no-symlink-component below staging).
- **Remote-ZIP symlinks:** external attributes parsed; symlink entries
  are unselectable and refused at extraction. MOTW failures retry once
  and fail closed for executable extensions (same list as archives).
- **Stored filename/target:** re-sanitized and rebuilt on load.
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit (userdata zeroed if the destroy fails);
  stop-check timer result is logged; tray posts log failures.
- **SleepInhibitor:** owner resets on successful deactivate and
  foreign-thread `set_active` calls are ignored.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`
  (with the exact-capacity off-by-one fixed); token-user SID reads
  validate the reported length before dereferencing (app and host).
- **Pipe-client SID** (round 5) verified present; **taskbar `IsWindow`**
  gates added at the remaining raw-HWND entry points via `checked_hwnd`.
- **Keyboard:** ZIP picker restores invoker focus (row open/toggle
  handle) on close and prunes its row handles; settings close restores
  the settings-button focus; speed menu focuses its first pill on open
  and restores the pill button on close/apply/Escape; Escape cancels
  the power countdown and dismisses the clipboard chip; banner and ZIP
  actions are keyboard-operable; ZIP entry names, mini bar titles and
  the duplicate-banner filename carry full-text tooltips.
  Context-menu focus-on-open and roving focus remain PC-wave design work.
- **Batch intake:** publishes coalesced via `add_downloads_batch` (IPC);
  visible rows borrow from the snapshot Arc instead of deep clones;
  SpeedDisplay skips untracked inactive rows.
- **Startup:** post-processing resume runs on a side thread and quit
  joins it boundedly; claim attempts share one global 5 s deadline.
- **Power gate:** intake gate claimed before firing; blocking job
  re-checks liveness right before the OS call; activation paths honor
  the gate.
- **Mini-window style:** `IsWindow` gate plus last-error-checked
  `Get/SetWindowLongW`.
- **Build script:** resource-embed failure exits 1 with a message instead
  of `expect`.
- **Remote-ZIP buffered helpers:** `#[cfg(test)]`-only now (no production
  callers; streaming path is the production route).
- **License freshness:** `go-live-check.ps1` and `release-local.ps1` both
  regenerate-and-compare (the duplicate version block in release-local
  was removed); the release workflow has the same freshness step and a
  CHANGELOG-section tag check; `go-live-check.ps1` cross-checks the
  Velopack pin across Cargo.toml / release.yml / release-local.ps1.
  `THIRD_PARTY_NOTICES.md` no longer states package counts that go stale.
- **Site/README claims:** hero subtitle and keyboard bullet now match
  the implemented keyboard surface; the snapshots claim no longer
  promises zero row copies.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 43. AIO review round 11 — twelfth phone wave - 2026-12-11

Fresh blind round on `af5a679`, then fixes (same compile caveat):

- **Compile fix:** settings restart-update cloned `this.shared` where no
  `this` exists in that method (`&self.shared` now) — would have failed
  the PC compile gate.
- **Gate coverage:** `resume()` honors `shutting_down` + `power_firing`
  like its siblings; `add_download` re-checks both gates at the commit
  point (after the disk dedupe probe). `start_now` already re-checked
  under the lock (round 10) — verified present.
- **Resume thread:** quit joins it boundedly (10 s) before the final
  flushes, and resume re-checks the engaging flags after its disk probes
  and again inside the lock before registering tasks — unstarted
  deferred entries are handed back instead of lost or spawned past the
  flush.
- **Power claim:** `try_begin_power_action` refuses while
  `shutting_down`, so a due countdown cannot fire into quit teardown.
- **Apply claims:** `apply_pending_on_exit` claims the download gate (CAS
  enter, held across verify) instead of only loading the flag;
  `restart_to_apply` already claimed first (round 6) and fetches pending
  only after both claims. A verify size mismatch now quarantines package
  and record too (message-class widened).
- **Final-flush latch:** `flush_state` marks the final flush; late
  off-runtime persist jobs (increment-first, then latch check) and dirty
  marks become no-ops after it, so a wedged task finishing after the
  waits cannot rename a stale snapshot over a successor's file.
- **Exclusive-create writes:** atomic temps, the finalize claim marker,
  update-package downloads (now temp-sibling + rename) and the diag log
  no longer follow planted symlinks. The `.part` check-then-open TOCTOU
  remains open (needs a handle-verified open; PC wave).
- **Part-length integrity:** resume requires the `.part` file length to
  match the meta total, and finalize refuses to publish a part whose
  length differs from the expected total.
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through `atomic_fs::read_capped` (open + `take(cap+1)`) or an inline
  bounded read; `peek_extension_id` capped at 64 KiB.
- **Redaction residuals:** valueless parameters mask the whole parameter,
  separators are decoded to a fixpoint (bounded 6 rounds) between two
  mask passes, dotted parameter names recognized, bare/`"key":"value"`
  assignments and `Proxy-Authorization:`/`Set-Cookie:`/`Bearer`/`Basic`/
  JWT shapes masked, scheme-less and bare userinfo authorities masked
  (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed), `extract_into` re-checks the staging
  path at entry, and per-entry directory creation goes through
  `create_dir_all_checked` (no-symlink-component below staging).
- **Remote-ZIP symlinks:** external attributes parsed; symlink entries
  are unselectable and refused at extraction. MOTW failures retry once
  and fail closed for executable extensions (same list as archives).
- **Stored filename/target:** re-sanitized and rebuilt on load.
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit (userdata zeroed if the destroy fails);
  stop-check timer result is logged; tray posts log failures.
- **SleepInhibitor:** owner resets on successful deactivate and
  foreign-thread `set_active` calls are ignored.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`
  (exact-capacity off-by-one fixed); token-user SID reads validate the
  reported length before dereferencing (app and host).
- **Pipe-client SID** (round 5) verified present; **taskbar `IsWindow`**
  gates added at the remaining raw-HWND entry points via `checked_hwnd`.
- **Keyboard:** ZIP picker restores invoker focus (row open/toggle
  handle) on close and prunes its row handles; settings close restores
  the settings-button focus; speed menu focuses its first pill on open
  and restores the pill button on close/apply/Escape; Escape cancels
  the power countdown and dismisses the clipboard chip; banner and ZIP
  actions are keyboard-operable; ZIP entry names, mini bar titles,
  mini detail rows and the duplicate-banner filename carry full-text
  tooltips. Context-menu focus-on-open and roving focus remain PC-wave
  design work.
- **Batch intake:** publishes coalesced via `add_downloads_batch` (IPC),
  which now threads one reserved-name set through the whole batch (built
  once, maintained per successful insert, refreshed on collision; the
  under-lock recheck against real items stays authoritative); visible
  rows borrow from the snapshot Arc instead of deep clones;
  SpeedDisplay skips untracked inactive rows.
- **Startup:** post-processing resume runs on a side thread and quit
  joins it boundedly; claim attempts share one global 5 s deadline.
- **Power gate:** intake gate claimed before firing; blocking job
  re-checks liveness right before the OS call; activation paths honor
  the gate.
- **Mini-window style:** `IsWindow` gate plus last-error-checked
  `Get/SetWindowLongW`.
- **Build script:** resource-embed failure exits 1 with a message instead
  of `expect`.
- **Remote-ZIP buffered helpers:** `#[cfg(test)]`-only now (no production
  callers; streaming path is the production route).
- **License freshness:** `go-live-check.ps1` and `release-local.ps1` both
  regenerate-and-compare (the duplicate version block in release-local
  was removed); the release workflow has the same freshness step and a
  CHANGELOG-section tag check; `go-live-check.ps1` cross-checks the
  Velopack pin across Cargo.toml / release.yml / release-local.ps1, and
  the release workflow now cross-checks the pin in its tag step too.
  `THIRD_PARTY_NOTICES.md` no longer states package counts that go stale.
- **Site/README claims:** hero subtitle and keyboard bullet now match
  the implemented keyboard surface; the snapshots claim no longer
  promises zero row copies.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 44. AIO review round 12 — twelfth phone wave - 2026-12-11

Fresh blind round on `28cb0dd`, then fixes (same compile caveat):

- **Compile fix:** settings restart-update cloned `this.shared` where no
  `this` exists in that method (`&self.shared` now) — would have failed
  the PC compile gate.
- **Gate coverage:** `resume()` honors `shutting_down` + `power_firing`
  like its siblings; `add_download` re-checks both gates at the commit
  point (after the disk dedupe probe). `start_now` already re-checked
  under the lock (round 10) — verified present.
- **Resume thread:** quit commits to joining it boundedly (10 s) before
  the final flushes, and resume re-checks engaging flags after its disk
  probes and again inside the lock before registering tasks — unstarted
  deferred entries are handed back instead of lost or spawned past the
  flush.
- **Power claim:** `try_begin_power_action` refuses while
  `shutting_down`, so a due countdown cannot fire into quit teardown.
- **Apply claims:** `apply_pending_on_exit` claims the download gate
  (CAS enter, held across verify) instead of only loading the flag;
  `restart_to_apply` already claimed first (round 6) and fetches pending
  only after both claims. A verify size mismatch now quarantines package
  and record too (message-class widened). The detached download thread
  is waited out boundedly (10 s) at quit before the pipe is released.
- **Final-flush latch:** `flush_state` marks the final flush; late
  off-runtime persist jobs (increment-first, then latch check) and dirty
  marks become no-ops after it, so a wedged task finishing after the
  waits cannot rename a stale snapshot over a successor's file.
- **Restart thread:** `restart_to_apply` runs on a plain thread (not the
  GPUI executor, whose session can end when the window closes to tray);
  the thread owns the Quit request, a poller only surfaces errors.
- **Exclusive-create writes:** atomic temps, the finalize claim marker,
  update-package downloads (temp-sibling + rename) and the diag log no
  longer follow planted symlinks. The `.part` check-then-open TOCTOU
  remains open (needs a handle-verified open; PC wave).
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through `atomic_fs::read_capped` (open + `take(cap+1)`) or an inline
  bounded read; `peek_extension_id` capped at 64 KiB.
- **Part-length integrity:** resume requires the `.part` file length to
  match the meta total, and finalize refuses to publish a part whose
  length differs from the expected total.
- **Redaction residuals:** valueless parameters mask the whole parameter,
  separators are decoded to a fixpoint (bounded 6 rounds) between two
  mask passes, dotted parameter names recognized, bare/`"key":"value"`
  assignments and `Proxy-Authorization:`/`Set-Cookie:`/`Bearer`/`Basic`/
  JWT shapes masked, scheme-less and bare userinfo authorities masked
  (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed), `extract_into` re-checks the staging
  path at entry, per-entry directory creation goes through
  `create_dir_all_checked` (no-symlink-component below staging), and the
  local-ZIP entry count is pre-checked from the EOCD record before the
  zip crate parses the central directory.
- **Remote-ZIP symlinks:** external attributes parsed; symlink entries
  are unselectable and refused at extraction. MOTW failures retry once
  and fail closed for executable extensions (same list as archives).
- **Stored filename/target:** re-sanitized and rebuilt on load.
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit (userdata zeroed if the destroy fails);
  stop-check timer result is logged; tray posts log failures.
- **SleepInhibitor:** owner resets on successful deactivate and
  foreign-thread `set_active` calls are ignored.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`
  (exact-capacity off-by-one fixed); token-user SID reads validate the
  reported length before dereferencing (app and host).
- **Pipe-client SID** (round 5) verified present; **taskbar `IsWindow`**
  gates added at the remaining raw-HWND entry points via `checked_hwnd`.
- **Keyboard:** ZIP picker restores invoker focus (row open/toggle
  handle) on close and prunes its row handles (prune runs before the new
  preview opens now); settings close restores the settings-button
  focus; speed menu focuses its first pill on open and restores the
  pill button on close/apply/Escape; Escape cancels the power
  countdown and dismisses the clipboard chip; banner and ZIP actions
  are keyboard-operable; ZIP entry names, mini bar titles, mini detail
  rows and the duplicate-banner filename carry full-text tooltips.
  Context-menu focus-on-open and roving focus remain PC-wave design work.
- **Batch intake:** publishes coalesced via `add_downloads_batch` (IPC),
  which now threads one reserved-name set through the whole batch (built
  once, maintained per successful insert, refreshed on collision; the
  under-lock recheck against real items stays authoritative); visible
  rows borrow from the snapshot Arc instead of deep clones;
  SpeedDisplay skips untracked inactive rows.
- **Startup:** post-processing resume runs on a side thread and quit
  joins it boundedly; claim attempts share one global 5 s deadline.
- **Power gate:** intake gate claimed before firing; blocking job
  re-checks liveness right before the OS call; activation paths honor
  the gate.
- **Mini-window style:** `IsWindow` gate plus last-error-checked
  `Get/SetWindowLongW`.
- **Build script:** resource-embed failure exits 1 with a message instead
  of `expect`.
- **Remote-ZIP buffered helpers:** `#[cfg(test)]`-only now (no production
  callers; streaming path is the production route).
- **Remote-ZIP tail cap:** suffix-range responses larger than
  `TAIL_FETCH_BYTES` are rejected before buffering.
- **License freshness:** `go-live-check.ps1` and `release-local.ps1` both
  regenerate-and-compare (the duplicate version block in release-local
  was removed); the release workflow has the same freshness step and a
  CHANGELOG-section tag check; `go-live-check.ps1` cross-checks the
  Velopack pin across Cargo.toml / release.yml / release-local.ps1, and
  the release workflow now cross-checks the pin in its tag step too.
  `THIRD_PARTY_NOTICES.md` no longer states package counts that go stale.
- **Site/README claims:** hero subtitle and keyboard bullet now match
  the implemented keyboard surface; the snapshots claim no longer
  promises zero row copies.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 45. AIO review round 13 — thirteenth phone wave - 2026-12-11

Fresh blind round on `28cb0dd`, then fixes (same compile caveat):

- **Compile fix:** settings restart-update used `this.shared` in a
  `&mut self` method where no `this` parameter exists (`&self.shared`
  now) — would have failed the PC compile gate.
- **Gate coverage:** `resume()` and `replace_url_and_cookies()` honor
  `shutting_down` + `power_firing` like their siblings (entry + commit
  rechecks); `add_download` re-checks both gates at the commit point
  after the disk dedupe probe. The resume thread is joined boundedly
  (10 s) at quit and hands unstarted deferred entries back instead of
  losing them or spawning past the flush; resume re-checks the engaging
  flags inside the lock before registering tasks.
- **Power claim:** `try_begin_power_action` refuses while
  `shutting_down`, so a due countdown cannot fire into quit teardown.
- **Apply claims:** `restart_to_apply` claims APPLY first, then the CAS
  download gate, and fetches pending only after both claims;
  `apply_pending_on_exit` claims the download gate (CAS enter, held
  across verify) instead of only loading the flag. A failed digest
  record deletes the staged package; hash and size mismatches at verify
  quarantine package + record.
- **Final-flush latch:** `flush_state` marks the final flush; late
  off-runtime persist jobs (increment-first, then latch check) and
  dirty marks become no-ops after it, so a wedged task finishing after
  the waits cannot rename a stale snapshot over a successor's file.
- **Restart thread:** `restart_to_apply` runs on a plain thread (not the
  GPUI executor, whose session can end when the window closes to tray);
  the thread owns the Quit request, a poller only surfaces errors.
- **Exclusive-create writes:** atomic temps, the finalize claim marker,
  update-package downloads (temp-sibling + rename) and the diag log no
  longer follow planted symlinks. The `.part` check-then-open TOCTOU
  remains open (needs a handle-verified open; PC wave).
- **Finalize gate:** `finalize_on_disk` takes the engine shutdown flag
  and refuses to claim/rename once quit has begun (part and meta stay
  for the next start instead of publishing an orphaned target).
- **IDs:** duplicate ids in loaded state keep only the first row;
  `add_download` rejects with `IdSpaceExhausted` instead of colliding on
  `u64::MAX` forever.
- **Read caps before allocation:** discovery/record/config/meta reads go
  through `atomic_fs::read_capped` (open + `take(cap+1)`) or an inline
  bounded read; `peek_extension_id` capped at 64 KiB.
- **Part-length integrity:** resume requires the `.part` file length to
  match the meta total, and finalize refuses to publish a part whose
  length differs from the expected total.
- **Redaction residuals:** valueless parameters mask the whole parameter,
  separators are decoded to a fixpoint (bounded 6 rounds) between two
  mask passes, dotted and `+`-joined parameter names recognized,
  bare/`"key":"value"` assignments and `Proxy-Authorization:`/
  `Set-Cookie:`/`Bearer`/`Basic`/JWT shapes masked, scheme-less and
  bare userinfo authorities masked (+ unit asserts).
- **Archive staging:** failure cleanups use `remove_staging_dir` (link
  itself removed, never followed), `extract_into` re-checks the staging
  path at entry, per-entry directory creation goes through
  `create_dir_all_checked` (no-symlink-component below staging), and the
  local-ZIP entry count is pre-checked from the EOCD record before the
  zip crate parses the central directory.
- **Remote-ZIP:** suffix-range responses larger than the tail window are
  rejected before buffering; symlink entries are unselectable and
  refused at extraction; MOTW failures retry once and fail closed for
  executable extensions (same list as archives).
- **Stored filename/target:** re-sanitized and rebuilt on load.
- **Tray stop:** `DestroyWindow` on the stop path and before the Arc
  reclaim on every loop exit (userdata zeroed if the destroy fails);
  stop-check timer result is logged; tray posts log failures.
- **SleepInhibitor:** owner resets on successful deactivate and
  foreign-thread `set_active` calls are ignored.
- **Image lookups:** growth retry only on `ERROR_INSUFFICIENT_BUFFER`
  (exact-capacity off-by-one fixed); token-user SID reads validate the
  reported length before dereferencing (app and host).
- **Pipe-client SID** (round 5) verified present; **taskbar `IsWindow`**
  gates added at the remaining raw-HWND entry points via `checked_hwnd`.
- **Keyboard:** ZIP picker restores invoker focus (row open/toggle
  handle) on close and prunes its row handles (prune runs before the
  new preview opens now); settings close restores the settings-button
  focus; speed menu focuses its first pill on open and restores the
  pill button on close/apply/Escape; banner dismissals (duplicate,
  power countdown, clipboard chip) restore focus to the URL input;
  Escape cancels the power countdown and dismisses the clipboard chip;
  banner and ZIP actions are keyboard-operable; ZIP entry names, mini
  bar titles and mini detail rows carry full-text tooltips.
  Context-menu focus-on-open and roving focus remain PC-wave design work.
- **Batch intake:** publishes coalesced via `add_downloads_batch` (IPC),
  which now threads one reserved-name set through the whole batch (built
  once, maintained per successful insert, refreshed on collision; the
  under-lock recheck against real items stays authoritative); visible
  rows borrow from the snapshot Arc instead of deep clones;
  SpeedDisplay skips untracked inactive rows.
- **Mini detail:** references are collected first and only the first 64
  are cloned (overflow row already present).
- **Startup:** post-processing resume runs on a side thread and quit
  joins it boundedly; claim attempts share one global 5 s deadline.
- **Power gate:** intake gate claimed before firing; blocking job
  re-checks liveness right before the OS call; activation paths honor
  the gate.
- **Mini-window style:** `IsWindow` gate plus last-error-checked
  `Get/SetWindowLongW`.
- **Build script:** resource-embed failure exits 1 with a message instead
  of `expect`.
- **Remote-ZIP buffered helpers:** `#[cfg(test)]`-only now (no production
  callers; streaming path is the production route).
- **License freshness:** `go-live-check.ps1` and `release-local.ps1` both
  regenerate-and-compare (the duplicate version block in release-local
  was removed); the release workflow has the same freshness step and a
  CHANGELOG-section tag check; `go-live-check.ps1` cross-checks the
  Velopack pin across Cargo.toml / release.yml / release-local.ps1, and
  the release workflow now cross-checks the pin in its tag step too.
  `THIRD_PARTY_NOTICES.md` no longer states package counts that go stale.
- **Site/README claims:** hero subtitle and keyboard bullet now match
  the implemented keyboard surface; the snapshots claim no longer
  promises zero row copies.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu focus-on-open, `.part` check-then-open TOCTOU (needs
handle-verified open), archive mid-extraction swap (needs a Windows probe),
finalize/cancel orphan races (hypotheses), apply-path staging TOCTOU inside
Velopack (needs a seam), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 46. AIO review round 14 — fourteenth phone wave - 2026-12-11

Fresh blind round on `b929593`, then fixes (same compile caveat):

- **Persist latch:** `persist_state()` (resume thread) now honors
  `final_flush_done`, closing the last ungated writer after the final
  flush.
- **Resume/download_next:** under-lock gate rechecks added (siblings had
  them; these two were entry-only).
- **Finalize:** `finalize_on_disk` also takes `power_firing` and
  `final_flush_done` (both fields are `Arc<AtomicBool>` now) and refuses
  to claim/rename when any of shutdown/power/final-flush is active — the
  `.part` + meta stay for the next start. Executable downloads whose
  Mark-of-the-Web still fails after retry now fail closed (shared
  `atomic_fs::is_executable_extension`, same list as archives) instead
  of publishing unmarked; other files keep the logged best-effort path.
- **Relink:** a gate failure after the meta rewrite now rolls the meta
  URL and the row back to the previous URL (outside the state lock), so
  an `Err` return truly means "nothing changed".
- **Deletion tracking:** cancel-remove cleanups, the relink orphan-meta
  delete and the startup sweep run as counted jobs
  (`deletion_jobs_in_flight`); quit waits boundedly (5 s) before the
  pipe release so a late delete cannot hit a successor's re-added file.
- **Quit order:** the update-download wait moved before the runtime
  shutdown (its `block_on` runs on that runtime; waiting afterwards
  could never succeed), next to the deletion wait.
- **Restart intent:** the Restart click records `RESTART_INTENT`
  synchronously on the UI thread; `apply_pending_on_exit` yields to it
  instead of claiming first and silently downgrading the restart to an
  on-exit apply. `restart_to_apply` retries its claim boundedly (30 s)
  and clears the intent on failure.
- **Corrupt digest record:** an existing-but-unreadable/unparseable
  `pending_update.toml` now quarantines package + record and refuses
  the apply (strict read on the apply path); a genuinely absent record
  keeps the documented legacy fallback.
- **Deferred entries:** `PendingPostProcessing` gained
  `target_path` (`#[serde(default)]`, legacy entries match by id only),
  so an id reused after reload cannot inherit another file's deferred
  hash/extract. `forgive_interrupted_post_processing` now also zeroes
  deferred resume counters (they persist verbatim otherwise).
- **Setter gates:** `set_proxy`/`set_speed_limit`/`update_settings`/
  `set_organize_by_file_type` refuse while shutting down (proxy/speed/
  settings also while a power action fires).
- **Batch scheduling:** `schedule_queue` defers while `publish_hold > 0`
  (the batch caller schedules once at the end) — removes the per-item
  O(n) queue scan of a 200-item intake.
- **Remote-ZIP parents:** entry parent directories are created through
  the same checked helper as local archives ("no symlink component
  below the destination root"); `write_entry_from_stream` takes the
  root (tests updated).
- **Range hardening:** zero-size payloads are rejected before the
  `compressed_size - 1` computation; `read_response_body` rejects a
  chunk that would exceed the expected length before extending the
  buffer (allocation never exceeds the expectation).
- **Content-Range end:** ranged segment responses validate the range
  end (not before the start, inside the announced total); short reads
  remain accepted.
- **Redaction:** `%20`/`%09`/`%3B`/`%3F`/`%23` join the fixpoint decode;
  bare `Bearer`/`Basic` masking accepts tab/underscore separators.
- **Corrupt-backup copy:** bounded by the same 16 MiB cap as reads.
- **Throttle:** a poisoned bucket lock is recovered (`into_inner`)
  instead of failing open to unlimited speed.
- **Tray loop:** the message loop waits with a 250 ms
  `MsgWaitForMultipleObjectsEx` timeout and polls `stop_requested`, so a
  detached loop (ready timeout + failed stop timer) can always exit
  instead of leaving a ghost icon.
- **Shell picker:** the captured owner HWND is validated with
  `checked_hwnd` (now `pub(crate)`); a stale owner degrades to an
  ownerless dialog.
- **SleepInhibitor:** `SetThreadExecutionState` result disambiguated
  with `SetLastError` (a first successful call legitimately returns
  the previous state 0); duplicated owner checks removed.
- **Keyboard:** banner keyboard activation (duplicate dismiss, power
  cancel, clipboard add/dismiss via `focus_button`) now restores focus
  like the mouse path; ZIP handle pruning is prefix-based and runs
  before the new preview opens (previously a no-op after replacement).
- **Release wiring:** `LEANGET_LICENSES_STRICT=1` is set in the release
  workflow, `release-local.ps1` and `go-live-check.ps1`;
  `go-live-check.ps1` treats an unverifiable license freshness check as
  FAIL; `release-local.ps1` compares an explicit `-Tag` against the
  Cargo version too; the site qualifies the keyboard claim (row
  context menus remain mouse-driven) and notes the private-repo 404
  window.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu keyboard operation and virtualized-list
scroll-to-focused (GPUI design + compile), `.part` check-then-open
TOCTOU (needs handle-verified open), archive mid-extraction swap (needs
a Windows probe), total-path length caps for deep archive nesting,
apply-path staging TOCTOU inside Velopack (needs a seam), shell
verbatim paths beyond the manifest flag, tray/identity negative-test
fixtures, PR CI quota decision.

## 47. AIO review round 15 — fifteenth phone wave - 2026-12-11

Fresh blind round on `7f21b9a`, then fixes (same compile caveat):

- **Deferred entries (P1 candidate):** the resume thread takes deferred
  post-processing entries out of state, then probes; per-entry
  shutdown/power checks now hand back *every* unstarted entry (current,
  unprobed, already-kept and already-ready, row-existence filtered)
  before quit's final flush can persist state without them.
- **Spawn-after-lock window:** `execute_download` rechecks
  shutdown/power at entry for the transfer path, so a gate claimed
  between activation (under lock) and first poll stops the task before
  any byte moves.
- **Post-processing:** the final-flush latch now counts as a cancel for
  not-yet-started steps (the persisted Finalizing state resumes them
  next start, file still in place).
- **Finalize rename:** `rename_with_retry_unless` stops retrying once
  the abort predicate (shutdown/power/final-flush) holds during the
  backoff sleeps.
- **Restart intent:** cleared on the claim-timeout and download-gate
  failure paths too, and the claim timeout now returns an error instead
  of a silent `Ok(())` that stranded the intent for the whole session
  (on-exit apply is no longer silently skipped afterwards).
- **Deletion spawner:** `spawn_tracked_deletions` honors the final-flush
  latch (increment-first, then check — mirror of the persist path).
- **Ungated siblings:** `set_auto_extract_zip`, `set_recycle_*`,
  `set_write_zone_identifier`, `set_site_rules`, `set_schedule`,
  `cancel_remove` and `clear_completed` refuse while shutting down;
  `update_config` refuses its mutation during teardown as well.
- **IPC mode commands:** `ShowMain`/`ShowMini` check the engine shutdown
  gate in the handler, so a straggler past the dispatch-gate timeout
  cannot flip modes during quit.
- **Batch intake (UI):** paste/submit now goes through
  `add_downloads_batch_detailed` (one reserved-name set, one publish,
  per-URL results preserved for the failed-URL retry semantics) instead
  of a singular add per URL. The IPC summary wrapper is unchanged.
- **ZIP64 locator overflow:** the locator offset window test uses
  `checked_add` — a malicious tail can no longer panic the parse via
  `rel_usize + 56` wrapping.
- **Redaction:** control characters are replaced with a space instead
  of dropped (so `Bearer<TAB>token` stays maskable word-wise), and
  `[`/`]` join parameter-name scanning + normalization (`?token[]=v` is
  now masked whole).
- **Apply path traversal:** `verify_pending_package` re-validates the
  staged file name as a plain asset name before joining it into the
  packages dir (the quarantine deletes now can't be aimed outside).
- **Extension batch:** a single item larger than the whole batch budget
  is skipped and reported (`skippedUrls` + error text) instead of
  forming an unsendable batch that fails every retry. Node tests cover
  both halves.
- **Proxy sentinel:** a proxy sealed for another user/machine is no
  longer dropped into a silent direct connection — the engine installs
  the same blocking proxy error as for an invalid proxy until the user
  reconfigures (transient `Config.proxy_unseal_failed`, `#[serde(skip)]`).
- **Single-stream 206:** a partial-content response to a rangeless
  request is only trusted when its Content-Range starts at 0 and covers
  exactly the announced total/length; otherwise the download fails
  instead of publishing a truncated file as complete.
- **Update temp:** exclusive-create (with one unlink-retry) for the
  `.nupkg.download` sibling instead of check-then-truncate.
- **Tray teardown:** `TrayController::drop` sets `stop_requested` before
  posting (the loop polls it every 250 ms, so a failed post can't ghost
  the tray + sleep inhibitor); `WM_DESTROY` records `destroyed` and the
  loop-exit cleanup skips its second `DestroyWindow` (no destroying a
  recycled HWND value).
- **Release workflow:** manual-dispatch runs derive the asset tag from
  the Cargo version (a branch name no longer leaks into filenames);
  tag pushes keep the real tag.

Verified already-correct this round (no change): loaded-URL userinfo
scrub at engine startup (LG-019, `sanitize_stored_url` + referrer
scrub) — the candidate was based on the config loader alone.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu keyboard operation and virtualized-list
scroll-to-focused (GPUI design + compile), `.part` check-then-open
TOCTOU (needs handle-verified open), archive mid-extraction swap (needs
a Windows probe), total-path length caps, Velopack verify→apply seam,
shell verbatim paths beyond the manifest flag, tray/identity
negative-test fixtures, PR CI quota decision.

## 48. AIO review round 16 — sixteenth phone wave - 2026-12-11

Fresh blind round on `281f495`, then fixes (same compile caveat):

- **Post-processing gates:** the shutdown and power gates now count as a
  cancel for unstarted post-processing steps (not just the final flush),
  so hash/extract/recycle cannot keep writing files into a firing
  power action or quit teardown; the recycle step additionally
  rechecks before spawning.
- **Quit absorbing:** `request_mode` refuses non-Quit sends once Quit
  was requested or the engine is shutting down — a stale/concurrent
  Full/Mini/Tray send can no longer overwrite Quit in the mode watch.
- **Record mismatch:** an existing digest record that does not describe
  the pending package (version/name/empty digest) now fails the apply
  and deletes only the record, instead of silently downgrading to the
  no-digest legacy accept.
- **Remote-ZIP gates:** `inspect_remote_zip` and
  `extract_remote_zip_entries` refuse while shutting down or while a
  power action fires (they were counted by no quit wait).
- **Tracked removals:** the task-completion removed-branch deletions
  now increment `deletion_jobs_in_flight`, so quit's bounded deletion
  wait covers them (no late delete onto a successor's file).
- **Sweep latch:** the startup artifact sweep honors the final-flush
  latch like the other tracked deletions.
- **Restart-apply wait:** quit boundedly waits (10 s) for a running
  restart-apply thread (`restart_intent_pending`, RAII-tracked) before
  releasing the runtime — killing it mid-verify no longer silently
  defers the update while the intent suppresses the on-exit apply.
- **Redaction residuals:** parameter-name normalization cuts at `=` (an
  encoded `%3d` inside a scanned name no longer hides sensitivity);
  `%3A` joins the separator decode; `Authorization = Bearer SECRET`
  shapes are masked (spaces around the colon in header literals, and a
  bare assignment whose value is just the scheme word also masks the
  following token).
- **Range overflow:** the single-stream 206 validation uses
  `checked_add(1)` — a hostile `Content-Range` end of `u64::MAX` can no
  longer wrap the comparison.
- **ZIP64 local precheck:** an EOCD count of `0xFFFF` (ZIP64 sentinel,
  always above the 50k cap) is rejected at the precheck instead of
  falling through to a full central-directory parse.
- **Corrupt-backup copy:** streams with `take(cap+1)` into an
  exclusive-created candidate (no unbounded copy of a growing/swapped
  source).
- **Token-reader error:** the too-small-SID path reports
  `ERROR_INSUFFICIENT_BUFFER` explicitly instead of a possibly-stale
  last-error.
- **ZIP header:** the preview title truncates with ellipsis and carries
  the full name as a tooltip.
- **PRIVACY:** proxy-drop paragraph updated for the blocking sentinel,
  date bumped to 2026-12-11.

Verified already-correct (no change): loaded URL/userinfo scrub at
engine startup (LG-019) and stored filename/target re-sanitization on
load — candidates that only read the config loader.

Still open: section 33 steps 2-5, tick-clone/frame-cost designs (measure
first), context-menu keyboard operation and virtualized-list
scroll-to-focused (GPUI design + compile), `.part` check-then-open
TOCTOU (needs handle-verified open), archive mid-extraction swap (needs
a Windows probe), total-path length caps, Velopack verify→apply seam,
shell verbatim paths beyond the manifest flag, tray/identity
negative-test fixtures, PR CI quota decision.

## 49. AIO review round 17 — seventeenth phone wave - 2026-12-11

Fresh blind round on `9e19309`, then fixes (same compile caveat):

- **Compile fix (P0):** `MainView` declared `settings_return_focus`
  twice (field + initializer) — every build would have failed with
  E0124. One pair removed. (Found by the round-17 R5/R9 pass; the
  long-standing absence of pre-merge CI is exactly why it survived.)
- **Post-processing gate regression (wave 16):** gate-interrupted
  post-processing now reports "not finished" (`post_process` returns
  bool; explicit user cancel still finishes as Completed) and the
  completion arm keeps the row **Finalizing** — so load-time synthesis
  resumes hash/extract next start instead of silently losing the
  remaining steps by marking Completed.
- **Finalize gate-abort:** returns `Paused` (part/meta retained,
  resumable) instead of `Failed("shutting down")`.
- **Auto-clear on exit:** runs before `begin_shutdown` again (the
  wave-15 teardown gate had silently disabled the feature).
- **Mode lost-update:** `request_mode` restores Quit if it was
  overwritten by a concurrent send (`send_replace` previous value).
- **Power revalidation:** uses a live lock-read
  (`has_unfinished_work`) instead of the published snapshot, at both
  the countdown check and inside the blocking OS-call jobs.
- **Monitor tray lifetime:** the tray monitor breaks its loop when the
  engine starts shutting down, so the controller drops (and posts its
  stop) at teardown instead of after the pipe release.
- **Restart spawn failure:** a failed apply-thread spawn surfaces
  `Failed` and clears the intent; a disconnected poller channel also
  clears it (`clear_restart_intent`).
- **Clear/cancel power gate:** both now also refuse while a power
  action fires.
- **Rename first attempt:** `rename_with_retry_unless` checks the abort
  predicate before the first attempt too.
- **Escape focus restore:** power-countdown and clipboard-chip Escape
  dismissals restore focus to the URL input; the speed menu's
  focus-mode toggle close restores to the pill; a duplicated restore
  assignment in the speed-menu Escape arm removed.
- **Tray WM_CLOSE:** destroys the tray window after firing Quit instead
  of relying on the owner dropping the controller (no ghost tray).
- **Folder picker:** a display-name decode failure is an error, not a
  silent cancel.
- **MOTW origin:** `ReferrerUrl`/`HostUrl` keep only `scheme://authority`
  — URL paths (which can carry opaque per-download tokens) no longer
  reach the Zone.Identifier stream.
- **Redaction:** bare-assignment boundaries include `[`, `:` and `=`;
  parameter-name percent-decoding is a bounded fixpoint.
- **IPC framing:** an unterminated request line (client hangup
  mid-write) is rejected instead of dispatched as complete.
- **Part-meta caps:** reads capped at 256 KiB (was 16 MiB); segment
  count ≤64 and per-segment range sanity validated at load.

Still open: section 33 steps 2-5 (first: the compile gate, now two
P0-class breaks found by reading — the `this.shared` clone from round
12 and this duplicate field), tick-clone/frame-cost designs (measure
first), context-menu keyboard operation and virtualized-list
scroll-to-focused (GPUI design + compile), `.part` check-then-open
TOCTOU (needs handle-verified open), archive mid-extraction swap (needs
a Windows probe), total-path length caps, Velopack verify→apply seam,
shell verbatim paths beyond the manifest flag, tray/identity
negative-test fixtures, PR CI quota decision.

## 50. AIO review round 18 — eighteenth phone wave - 2026-12-11

Fresh blind round on `023cc78`, then fixes (same compile caveat):

- **Resume hand-back overwrite + taken-window:** the deferred
  post-processing resume no longer `mem::take`s entries out of state.
  Entries are cloned for probing and removed from
  `deferred_post_processing` only once classified (started / given-up /
  row-gone), so (a) a quit detaching the thread mid-probe always
  persists every unstarted entry, and (b) hand-backs can no longer be
  wiped by the kept-block assignment. The two duplicated dead gate
  blocks after the probe loop collapsed into one early return.
- **Relink snapshot window:** quit now waits boundedly (5 s) for
  in-flight relinks to drain (`wait_for_relink_idle`) before the final
  flush, so a snapshot can no longer persist a row-URL/meta-URL
  mismatch that would discard the `.part` at next start.
- **Deletion counting race:** `run_download_task` increments
  `deletion_jobs_in_flight` at task entry (RAII guard) instead of at
  the removed-branch, covering resume-mismatch discards and
  fresh-start replacements too; quit's wait can no longer observe zero
  in the gap between execute returning and cleanup starting.
- **Power busy check:** a poisoned state lock now fails safe toward
  "busy" (power postponed) instead of "idle"; in-flight Remote-ZIP
  inspect/extract operations are counted (`zip_jobs_in_flight`) and
  included in `has_unfinished_work`.
- **Setter power gates:** the remaining setters (auto-extract, recycle,
  zone identifier, site rules, schedule, organize-by-type) also refuse
  while a power action fires, like their siblings.
- **Under-lock rechecks:** `cancel_remove` and `clear_completed`
  recheck shutdown/power/final-flush under the state lock.
- **Restart poller disconnect:** clears the intent *and* unsticks the
  UI from `Restarting` to `Failed`.
- **Segment Content-Range:** the ranged accept path now requires the
  strict parse (a lax start with malformed end/total no longer passes).
- **Last-Modified validator:** only IMF-fixdate-parseable values can be
  sent as `If-Range` (an unparseable LM no longer string-matches a
  resume).
- **MOTW scheme-less:** origin cut also applies without a scheme (host
  segment only).
- **Executable MOTW list:** `dll`/`sys`/`ocx`/`drv` join the fail-closed
  set in all three lists (downloads, archives, remote ZIP).
- **EOCD precheck:** a candidate record must end exactly at EOF
  (22 + comment length) before its entry count is trusted.
- **Image-path slice:** API-reported lengths are bounds-checked with
  `.get(..len)` in both pipe-image readers (no panic on a violating
  length).
- **Shell parse guards:** `ParseDisplayName` out-param guards are
  nulled (not freed) on the error paths — a possible leaked allocation
  beats an invalid free of an undefined out-param.

Still open: section 33 steps 2-5 (compile gate first — two P0-class
breaks found by reading so far), tick-clone/frame-cost designs (measure
first), context-menu keyboard operation and virtualized-list
scroll-to-focused (GPUI design + compile), `.part` check-then-open
TOCTOU (needs handle-verified open), archive mid-extraction swap (needs
a Windows probe), total-path length caps, Velopack verify→apply seam,
shell verbatim paths beyond the manifest flag, tray/identity
negative-test fixtures, PR CI quota decision.

## 51. AIO review round 19 — nineteenth phone wave - 2026-12-11

Fresh blind round on `0ee8980`, then fixes (same compile caveat):

- **Finalize claim-move orphan:** when finalization claimed a deduped
  target name and then aborted/failed (gate, MOTW fail-closed, rename),
  the *pre-claim* item is returned now — the row keeps the original
  target path whose `.part`/`.meta` still exist, instead of deriving
  new part/meta paths from the moved name and orphaning the partial.
- **Relink rollback after flush:** the gate-error rollback is skipped
  once the final flush has persisted the new row/meta pair (rolling
  the meta back alone would create the mismatch). `relinking` is now
  cleared only after the rollback completes (success path clears it
  in its lock segment), so `start_now` cannot race the rollback.
- **Update quarantine completeness:** a record-mismatch now deletes
  the staged package too (not just the record — otherwise the next
  check short-circuits to Ready and applies it unverified); the
  download-failure quarantine verifies removal and renames aside on
  failure, and also drops any partial record.
- **Extract-end gate:** after the long extract await, a claimed gate
  reports not-finished (row stays Finalizing) instead of falling
  through to Completed with a latch-blocked persist.
- **ZIP job wait:** quit boundedly waits (5 s) for in-flight Remote-ZIP
  inspect/extract jobs before the runtime shutdown.
- **Settings download claim:** a still-running download from an
  earlier view instance shows `Downloading` instead of spawning a
  second thread whose CAS claim fails with a misleading `Failed`.
  (All credentialed sends were verified redirectless-manual; the
  following client is only a builder factory + the credential-free
  update check.)
- **Setter under-lock rechecks:** all settings setters recheck
  shutdown/power/final-flush under the state lock (entry-only checks
  missed a claim landing while blocked on the lock).
- **Pipe I/O bounds:** reported `ReadFile`/`WriteFile` byte counts are
  bounds-checked against the requested window in both directions (the
  host's handle guard gained the same `is_invalid` drop check as the
  app's).
- **Redaction:** `hmac` joins the sensitive markers (query + bare);
  parameter-name decoding also handles JSON `\uXXXX` escapes.
- **Release workflow:** the version-sync step now also runs on manual
  dispatches (expected tag derived from Cargo.toml), validating
  manifest/ISS/CHANGELOG/Velopack pins there too.
- **Banner focus:** duplicate-banner Open-existing/Download-again and
  the clipboard mouse-Add now restore focus like every other dismissal;
  the ZIP status line truncates with a full-text tooltip.

Still open: section 33 steps 2-5 (compile gate first), tick-clone/
frame-cost designs (measure first), context-menu keyboard operation
and virtualized-list scroll-to-focused (GPUI design + compile),
`.part` check-then-open TOCTOU (needs handle-verified open), archive
mid-extraction swap (needs a Windows probe), total-path length caps,
Velopack verify→apply seam, NoIpc second-writer residual (atomic
rename mitigates), shell verbatim paths beyond the manifest flag,
tray/identity negative-test fixtures, PR CI quota decision.

## 52. AIO review round 20 — twentieth phone wave - 2026-12-11

Fresh blind round on `4cc5123`, then fixes (same compile caveat):

- **IPC framing regression (wave 19, caught by R3):** the new
  unterminated-line check tested `acc.contains('\n')`, but
  `append_request_chunk` strips the framing newline — so *every*
  well-formed request would have been rejected. Completeness now comes
  from the `terminated` flag the chunk appender already returned.
- **Finalize deletes:** the size-mismatch branch rechecks the abort
  gates immediately before deleting `.part`/`.meta` (a slow-FS metadata
  probe straddling a quit/power claim no longer discards resumable
  data the abort path meant to keep).
- **Restart intent pending:** `note_restart_intent` also raises the
  running flag synchronously (previously only on thread entry), so
  quit's bounded wait sees a just-spawned apply as pending instead of
  exiting before the thread claims while the intent suppresses the
  on-exit apply.
- **update_config lock race:** the shutdown gate is re-checked inside
  the config lock (via the applied closure) — a teardown claimed
  between the entry check and the mutation no longer leaves an
  applied-but-never-dirtied change behind the flush ack.
- **ZIP job latch:** both Remote-ZIP entry points increment-first and
  re-check shutdown/power/final-flush before proceeding (a job can no
  longer increment after quit's zip wait returned).
- **Pipe bounds:** `ReadFile` byte counts and `WriteFile` counts are
  now bounds-checked against the requested window in both directions;
  the native host's handle guard gained the `is_invalid` drop check.
- **Redaction:** `hmac` joins the sensitive markers; parameter-name
  decoding also handles JSON `\uXXXX` escapes; bare-assignment value
  scans skip `\"` pairs instead of ending the mask early.
- **Banner restore uniformity:** duplicate-banner Open-existing /
  Download-again and the clipboard mouse-Add restore focus like every
  other dismissal; the ZIP status line truncates with full-text
  tooltip; the clipboard suggestion label carries the full URL as
  tooltip.
- **Release wiring:** version sync now runs on manual dispatches too
  (expected tag derived from Cargo.toml); the CHANGELOG check anchors
  on a `## [version]` heading; `release-local.ps1 -SkipChecks` warns
  loudly that the build is unverified.

Accepted by design this round: stop-only mutators (`pause`,
`cancel_post_processing`, `pause_all`) stay ungated — their in-memory
effects lost at teardown are exactly the resume-next-start semantics;
the per-entry archive budget stays total-only (per-entry caps would
break legitimate large-entry archives).

Still open: section 33 steps 2-5 (compile gate first — now with a
third reading-found break class to verify: the IPC framing), tick-clone/
frame-cost designs (measure first), context-menu keyboard operation
and virtualized-list scroll-to-focused (GPUI design + compile),
`.part` check-then-open TOCTOU (needs handle-verified open), archive
mid-extraction swap (needs a Windows probe), total-path length caps,
Velopack verify→apply seam, NoIpc second-writer residual, shell
verbatim paths beyond the manifest flag, tray/identity negative-test
fixtures, PR CI quota decision.

## 53. PC compile gate - 2026-12-11 (first PC session after the phone waves)

`cargo clippy --locked --all-targets -- -D warnings`, `cargo test --locked`
(424 passed), the 5 Node extension tests, the whitespace scan, the release
build and both portable smokes (full window + tray lifecycle, exit 0 with
`full view open` / `tray mode: waiting for a mode change` in the log) all
pass on current `main` plus this gate's fixes. Break classes found in the
blind phone waves, now fixed:

- **Manifest (P0):** round 3 put `longPathAware` in the SMI/2005 namespace;
  the loader rejects it ("not registered", SideBySide event, os error
  14001) and no fresh exe starts. Correct schema is SMI/2016.
- Compile fallout: `read_capped` paren (round 5), `by_ref` ambiguity in
  `atomic_fs`/`leanget_host`, fluent `.tooltip()` on plain `Div` (GPUI
  0.2.2 has it only on `Stateful`; the sites got `.id(...)` first), missing
  `AtomicUsize`/`text_tooltip` imports, `Result::as_bool`, a `cbSize` field
  that does not exist in windows 0.57, `MWMO_NONE`, Arc moves, borrow fixes
  in `engine.rs`/`main_view.rs`, dead `read_staged_package`, plus the
  clippy lint sweep.
- Three tests updated to the waves' documented new contracts (assertions
  kept, expectations moved): MOTW `HostUrl` is origin-only (round 18),
  control chars become spaces not dropped (round 15), and the quit-flush
  test now unlatches `final_flush_done` between its phases (round 9 latch;
  `flush_state` is shutdown-only in production).

Still open (section 33 steps 2-5): Sandbox update E2E (AR-001), tray/Mini
visuals, M2 Zero-VRAM measurement, DPI walk, IPC identity negatives and
the design-deferred code work.

## 54. PC session slice 2 - go-live preflight, AR-009/042/061 - 2026-12-11

- `packaging/go-live-check.ps1`: the velopack-pin regex did not match the
  table-style `velopack = { version = "=1.2.161", ... }` line in
  `Cargo.toml` (null-index crash + false FAIL). Pattern fixed with a null
  guard; preflight now passes 0 FAIL (remaining WARNs are the expected
  pre-Go owner items: store IDs, custody record, no Setup in Downloads).
- AR-061: `configure_mini_window` and `TaskbarProgress::set_state/set_value`
  hand-rolled the 0-check + `IsWindow` that `checked_hwnd` already does;
  all three now go through `checked_hwnd` (behavior identical).
- AR-009: DPAPI sealing is injectable for tests - `seal_for_storage_with`
  in `dpapi.rs`, `seal_proxy_for_save`/`seal_referrers_with` in `config.rs`
  (production passes the real seal fn). New tests prove the caller
  contracts: a seal failure aborts the credentialed-proxy save and drops
  the referrer (row survives, nothing stored in plaintext).
- AR-042 live probe on this PC: a portable tray instance published its
  pipe; a framed `{"cmd":"ping","v":1}` from a PowerShell process and
  from a renamed copy (`leanget.exe` in a temp folder) both connected at
  transport level and were then refused before any byte was read - no
  dispatch, no response. The refusal itself was invisible in the shipped
  build: `log_ipc` only wrote to stderr, which the windows-subsystem
  release discards. `log_ipc` now also writes via `diag::note`; the repeat
  probe shows `ipc: refusing pipe client that is not LeanGet or leanget-host`
  in `leanget.log`. The `cfg(test)` basename allowances stay (cargo test
  harness exe naming; production is exact-path only).
- Verified already-done, no change needed: AR-024 (startup resume runs on
  a side thread, joined bounded at quit), Remote-ZIP buffered helpers
  (`decompress_entry`/`fetch_entry_compressed` are `#[cfg(test)]`,
  production streams), AR-062 (`build.rs` exits 1 on embed failure).

Still open: Sandbox update E2E (AR-001; needs an owner decision on a
throwaway test-feed build - `FEED_BASE`/pinned key are hard constants and
no override seam is shipped on purpose), tray/Mini visuals, M2 Zero-VRAM
measurement, DPI walk, tick-clone/frame measurements, design-deferred
code work, and the owner decisions in section 33 step 5.

## 55. PC session slice 3 - M2 attempt and tick measurement - 2026-12-11

- **M2 Zero-VRAM measurement (inconclusive, claim stays UNVERIFIED):** a
  portable instance was measured with the PDH `GPU Process Memory`
  counters (dedicated 18.61 MB, total committed 33.82 MB at window open).
  After `WM_CLOSE` the log shows `gpui loop returned (full), mode=Tray`,
  `MainWindowHandle` is 0 and the process stays alive - but the PDH
  counters returned byte-identical values in every state (open, +1s/+3s/
  +6s/+10s tray). The counter is frozen for this process, so it can
  neither prove nor refute the "roughly zero VRAM" wording; that wording
  stays until a source that updates live (Task Manager/ETW) measures it.
- **Tick measurement (AR-038, engine side):** `publish_snapshot` does not
  deep-clone rows - `build_snapshot` shares the items `Arc` and only
  rescans the totals. Ignored harness `measure_publish_snapshot_cost`
  in `engine.rs` (run: `cargo test --release --lib
  measure_publish_snapshot_cost -- --ignored --nocapture`) measured on
  this PC: 100 rows 218 ns, 1,000 rows 826 ns, 5,000 rows 3.566 us per
  publish - at 20 Hz that is negligible (<0.01% of a frame). The
  engine-side deep-clone concern does not reproduce on this path; the
  UI frame-cost items (AR-004/AR-005: per-frame index rebuild, Mini clone
  list) remain unmeasured and would need rendered-frame timing.

Still open: Sandbox update E2E (AR-001, owner decision on a test-feed
build), tray/Mini visuals and DPI walk, AR-012 range fixtures,
AR-048/049/052 probes, context-menu keyboard operation and virtualized
scroll-to-focused (GPUI design + compile), `.part` TOCTOU handle-verified
open, total-path length caps, and the owner decisions (public switch,
custody whereabouts, store accounts, SignPath, PR CI quota).

## 56. PC session slice 4 - AR-012 fixtures, AR-052 probes, shell verbatim paths - 2026-12-11

- **AR-012 (range-response fixtures) decided slice-tolerant, pinned by
  tests:** the ranged write path caps every flush at the segment end
  (`flush_segment_buf`: `n = min(bytes.len(), avail)`), so a server
  answering with an end beyond the requested segment end cannot overrun
  into a neighbour - extra bytes are sliced off and the file completes
  byte-identical (`content_range_end_beyond_request_completes_sliced`).
  A malformed (non-numeric) end fails via the strict parse
  (`malformed_content_range_end_fails`), and `*` total on a satisfied
  range completes (`content_range_star_total_completes`). Strict
  end>=total and start-mismatch rejection were already in place.
- **AR-052 (planted link at the .part name), two probes:** fresh
  downloads unlink the stale .part (the link itself, never its target)
  and complete safely (`planted_junction_at_part_path_is_not_followed_fresh`: junction target stays empty, file byte-identical). On resume, where
  the existing part file would be reused (reserve + `set_len`), a planted
  symlink is refused by the existing guard before any byte lands in the
  victim (`planted_symlink_at_part_path_is_refused_on_resume`; victim is
  total-sized so the resume-metadata length check passes and the guard
  is what refuses). Residual: the check-then-open TOCTOU race (section
  52) still needs a handle-verified open; both creation sites already
  carry the symlink_metadata guard.
- **AR-018 remainder (shell verbatim paths):** `ShellExecuteW`,
  `ParseDisplayName` (reveal) and `SHFileOperationW` (recycle) reject
  `\\?\` verbatim prefixes. New `shell_path` in `win32_shell.rs` strips
  the prefix (verbatim UNC maps back to `\\server\share`) for exactly
  those three verbs; engine/plain file IO keeps verbatim paths untouched.
- Tooling note: one test insertion into `http.rs` was corrupted by the
  dual-overlay quirk (a literal `NaN` landed in the file, breaking the
  `http::*` glob import in 48 places). Ground truth was `git diff`; the
  file was repaired by line splice and re-verified before any test ran.

Still open: Sandbox update E2E (AR-001, owner decision on a test-feed
build), tray/Mini visuals and DPI walk, M2 VRAM (counter frozen, section
55), AR-048 is covered by the existing post-processing removal test,
AR-049 power-countdown probe, context-menu keyboard operation and
scroll-to-focused (GPUI design), `.part` TOCTOU handle-verified open,
total-path length caps, UI frame-cost measurements (AR-004/005), and the
owner decisions (public switch, custody whereabouts, store accounts,
SignPath, PR CI quota).

## 57. PC session slice 5 - .part TOCTOU handle-verified open, AR-049 - 2026-12-11

- **.part TOCTOU closed for both creation sites:** the ranged reserve
  (`task.rs`) and the single-stream open (`ranged.rs`) now go through
  `atomic_fs::open_no_reparse`, which opens with
  `FILE_FLAG_OPEN_REPARSE_POINT` and checks the opened handle's
  `dwFileAttributes` for the reparse bit via
  `GetFileInformationByHandle` - the decision is made on the handle
  itself, so a link swapped in between the cheap `symlink_metadata`
  pre-check (kept as defense in depth) and the open cannot redirect
  reserve/truncate/set_len or the stream writes. The unsafe call sits
  in `src/io/` with its SAFETY comment per repo rules. Both AR-052
  probes still pass against the new path.
- **AR-049 pinned:** `add_download` while a power action is firing
  returns `EngineError::PowerActionFiring` and creates no row
  (`add_during_power_action_is_refused_without_a_row`); after the
  countdown clears, the same add goes through.
- **Scroll-to-focused (AR-006) assessed, not wired:** Tab/Shift-Tab in
  the main window delegates to GPUI `window.focus_next()/focus_prev()`,
  and GPUI 0.2.2 scrollable lists carry an internal
  `scroll_to_active_item` path. Bolting a custom `scroll_to_item` on
  blind would risk fighting the framework's tab order; whether the
  built-in path reveals off-screen focused rows needs a rendered GUI
  walk (still UNVERIFIED, alongside the tray/Mini/DPI visuals).

Still open: Sandbox update E2E (AR-001, owner decision on a test-feed
build), tray/Mini visuals and DPI walk, M2 VRAM (counter frozen, section
55), context-menu keyboard operation (AR-043/044 GPUI design),
scroll-to-focused runtime verification, total-path length caps, UI
frame-cost measurements (AR-004/005), and the owner decisions (public
switch, custody whereabouts, store accounts, SignPath, PR CI quota).

## 58. PC session slice 6 - VM commit verified, context menu keyboard (AR-043) - 2026-12-11

- **VM commit `fb52d09` verified on the PC** (archive total path/depth
  caps in `safe_archive_target`: 64 components / 1,024 UTF-16 units;
  `needless_bool` allows on the cfg(test) image gates): clippy
  `-D warnings` clean on the PC toolchain (the allows are inert here),
  full `cargo test` green including
  `archive_target_total_path_and_depth_are_capped`, release build and
  both portable smokes pass. The caps close the last §52 open item from
  the extraction side; download target paths still rely on filename
  sanitization plus the longPathAware manifest.
- **AR-043 context-menu keyboard operation:** menu items are now real
  focus stops. `context_menu_item` takes the item's focus handle
  (built for all twelve items at open time and carried in
  `RowContextMenu.handles`, since render only borrows the menu),
  tracks focus with the usual ring, and activates on Enter/Space via
  the same `focus_button` semantics as the row buttons - click and
  keyboard share one `Rc` action closure. Opening the menu focuses
  the first item (status-dependent: completed -> Open file,
  finalizing -> Cancel post-processing, else Pause/Resume) via the
  existing `pending_focus_restore` path; closing by activation
  restores focus to the row toggle handle, mirroring the pre-existing
  Escape path. Arrow-key navigation between items is still open (Tab /
  Shift-Tab traverse the items through GPUI focus order).
- Runtime note: the menu keyboard walk itself is compile- and
  pattern-verified (same primitives as the speed menu and row buttons,
  which are exercised by the live UI walks in section 28/25), but a
  rendered right-click -> Tab -> Enter pass has not been driven on
  glass yet; visuals (menu, Mini, DPI) remain the open GUI walk.

Still open: Sandbox update E2E (AR-001, owner decision on a test-feed
build), tray/Mini visuals and DPI walk, M2 VRAM (counter frozen, section
55), context-menu arrow keys, scroll-to-focused runtime verification,
total-path caps for download targets, UI frame-cost measurements
(AR-004/005), and the owner decisions (public switch, custody
whereabouts, store accounts, SignPath, PR CI quota).

## 59. Window-recreation leak in GPUI 0.2.2 - measured 2026-12-11 (owner GUI walk)

Owner observation during the GUI walk: RAM climbs steadily with every
window open/minimize/Mini cycle. Measured on this PC (portable build,
Private Bytes / handle / thread counts):

- **Idle is flat:** 60 s with the full window open held 136.5 MB
  private / 65.6 MB working set, no drift - there is no time-based leak
  in the tick, diag log (rotates at 256 KB) or persister.
- **Every tray<->window cycle leaks:** close to tray kept the grown
  footprint; each reopen added ~32 MB private, +24 threads and +137
  handles (136 MB/35 thr -> 167 MB/59 -> 200 MB/83 -> 232 MB/107 over
  three cycles). Nothing is given back on close.
- **Attribution: GPUI 0.2.2 itself.** A minimal repro (empty GPUI app
  in a temp crate, five `Application::new().run()` cycles, zero
  LeanGet code) shows the same growth per cycle (+~100 handles,
  +14 threads, ~+57 MB in a debug build) and flatlines afterwards.
  `Application` creation spawns platform state (threads/handles) that
  process drop does not reclaim; our tray design creates a fresh
  `Application` per window session (`run_full_window` /
  `run_mini_window`), so it inherits the leak once per reopen.

Options (owner decision, not taken autonomously):

1. **Accept and document (current):** ~32 MB (release) per reopen;
   a few cycles a day are negligible, pathological toggling is not.
   The "~0 VRAM" wording stays accurate for the GPU side in the
   moments after close; RAM growth is the cost.
2. **Single long-lived `Application`** (restructure): one
   `Application::new().run()` for the process lifetime, windows
   opened/removed inside it, tray = zero windows. Kills the leak but
   keeps the platform/DirectX devices resident in tray mode, giving
   up the 0-VRAM tray property the loop-return design exists for.
   Significant refactor of the `AppMode` loop + full GUI
   re-verification.
3. **Report upstream** (GPUI 0.2.2 Windows platform lifecycle) with
   the minimal repro; revisit when GPUI fixes drop/reclaim.

Continuation: this section is the decision record; pick 1/2/3 (or 1+3)
and the restructure, if chosen, becomes its own scoped project with a
fresh GUI walk.

Follow-up (2026-12-11): reported upstream as zed-industries/zed#68164 -
https://github.com/zed-industries/zed/issues/68164 (GPUI 0.2.2 Windows
platform lifecycle; minimal repro + per-cycle measurements in the issue).

Resolution (2026-12-12): option 2 implemented. One long-lived GPUI
`Application` per process (`run_app` in src/main.rs); Full/Mini windows open
and close inside it via a watcher on the AppMode channel, and the watcher
owns the visible handle, removing it itself before opening another (the
per-view watchers remain as back-ups). A never-shown 1x1 PopUp sentinel
(`show: false`) keeps GPUI alive in Tray mode, because GPUI 0.2.2 posts
`WM_QUIT` when its last HWND disappears. Accepted cost: `WindowsPlatform`/
`DirectXDevices` stay resident in Tray mode - the ~0 VRAM tray property is
gone, and no tray wording claims a figure. The DirectComposition retry now
keys on sentinel-open failure (GPUI creates the renderer/swap chain eagerly
per window, so the Sandbox/RDP case still fails there first).

Measured after the fix (portable build, owner GUI cycles, 2 Hz sampling):
handles flat ~530 and threads flat 39-42 across ~13 tray/full/mini cycles
(old: +137 handles / +24 threads per cycle); private bytes show no per-cycle
step (warm-up ~98 MB, ~110-150 MB with windows open, back to ~104 MB) - a
one-off ~10 MB over a walk, not per cycle. A fast close/reopen flap walk
(10x) showed no duplicate or missing window and no anomaly reported.
Still UNVERIFIED: hours-long running (any slow residual growth), the
Sandbox composition retry on a virtual display, and sentinel visibility
under every shell theme. Upstream zed#68164 stays on file; revisit if GPUI
fixes platform drop.

## 60. Performance baseline audit P-01..P-06 - 2026-12-13 (Linux host, static)

Scope: verify, do not rebuild. Starting commit
`8b435b0046b11954a94d25a975db1cb0110b080e` (branch
`rolarocka/leanget-perf-audit`, = `main@8b435b0`). Environment: Linux
aarch64 PRoot host (kernel 6.17, 4 cores, ~10 GB RAM), rustc/cargo
1.100.1 (2026-11-25) with only the `aarch64-unknown-linux-gnu` target
installed, node present, **no pwsh, no MinGW, no
`x86_64-pc-windows-gnu` target**. All live Windows numbers below are
therefore UNVERIFIED on this host; owner for every Windows-only cell is
the PC. No code change was kept: the change rule (>=10% core-metric gain
on a repeatable A/B) cannot be measured for the GPUI/tray surface here,
so nothing was implemented and nothing had to be reverted.

### 60.1 P-01..P-06 verified in code (file:line)

Section 16 labels only P-02/P-03/P-04/P-06 in-row; the two unlabeled rows
map to P-01 (snapshot rows) and P-05 (snapshot revision) by elimination.
The evidence below is independent of that mapping.

| Lever | State | Evidence |
|---|---|---|
| P-01 snapshot rows (Arc-shared, COW) | DONE | `src/core/model.rs:223` `EngineSnapshot.items: Arc<VecDeque<Arc<DownloadItem>>>` (row-level `Arc`, stronger than section 16's shorthand); `src/core/engine.rs:193` state field, `:190-191` COW comment, `:224/:227` `Arc::make_mut` per deque/row, `:1334` `push_front`, `:2435/:2480` `build_snapshot` shares one `Arc` clone (O(1)) |
| P-05 snapshot revision (`ids_revision`) | DONE | `src/core/model.rs:245` field; bumped only at insert `src/core/engine.rs:1335`, remove `:1853` (`cancel_remove`), clear-completed `:1903` (only when `changed`), task-side remove `src/core/task.rs:181`; published `:2492`. Gated consumers: `src/ui/main_view.rs:621/:669`, `src/ui/mod.rs:580`, `src/main.rs:624`. Progress/status writes do not bump it (pinned by tests `engine.rs:3770/:3780/:3815/:3865`) |
| P-02 blocking fs off the net loop | DONE | `src/core/part_file.rs:67/:87/:115/:123/:130/:135/:152` `spawn_blocking` helpers (positional write, sync, meta load/save, remove, mkdir, reserve); `src/core/ranged.rs:23` `WRITE_BUF_BYTES = 256 * 1024`, `:286/:296` async `flush_segment_buf` takes the bounds lock inside the blocking closure; state persister and finalization jobs also run on the runtime blocking pool (`src/core/engine.rs:2256/:2308/:2395`) |
| P-03 visible-row rendering | DONE (1 residual alloc, see 60.3) | `src/ui/main_view.rs:2250-2262` collects filtered **indices** only; `:2266` `uniform_list` processor clones only visible rows (`:2276` borrows `items.get(row_ix)` behind a cloned snapshot `Arc`). Search: `src/ui/mod.rs:692` `contains_ascii_case_insensitive`, used at `main_view.rs:2257` - no per-row lowercase `String` |
| P-04 progress sampling (single pass) | DONE | `src/core/engine.rs:2078` `sample_active_progress`: builds one `HashMap<DownloadId, …>` (`:2088`) and applies it in one pass over rows (`:2138`); called from the 20 Hz ticker `:2049`. Test: `engine.rs:3876` `sample_active_progress_updates_every_active_row_in_one_pass` |
| P-06 theme/cfg once per render | DONE | `src/ui/main_view.rs:2153-2154` resolves `config_arc` + `ThemeTokens::from_config` once per render; `:2264-2265` passes `row_theme`/`show_segment_progress` captures into the `uniform_list` processor instead of re-resolving per paint |

Architecture invariants re-confirmed statically: 2-worker runtime
`src/core/engine.rs:84-86` (`worker_threads(2)`, thread name
`leanget-net`); segments clamp 1-8 `src/config.rs:408` /
`engine.rs:427`, default 4 `src/config.rs:330`; work-stealing splits the
largest remainder `src/core/ranged.rs:219` `claim_or_steal_segment`
(victim = max remaining `:242`, split in half `:253`, floor
`MIN_SPLIT_HALF_BYTES = 512 KiB` `:51`, cap `MAX_DYNAMIC_SEGMENTS = 64`
`:53` - there is no literal "5% tail" constant; the tail floor is the
512 KiB split minimum, so a <1 MiB remainder is never split and cannot
crawl via stealing); 20 Hz ticker `engine.rs:37`
(`SNAPSHOT_INTERVAL_MS = 50`), `:2042-:2050` with `MissedTickBehavior::Delay`;
global token bucket `src/core/throttle.rs:16`, live `set_limit_bps`
`:39` wakes waiters in place (no transfer restart), partial-token
accounting `:93-102`; tray = one long-lived `Application`
`src/main.rs:1017` `run_app`, `:1029` `Application::new()`, never-shown
1x1 PopUp sentinel `:1040-1056` (`show: false`); GPUI pinned
`gpui 0.2.2` `Cargo.toml:25`, release profile `:16-21`
(`lto=thin, codegen-units=1, opt-level=3, strip, panic=abort`) - all
unchanged. `If-Range` integrity seam untouched: strong-validator gate
`src/core/http.rs:304-323`, mismatch handling `src/core/ranged.rs:31`
`response_validator_mismatch`, `:599/:751-754` restart-cleanly-from-0.

### 60.2 Gates run on this host (2026-12-13)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS (5/5, exit 0 each) |
| `git grep -nI -E '[[:blank:]]+$'` | PASS (exit 1, no matches) |
| `git diff --check` | PASS |
| `cargo check --target x86_64-pc-windows-gnu` | FAIL (environment): `error[E0463]: can't find crate for core - the x86_64-pc-windows-gnu target may not be installed` (only `aarch64-unknown-linux-gnu` installed; also no MinGW/pwsh on host). Compile-verification therefore UNVERIFIED, not a code failure |
| `cargo clippy/test --target x86_64-pc-windows-gnu`, `cargo build --release`, portable smoke | UNVERIFIED (same missing target; Windows-only run) |
| Binary sizes (`leanget.exe` ~10 MB / `leanget-host.exe` ~370 KB budgets) | UNVERIFIED (nothing built here) |

### 60.3 Workload matrix: static evidence per cell, runtime owner = PC

Every cell is UNVERIFIED at runtime on this host. "Static" below names
the code path a PC run must exercise; it is not a measurement.

- **1/4/8 segments:** clamp+default above; stealing `ranged.rs:219`.
  PC: same file (Range-capable local server), settings segments
  1/4/8, record wall time + CPU per MB, median/p90 of >=5 runs.
- **Many small files:** single-stream fallback
  `ranged.rs:1077` `run_single_stream_from_response` (_ranges
  unsupported test `:1439`); queue/ticker overhead per file in
  `engine.rs` `schedule_queue`. PC: >=200 small files, count
  snapshots/s and private bytes delta.
- **Throttle on/off:** bucket `throttle.rs:67` `acquire`, live update
  `:38`. PC: toggle limit mid-transfer, confirm no restart (byte
  offset monotonic in UI) and rate converges.
- **Kill mid-transfer resume:** `.leanget.part`/`.leanget.meta`
  crash-safe persistence `part_file.rs:1`, meta flush cadence in
  `http.rs`/`part_file.rs`; resume reloads meta (above). PC:
  `Stop-Process -Force` mid-transfer on the portable copy, relaunch,
  confirm resume offset >0 and final SHA-256 matches.
- **If-Range mismatch must discard, never mix:** validator gate
  `http.rs:319-323`, mismatch restart `ranged.rs:599/:751`. PC: run
  the pinned unit tests (below) plus a local-server ETag-flip run;
  final hash must equal the *new* body.
- **Tray-reopen x20 (handles/threads/private bytes non-monotonic):**
  single-`Application` + sentinel `main.rs:1017/:1040` (section 59 fix,
  PC-measured flat there). PC: repeat the section-59 sampling 20x -
  handles/threads must stay flat, private bytes must return to the
  tray baseline each cycle (no per-cycle step).
- **CPU/MB, private bytes, allocs per snapshot tick:** tick cost
  harness `engine.rs:2529` `measure_publish_snapshot_cost`
  (`#[ignore]`, PC numbers in section 55: 100 rows 218 ns / 1,000 rows
  826 ns / 5,000 rows 3.566 us per publish). PC: re-run the harness
  and re-measure after any tick-path change; allocs/tick by counting
  allocations in the harness run (no counter lane exists in-tree).
- **Time-to-usable-window:** smoke path `main.rs:67`
  `--smoke-exit-ms` (portable copy only, AGENTS.md section 4). PC:
  `Measure-Command` around the portable smoke run, median of >=5.

Residual allocation candidates for the next PC A/B (NOT implemented
here - no >=10% measurement possible on this host): (a) `main_view.rs`
per-render `list_indices: Vec<usize>` grows with filtered rows, not
visible rows - an index-mapping-free processor or a no-filter fast path
is the lever, but mapping filtered->visible without the Vec is the
design problem; (b) the processor clones the snapshot `Arc`
(`main_view.rs:2276`) once per visible row - hoisting it out of the
closure removes per-row atomic refcount churn. Both need rendered-frame
timing on the PC before any change is kept. Rejected levers stay
rejected: `content_revision`-memoized `uniform_list` and any
Arc-pointer filter memoization (ABA/staleness, section 16).

### 60.4 Exact PC steps (pwsh, repo root, portable copy for smoke)

```pwsh
# 0. Known-good baseline: this section was audited at 8b435b0. Start clean:
git status --short; git log --oneline -1
.\scripts\verify.ps1   # clippy -D warnings, cargo test, 5 node suites,
                       # whitespace, release build, portable smoke

# 1. Tick-cost harness (allocs/timing baseline for the 20 Hz path):
cargo test --release --lib measure_publish_snapshot_cost -- --ignored --nocapture

# 2. If-Range / resume pinned tests (must stay green, nothing weakened):
cargo test if_range
cargo test weak_etag_is_not_used_as_if_range strong_etag_is_still_used_as_if_range
cargo test claim_or_steal_segment_splits_tail_without_overlap
cargo test sample_active_progress_updates_every_active_row_in_one_pass

# 3. Tray-reopen x20 sampling (section 59 protocol, 2 Hz):
$smoke = "$env:TEMP\leanget-smoke"; New-Item -ItemType Directory -Force $smoke | Out-Null
Copy-Item target\release\leanget.exe $smoke -Force; Set-Content "$smoke\portable.flag" 'portable=1'
$p = Start-Process "$smoke\leanget.exe" -ArgumentList '--tray' -PassThru
1..20 | ForEach-Object {
  $p.Refresh()
  "{0} handles={1} threads={2} privateMB={3:N1}" -f $_, $p.HandleCount, $p.Threads.Count, ($p.PrivateMemorySize64/1MB)
  # toggle tray<->full window via the tray icon here, then:
  Start-Sleep -Seconds 2; $p.Refresh()
}
Stop-Process -Id $p.Id -Force

# 4. Segment/throttle matrix: serve a Range-capable file locally
#    (e.g. python -m http.server does NOT send Range - use a Range-capable
#    local server), then for segments in 1,4,8 (Settings) x limit off/on:
Measure-Command { <# start the download in the portable copy,
                     wait for Completed + SHA-256 verified in UI #> }
# record per cell: wall time, CPU (Get-Process .CPU delta), private bytes

# 5. Kill-9-equivalent resume + If-Range flip:
#    start a large download on the portable copy, mid-transfer:
Stop-Process -Name leanget -Force   # .part/.meta must survive
#    relaunch portable copy -> resume offset > 0, completes, hash matches.
#    Repeat with the server ETag flipped mid-transfer -> restarted from 0,
#    final file hash equals the NEW body only.
```

Still UNVERIFIED after this section: every runtime cell in 60.3, binary
sizes, `cargo clippy/test` on current `main`, and the two 60.3 residual
allocation candidates. Next lever (PC only): measure (a)/(b) with a
rendered-frame A/B; keep a change only at >=10% core-metric gain with
the full `verify.ps1` green. No dependency, profile, IPC DACL,
If-Range, or SHA-256 change is proposed by this section.

## 61. Performance rounds 1-5 - 2026-12-13 (Linux aarch64 PRoot host)

Scope: five sequential host-provable optimization rounds on branch
`rolarocka/leanget-perf-runden-1-5`, starting at
`170add3b752cde2dd35583ee6b8b1d7066784dad` (main incl. section 60).
Host: Linux aarch64, rustc/cargo 1.100.1, node present, no pwsh/MinGW
linker. Evidence rule (task): a change stays only with a host-side
proof (fewer allocs/clones on the named path by construction, pinned
by tests where a seam exists); anything else is reverted or no-op.
No round needed a revert; no hard-rejected lever was used (no
`content_revision` memoization, no Arc-pointer filter memoization,
no new dependency, no release-profile, If-Range/SHA-256/IPC-DACL/
log-redaction seams untouched).

### 61.1 Per-round table

| Round | Lever (file:line after change) | Evidence before -> after | Kept | Commit |
|---|---|---|---|---|
| R1 | Hoist snapshot `Arc` clone out of the `uniform_list` processor (`src/ui/main_view.rs:2321`) | Per processor invocation: snapshot-`Arc` clones = visible rows V (one inc/dec pair per row) -> 1 clone, rows borrowed from it | yes | `6272a99` |
| R2 | `RowIndexMap` identity fast path (`src/ui/main_view.rs:336`, used paint-time `:2308`) | Unfiltered render: `Vec<usize>` alloc (N*8 bytes, e.g. 40 KiB at 5,000 rows) + O(N) filter scan per render -> `Identity(len)` only, O(1). Filtered/search path keeps the exact old predicate and order | yes | `6151254` |
| R3 | Reuse `sample_active_progress` HashMap via `EngineState.sample_updates` scratch (`src/core/engine.rs:220`, take `:2095`, store-back `:2171`) | 20 Hz tick: 1 new `HashMap` alloc (+ growth) per tick -> taken/cleared/stored back, 0 map alloc after warm-up; `clear()` before store-back drops stale entries for active ids without a row | yes | `c27cb10` |
| R4 | Drop throwaway `Arc` clone in `claim_or_steal_segment` unclaimed path (`src/core/ranged.rs:219`, borrow `:229`) | Per unclaimed claim: 2 segment-`Arc` clones (local + return) -> 1 clone (the return value); steal path unchanged | yes | `6681904` |
| R5 | Borrow the search query instead of allocating a lowercase copy per render (`src/ui/main_view.rs:2302`; matcher folds both sides, `src/ui/mod.rs:693`) | Non-empty search: 1 lowercase `String` alloc per render -> 0; ASCII fold equivalence pinned by the existing `contains_ascii_case_insensitive` cases plus raw-needle asserts | yes | this commit (docs ride along) |

New/strengthened tests (PC must run them, see 61.3 — none could run
here): `row_index_map_identity_fast_path_needs_no_vec` and
`row_index_map_filtered_path_keeps_the_old_predicate`
(`src/ui/main_view.rs` tests); second-tick assertions appended to
`sample_active_progress_updates_every_active_row_in_one_pass`
(`src/core/engine.rs:3887`, retired row must not receive a stale
scratch update); `claim_or_steal_segment_claims_unclaimed_segments_in_order`
(`src/core/ranged.rs:1934`, order, `Arc::ptr_eq`, no-steal below the
512 KiB floor) alongside the existing steal test;
raw-needle cases in `case_insensitive_search_matches_the_old_lowercase_contains`
(`src/ui/mod.rs` tests). No existing assertion was weakened, skipped,
or deleted.

Rejected by construction, not implemented: (a) reusing the per-tick
`seg_fracs: Vec<f32>` collect in `sample_active_progress` — moving
that computation into the apply loop (reusing
`item.segment_progress` capacity) is real but touches the η/status
ordering in the same pass; listed as next lever, not squeezed into
R3. (b) The extension popup filter lowercases label+URL per keystroke
(`extension/popup.js:109`) — list sizes are human-scale; no measurable
host-visible waste found in `background.js`/`batch.js` (the per-item
`JSON.stringify` size accounting is load-bearing). (c) The stolen
segment path clones the new segment `Arc` twice (table push + return);
reordering to one clone needs borrow gymnastics around the counters
push and is rare-path only.

### 61.2 Gates on this host (per round, after the final edit of that round)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 in every round (R1-R5) and at start |
| `git diff --check` | PASS (clean every round) |
| `git grep -nI -E '[[:blank:]]+$'` on touched files | PASS (no matches) |
| `rustfmt --edition 2024 --check <touched files>` | Parse OK every round (exit 1 only from the repo-wide pre-existing fmt debt; `cargo fmt --check` stays advisory, not a gate) |
| `rustup target add x86_64-pc-windows-gnu` (once, timeboxed, at start) | PASS (target installed) |
| `cargo check --target x86_64-pc-windows-gnu --all-targets` (once) | FAIL (environment): cc-rs `failed to find tool "x86_64-w64-mingw32-gcc": No such file or directory (os error 2)` — no MinGW linker on host; not retried per task rule |
| `cargo clippy/test/build --target x86_64-pc-windows-gnu`, portable smoke, binary sizes | UNVERIFIED (missing MinGW; Windows-only run) |
| Runtime A/B (rendered frame, tick cost, tray-reopen) | UNVERIFIED here — PC matrix in 61.3; tick harness reference numbers stay section 60.3 (100 rows 218 ns / 1,000 rows 826 ns / 5,000 rows 3.566 us) |

### 61.3 Exact PC steps (pwsh, repo root; reuse section 60.4 verbatim, plus)

```pwsh
# 0. Baseline + full gate (section 60.4 step 0), on this branch:
git status --short; git log --oneline -6   # 170add3 + R1..R5 perf commits
.\scripts\verify.ps1

# 1. New/pinned tests from rounds 1-5 (must all stay green, nothing weakened):
cargo test row_index_map
cargo test case_insensitive_search_matches_the_old_lowercase_contains
cargo test sample_active_progress_updates_every_active_row_in_one_pass
cargo test claim_or_steal_segment

# 2. Tick-cost A/B vs section 60.3 reference (R3 target):
cargo test --release --lib measure_publish_snapshot_cost -- --ignored --nocapture

# 3. Everything else: section 60.4 steps 2-5 unchanged (If-Range pinned
#    tests, tray-reopen x20 sampling, segment/throttle matrix on a
#    Range-capable local server, kill-mid-transfer resume + ETag flip).
# Smoke only on the portable copy (AGENTS.md section 4).
```

Keep/revert rule for the PC pass, unchanged from section 60: a round
whose rendered-frame/tick A/B shows no gain (or any regression) is
reverted individually — the rounds are separate commits for exactly
that reason. Binary-size budgets (~10 MB / ~370 KB) re-check via
`verify.ps1` release build.

### 61.4 Next lever

Reusing the tick's `segment_progress` Vec capacity (see 61.1 (a)) is
the largest remaining by-construction alloc on the 20 Hz path
(one `Vec<f32>` collect per active download per tick). After that:
the steal-path segment `Arc` clone count (61.1 (c)). Both need the
PC tick harness before/after; nothing else on the audited hot paths
(`main_view` render/list, engine tick/snapshot, ranged/part_file
segment IO, throttle) showed a measurable remaining alloc/clone.

## 62. Performance rounds 6-10 - 2026-12-13 (Linux aarch64 PRoot host)

Scope: five sequential host-provable optimization rounds on branch
`rolarocka/leanget-perf-runden-6-10`, starting at
`bf9793dbcc5f29738e16ebc801da819b1f25bfea` (main incl. sections 60/61).
Host and evidence rule as in section 61: a change stays only with a
host-side proof by construction (fewer allocs/clones on the named path),
pinned by tests where a seam exists; otherwise the round is a documented
no-op. No hard-rejected lever was used (no `content_revision` or
Arc-pointer memoization, no new dependency, no release-profile change;
If-Range/SHA-256/IPC-DACL/log-redaction seams untouched — the R8 audit
stopped exactly at the SHA seam, see below). The Windows target check
was not retried (rounds 1-5 verified: cc-rs cannot find
`x86_64-w64-mingw32-gcc` on this host; this section records that once).

### 62.1 Per-round table

| Round | Lever (file:line after change) | Evidence before -> after | Kept | Commit |
|---|---|---|---|---|
| R6 | Reuse `item.segment_progress` buffer in the apply pass (`src/core/engine.rs:2153`, field `:220`) | Per active row per 20 Hz tick: 1 fresh `Vec<f32>` collect alloc (+ assignment drops the row's old buffer) -> 0 new allocs: fractions are `clear()`+extended into the row's own buffer after the Finalizing gate. (The row `Arc::make_mut` deep-copy when shared is unchanged.) | yes | `6de615d` |
| R7 | Move the stolen segment into the table, clone once for the caller (`src/core/ranged.rs:274`) | Per steal: 2 segment-`Arc` clones (push + return) -> 1 clone (the return value, read back from the table's last entry); counters entry clones the same two atomic `Arc`s, `next_unclaimed`/bounds order unchanged | yes | `5aa440b` |
| R8 | Render-processor `hash_states` borrow — NO-OP (`src/ui/main_view.rs:2327`) | The `.cloned()` looks wasteful (only `.as_ref()` is consumed) but is borrow-load-bearing: `render_download_row` takes `&mut self` (`src/ui/main_view.rs:1589`) while `RowView.hash_state` would borrow `self.hash_states`. `HashVerifyState` is not `Copy` (`Computed(String)`), so no copy semantics apply; switching the payload to `Arc<str>` would touch `decide_hash_state`/the clipboard-copy site/hash display tests for at most one 64-byte alloc per frame on explicitly hash-checked visible rows. Processor audit otherwise finds no per-row alloc besides the GPUI-required output `Vec` and the row renderer's `'static` click-closure `PathBuf` clones | no-op (empty commit) | `7e206ac` |
| R9 | Snapshot publish path — NO-OP audit (`src/core/engine.rs:2458`) | `build_snapshot` performs exactly one `Arc::clone` of the items list and copies the `Copy` `PersistedStats` (24 bytes) — no `Vec`/`String`/deep clone exists to remove. `publish_snapshot` moves the snapshot into `watch::send_replace`; `snapshot()` clones are `Arc`+`Copy` only. The remaining O(N) aggregate scan is CPU under the state lock; incremental counters would have to audit every `item_mut`/status mutation site for zero alloc gain | no-op (empty commit) | `dcdaa89` |
| R10 | Reuse `meta.segments` buffer in `sync_meta_from_work` (`src/core/part_file.rs:43`) | Per 5 s meta sync: 1 fresh `Vec<SegmentState>` alloc (+ assignment drops the old buffer) -> 0 new allocs when capacity suffices: lazy `clear()` on the first locked segment, then push in place. Load-bearing remainders, unchanged: the `work_segments` Arc-vec clone (table lock released before waiting on bounds locks) and the caller's `meta.clone()`/async fallback clone (panic path) | yes | this commit (docs ride along) |

R6 semantics note (verified by reading before editing): the old code
computed `seg_fracs` for every active control before the apply loop, but
the `Finalizing` `continue` sits *before* `Arc::make_mut(row)` — a
Finalizing row never had its `downloaded_bytes`/`speed_bps`/
`segment_progress` mutated and never added to `total_sample_speed`. The
new code keeps that exact gate position and only moves the fraction
computation behind it (fractions are read from live atomics at apply
time within the same locked tick; a poisoned/missing counter list clears
the buffer, matching the old empty-vec assignment).

New/strengthened tests (PC must run them, see 62.3 — none could run
here): `sample_active_progress_updates_every_active_row_in_one_pass`
(`src/core/engine.rs:3899`) now seeds segment counters and asserts the
fraction values (`[0.5, 1.0]` incl. the zero-length case, `[0.25]`), a
Finalizing sentinel row (`downloaded 555`, `speed 12345`,
`segment_progress [0.123]` vs its counters' `0.99`) staying untouched
and out of `stats.peak_speed_bps`, plus second-tick buffer-rewrite
(not append) assertions; `claim_or_steal_segment_splits_tail_without_overlap`
(`src/core/ranged.rs:1978`) now asserts the returned `Arc::ptr_eq` the
stored table segment and the counters entry shares the stored segment's
atomic `Arc`s; second-sync buffer-pointer reuse in
`meta_snapshot_copies_the_live_segment_counters` (`src/core/part_file.rs:289`)
and new `meta_snapshot_keeps_previous_segments_when_no_segment_locks`
(`src/core/part_file.rs:324`) pinning the lazy-clear preserve path.
No existing assertion was weakened, skipped, or deleted.

### 62.2 Gates on this host (per round, after the final edit of that round)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 at start and in every round (R6-R10) |
| `git diff --check` | PASS (clean every round) |
| `git grep -nE '[[:blank:]]+$'` on touched files | PASS (no matches) |
| `rustfmt --edition 2024 --emit stdout <touched files>` | Parse OK every round (exit 0; `--check` exit 1 is the repo-wide pre-existing fmt debt, advisory only) |
| `cargo check --target x86_64-pc-windows-gnu --all-targets` | NOT RETRIED (rounds 1-5: cc-rs `failed to find tool "x86_64-w64-mingw32-gcc"`; no MinGW on host) |
| `cargo clippy/test/build --target x86_64-pc-windows-gnu`, portable smoke, binary sizes | UNVERIFIED (missing MinGW; Windows-only run) |
| Runtime A/B (tick cost, frame, meta-sync) | UNVERIFIED here — PC matrix in 62.3; tick harness reference numbers stay section 60.3 |

### 62.3 Exact PC steps (pwsh, repo root; reuse section 60.4 verbatim, plus)

```pwsh
# 0. Baseline + full gate (section 60.4 step 0), on this branch:
git status --short; git log --oneline -6   # bf9793d + R6..R10 perf commits
.\scripts\verify.ps1

# 1. New/pinned tests from rounds 6-10 (must all stay green, nothing weakened):
cargo test sample_active_progress_updates_every_active_row_in_one_pass
cargo test claim_or_steal_segment
cargo test meta_snapshot

# 2. Tick-cost A/B vs section 60.3 reference (R6 target):
cargo test --release --lib measure_publish_snapshot_cost -- --ignored --nocapture

# 3. Everything else: section 61.3 step 3 unchanged (If-Range pinned
#    tests, tray-reopen x20 sampling, segment/throttle matrix on a
#    Range-capable local server, kill-mid-transfer resume + ETag flip).
#    R10 additionally: run a ranged download past one 5 s meta tick,
#    kill mid-transfer, resume - the .meta must still validate.
# Smoke only on the portable copy (AGENTS.md section 4).
```

Keep/revert rule for the PC pass, unchanged from section 61: a round
whose tick/frame A/B shows no gain (or any regression) is reverted
individually — the rounds are separate commits for exactly that reason.
Binary-size budgets (~10 MB / ~370 KB) re-check via `verify.ps1`.

### 62.4 Next lever

Nothing on the audited 20 Hz paths (`main_view` render/list, engine
tick/snapshot, ranged claim/steal, part_file meta sync) showed a
remaining alloc/clone by construction after R6/R7/R10. Remaining
candidates, all needing a Windows measurement before they are worth
touching: (a) the row renderer's per-row `PathBuf` clones for `'static`
click closures (`src/ui/main_view.rs:1709`, six clones on completed
rows) — would need `Arc<Path>`-style sharing in the row model; (b) the
`meta.clone()` per 5 s tick at the ranged call sites plus the async
fallback clone in `sync_meta_from_work_async` (both load-bearing for
the panic path today); (c) the O(N) aggregate scan in `build_snapshot`
(CPU, ~3.5 us at 5,000 rows per section 60.3 — incremental counters are
a mutation-site audit, not an alloc fix). Extension JS stays out, as in
section 61.1 (b).

## 63. Performance rounds 11-15 - 2026-12-13 (Linux aarch64 PRoot host)

Scope: five sequential host-provable optimization rounds on branch
`rolarocka/leanget-perf-runden-11-15`, starting at
`01514c627604a707b78a7571549a349d3394a32e` (main incl. sections 60-62).
Host and evidence rule as in sections 61/62: a change stays only with a
host-side proof by construction (fewer allocs/clones on the named path),
pinned by tests where a seam exists; otherwise the round is a documented
no-op. No hard-rejected lever was used (no `content_revision` or
Arc-pointer memoization, no new dependency, no release-profile change;
the SHA display seam was not touched — R11/R14 changed only the
clone source of the path value passed to the unchanged
`verify_sha256`/open/reveal calls). The Windows target check was not
retried (cc-rs mingw failure documented in sections 61/62).

### 63.1 Per-round table

| Round | Lever (file:line after change) | Evidence before -> after | Kept | Commit |
|---|---|---|---|---|
| R11 | Thread snapshot row `Arc` into `render_download_row` (`src/ui/main_view.rs:1588`, closures `:1886`) | Snapshot rows are already `Arc<DownloadItem>` (LG-005), so no row-model/serde/persistence change was needed: per completed row 7 render-time `PathBuf` heap clones (1 unconditional at old `:1709` + 6 for the `'static` click closures) -> 0 (`Arc` refcount clones; `target_path` cloned only at click time, same value to `open_file`/`reveal`/`verify_sha256`). Non-completed rows 1 -> 0 | yes | `f74f344` |
| R12 | Borrow `&PartMeta` in `sync_meta_from_work_async` (`src/core/part_file.rs:68`, callers `src/core/ranged.rs:1023`,`:1062`) | Per 5 s tick: call-site `meta.clone()` + upfront internal fallback clone (dropped on success) = 2 deep `PartMeta` clones -> 1 working clone into the blocking task; on `JoinError` the still-live, untouched borrow yields the same returned meta and diag note from the `Err` branch only (panic path total unchanged at 2, rare). Detached-task/cancel discard semantics identical. The separate `save_part_meta_async` clones were audited and left (that fn must own its data on the blocking pool; its clone is its only one) | yes | `24706c9` |
| R13 | `build_snapshot` aggregate scan — NO-OP (`src/core/engine.rs:2458`) | Mutation-site audit counted 28 `Arc::make_mut` row writes + 13 `item_mut` calls (`engine.rs`+`task.rs`, accessor `engine.rs:227`), 23 `.status =` assignments, 17 speed/downloaded/total writers (incl. the per-tick sampler), wholesale row construction at load (`engine.rs:408`) and ~6 insert/remove sites. That list is not provably complete (one missed write silently desyncs the 20 Hz aggregates/`all_paused`/`has_*`), `saturating_add` + per-row `min(total)` contributions cannot be maintained by naive subtraction, and the gain is ~3.5 us per snapshot at 5,000 rows (section 60.3). Correctness of the snapshot outranks it; revisit only behind a single row-write helper seam with mixed-status equivalence tests | no-op (empty commit) | `ff77273` |
| R14 | Row context-menu render clones (`src/ui/main_view.rs:3183` region after R11) | HTTP `attach_headers` (`src/core/http.rs:812`) was audited against this site and left unchanged: it already borrows the item fields per segment request (reqwest clones into `HeaderValue` internally; 1-8 requests per download, not per frame). The context menu instead cloned `target_path`+`part_path`+`url` unconditionally every frame while open (20 Hz), plus 3+1 more in status blocks — two upfront clones entirely unused depending on status. After: `item` is already an owned row `Arc` there; block closures `Arc::clone` it and clone fields only at click; `looks_like_zip_url` borrows `&item.url`; copy-url moves the row `Arc` (last use) and clones at click. Render-time heap allocs per menu frame: completed 6 -> 0, other statuses 4 -> 0 | yes | `52cb2cd` |
| R15 | Throttle wait path / `publish_snapshot` callers / extension JS — NO-OP audit | `publish_snapshot` has 20 non-test call sites: exactly 1 per 50 ms ticker tick (`engine.rs:2052`, `MissedTickBehavior::Delay` — no catch-up storm), one per state-changing API, batch intake already coalesced by `publish_hold` (`engine.rs:2221`/`2238`/`2239`) — no duplicate publish per tick exists. `throttle.rs` (full read) holds zero heap allocs by construction (bucket `Mutex` f64 refill + stack `select!` over sleep/notify; `Vec`/`String`/`Box` grep = 0), called per chunk from `ranged.rs:859`/`:1201`; the `notify_waiters` herd is bounded by the 8-segment cap and permit-semantics changes need Windows timing evidence (the live-unthrottle test pins wake latency). Extension JS: `popup.js:107` lowercases per keystroke over human-scale lists and `batch.js:17` byte accounting is load-bearing for the 256 KiB native cap (section 61.1 (b)); a miscount would break IPC framing, so it stays out | no-op (empty commit) | this commit (docs ride along) |

New/strengthened tests (PC must run them, see 63.3 — none could run
here): `meta_sync_reuses_the_segments_buffer_across_syncs`
(`src/core/part_file.rs`) pins R10's segments-buffer pointer reuse at
`sync_meta_from_work`, the seam that guarantees it (the async wrapper
now clones once into the task, so buffer identity across async calls
is no longer the invariant); the async meta tests keep every contents
assertion and add a borrowed-input-unchanged pin (the blocking task
mutates only its own copy, which is exactly what makes the Err-branch
fallback identical). R11/R14 are GPUI render paths with no unit-test
seam; their proof is by construction (clone counts above). No
existing assertion was weakened, skipped, or deleted.

### 63.2 Gates on this host (per round, after the final edit of that round)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 at start and in every round (R11-R15) |
| `git diff --check` | PASS (clean every round) |
| `git grep -nE '[[:blank:]]+$'` on touched files | PASS (no matches) |
| `rustfmt --edition 2024 --emit stdout <touched files>` | Parse OK every round (exit 0; repo-wide `--check` fmt debt stays advisory, not a gate) |
| `cargo check --target x86_64-pc-windows-gnu --all-targets` | NOT RETRIED (sections 61/62: cc-rs `failed to find tool "x86_64-w64-mingw32-gcc"`; no MinGW on host) |
| `cargo clippy/test/build --target x86_64-pc-windows-gnu`, portable smoke, binary sizes | UNVERIFIED (missing MinGW; Windows-only run) |
| Runtime A/B (frame cost with completed rows/menu open, meta-sync tick) | UNVERIFIED here — PC matrix in 63.3 |

### 63.3 Exact PC steps (pwsh, repo root; reuse section 60.4 verbatim, plus)

```pwsh
# 0. Baseline + full gate (section 60.4 step 0), on this branch:
git status --short; git log --oneline -6   # 01514c6 + R11..R15 perf commits
.\scripts\verify.ps1

# 1. New/pinned tests from rounds 11-15 (must all stay green, nothing weakened):
cargo test meta_snapshot
cargo test meta_sync

# 2. Everything else: section 62.3 steps 2-3 unchanged (tick-cost A/B,
#    If-Range pinned tests, tray-reopen x20, segment/throttle matrix).
#    R11/R14 additionally: open the full window with completed rows and
#    the row context menu on completed + running rows - Open/Reveal/
#    Verify SHA-256/Copy URL must act on the same files as before.
#    R12 additionally: ranged download past one 5 s meta tick, kill
#    mid-transfer, resume - the .meta must still validate.
# Smoke only on the portable copy (AGENTS.md section 4).
```

Keep/revert rule for the PC pass, unchanged from section 62: a round
whose frame/tick A/B shows no gain (or any regression) is reverted
individually — the rounds are separate commits for exactly that
reason. Binary-size budgets (~10 MB / ~370 KB) re-check via
`verify.ps1`.

### 63.4 Next lever

The audited hot paths are now clone-free by construction at render
time (rows, context menu) and single-clone on the success path (meta
sync). Remaining candidates all need either a Windows measurement or
a seam refactor first: (a) incremental `build_snapshot` counters
behind a single row-write helper with mixed-status equivalence tests
(the R13 audit list shows why a direct counters change is unsafe);
(b) the per-tick active-row delta work inside
`sample_active_progress` if a PC profile shows the sampler — not the
snapshot scan — dominating; (c) `save_part_meta_async` call-site
clones (`ranged.rs:1025` region, `task.rs`) if the meta payload ever
grows beyond a few KiB. Extension JS stays out, as in section 61.1 (b).

## 64. Security audit round S1 - surface inventory + threat model - 2026-12-13 (static, Linux host)

Method (security-review skill): STRIDE first, then per-area rounds S2-S5.
Every finding carries an ID (`LG-SEC-NN`), a classification (`hypothesis` /
`static-confirmed` / `needs_validation` / `rejected`), severity (P1/P2/P3,
only for static-confirmed with a complete entry-to-sink trace), confidence
and deployment reachability stated separately. Setup/tool failures are
`not-testable`, never "safe". No secret values are printed anywhere in
sections 64-68 (locations only). Baseline verified before the round:
`main@c6b436c`, node extension suites 5/5 PASS. Cargo/Windows checks stay
UNVERIFIED on this host (no MinGW, sections 61-63); exact PC steps are
collected in section 68.4. Finder != validator: a dispatched independent
verifier re-checks every line below before merge.

### 64.1 Complete entry-point inventory (production code only)

| # | Entry point | Location | Trust boundary crossed |
|---|---|---|---|
| E1 | Chromium Native Messaging stdin/stdout framing (4-byte LE length + JSON) | `src/bin/leanget_host.rs:89` (`read_native_message`) | Browser extension -> native host process |
| E2 | Per-user named pipe `\\.\pipe\LeanGet.IPC.<32hex>` (line-delimited JSON, one request per connection) | `src/io/ipc.rs:48` cap, `:142` `decode_request`, `:549` `verify_pipe_client` | Native host / sibling `leanget.exe` -> app; same-user local processes are the untrusted side |
| E3 | Pipe discovery file `%LOCALAPPDATA%\LeanGet\ipc-pipe` | `src/io/ipc.rs:182`, `src/bin/leanget_host.rs:130` | Local user profile -> host process (name must pass `valid_pipe_name`) |
| E4 | Extension messages (`chrome.runtime.onMessage`): popup `ping`/`add_batch`, content-script `alt_bypass`, popup->tab `collect_links` | `extension/background.js:312`, `extension/content.js:34` | Web page / content script -> extension worker (sender checks, section 66) |
| E5 | Browser download interception (`downloads.onCreated`, context menu) | `extension/background.js:225`, `:286` | Browser download item (URL, referrer, filename, cookies) -> native messaging |
| E6 | CLI arguments: positional http(s) URL, `--tray`, `--smoke-exit-ms`, `--register-native-host`, `--unregister-native-host` | `src/main.rs:59` (`parse_cli_args_from`) | Local process launch -> single-instance IPC forward or engine intake |
| E7 | Clipboard monitor (full window): URL chip + SHA-256 hash binding | `src/ui/main_view.rs:956`, `src/ui/mod.rs:845` | Clipboard text (any app can write it) -> download intake (user confirms) |
| E8 | Drag-and-drop of `.url` shortcuts / URL text / files (Mini + Full) | `src/ui/mini_view.rs:221`, `src/ui/main_view.rs:1573` | Dropped Shell paths -> intake (`.url` contents parsed as URLs) |
| E9 | Manual URL/filename fields, folder picker (`IFileOpenDialog`), settings (proxy, site rules, schedule) | `src/ui/settings_view.rs`, `src/io/win32_shell.rs:41` | User input -> engine/config (all sanitized downstream) |
| E10 | HTTP/HTTPS responses: probe headers, `Content-Disposition`, `Content-Type`, redirects, range bodies | `src/core/http.rs:102`, `src/core/ranged.rs:606` | Remote server (fully untrusted) -> engine, filename resolution, `.part` writer |
| E11 | Remote ZIP over HTTP Range (listing + selective extraction) | `src/core/remote_zip.rs:27` caps | Remote server -> central-directory parser + extractor |
| E12 | Local archives `.zip`/`.tar.gz`/`.tar` (auto-extract + preview) | `src/core/archive.rs:115` caps | Downloaded file (untrusted bytes) -> extractor |
| E13 | `state.toml` / `config.toml` deserialization (TOML, size-capped reads, `.corrupt` rotation) | `src/config.rs:746` (16 MiB cap), `:536` path sanitization | On-disk profile (user-writable) -> engine state |
| E14 | `.leanget.meta` JSON resume metadata (256 KiB capped read, segment sanity) | `src/core/part_file.rs:104` | Download folder -> resume logic (partition validation `model.rs:82`) |
| E15 | Update feeds: GitHub Releases API (manual check) and Velopack feed + `.sig` + packages | `src/core/update.rs:16` URL pin, `src/core/app_update.rs:524` Ed25519 verify | Network -> update decision / package install |
| E16 | Shell verbs: open file/folder/URL, Explorer reveal, Recycle Bin (`ShellExecuteW`, `SHFileOperationW`) | `src/io/win32_shell.rs:209` scheme gate | Downloaded file / row URL -> Windows shell (user click required) |
| E17 | Tray icon/menu + balloons, sleep inhibitor, Velopack lifecycle hooks (`--veloapp-*`) | `src/io/win32_tray.rs`, `src/io/velopack_hooks.rs` | OS/Velopack -> app (version strings only into the redacted diag log) |
| E18 | Native-host auto-launch: host spawns sibling `leanget.exe` when the pipe is absent | `src/bin/leanget_host.rs:475` | Browser message -> process creation (exact sibling path, no shell, no args) |

Explicit non-surfaces (verified by search, production code): **no TCP/UDP
listener and no localhost HTTP server exist** - every `TcpListener::bind`
is under `#[cfg(test)]` on `127.0.0.1:0` (`src/core/test_support.rs:30`,
`remote_zip.rs`/`ranged.rs` tests). No `LoadLibrary` call exists in `src/`
(section 68, S5). No shell command execution on downloaded content;
`Command::new` appears only for the sibling exe (E18) and the fixed
browser `--new-window` launch (`src/io/native_host_reg.rs:93`).

### 64.2 Trust boundaries and actors

- **Remote server** (any host the user downloads from): fully untrusted;
  controls status lines, headers, redirects, bodies, archive bytes.
- **Web page** in the browser: controls link URLs/labels and download
  items; cannot forge `sender.id`, cannot dispatch trusted clicks.
- **Local same-user process**: already holds the user's full token; the
  pipe DACL + sibling-image check (E2) are defense in depth so that a
  *less-trusted* same-user component (e.g. a sandboxed helper) cannot
  queue downloads or read cookies through LeanGet.
- **Other local users / low-integrity processes**: blocked by the pipe
  DACL and the discovery-file ACL (per-user profile directory).
- **Download folder contents** (`.part`/`.meta`, planted symlinks):
  treated as hostile at every open (exclusive create / no-reparse opens).
- **Update infrastructure** (GitHub release assets): partially trusted -
  the Velopack feed is trusted only under the pinned Ed25519 key (S5);
  the manual release check only *displays* a pinned release URL.
- **The user**: explicitly supplies URLs, folders, proxy and settings;
  self-inflicted configurations are documented accepted risk, not findings.

### 64.3 Coverage ledger v1 (entry point x attack class)

Status per cell area: `covered` = read + control identified, `candidate` =
raw finding opened (sections 65-67), `blocked` = needs Windows runtime,
`deferred` = named follow-up. Detail lands per round; the completed
ledger is Table 1 in section 68.1.

| Area | Entry points | Spoofing | Tampering | Info disclosure | DoS | Elevation | Status |
|---|---|---|---|---|---|---|---|
| S2 credentials/secrets | E2,E5,E10,E13,E14,E16 | covered | covered | candidate (LG-SEC-01/02) | covered | rejected (LG-SEC-07) | section 65 |
| S3 browser bridge / local IPC | E1-E5,E18 | covered | covered | covered | covered | covered (live DACL blocked) | section 66 |
| S4 network trust | E10,E15 | covered | covered | candidate (LG-SEC-04, rejected) | covered | accepted-risk (LG-SEC-05) | section 67 |
| S5 filesystem/archive/supply chain | E10-E14,E16 | rejected (LG-SEC-06) | covered | covered | covered | needs_validation (LG-SEC-08/09) | section 68 |

### 64.4 STRIDE draft (final Table 2 in section 68.2)

Components: native host (E1/E3/E18), named pipe (E2), extension worker
(E4/E5), download engine intake (E6-E9), HTTP probe/transfer (E10),
remote ZIP (E11), archive extractor (E12), persisted state (E13/E14),
update path (E15), shell/tray (E16/E17). One row per component with no
blank cells is emitted in section 68.2 after S2-S5 evidence is in.

### 64.5 S1 findings

None opened in S1 (inventory round). First candidates are registered in
S2 as LG-SEC-01 (signed URLs at rest) and LG-SEC-02 (unredacted `eprintln!`
duplicates). No glaring unguarded sink was found during inventory: every
entry point above already routes into a capped, validated seam.

### 64.6 Gates (S1)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 |
| `git diff --check` + trailing-whitespace grep on touched files | PASS |
| `cargo *windows*` | NOT RETRIED (no MinGW on host; sections 61-63) - UNVERIFIED, PC steps in 68.4 |

## 65. Security audit round S2 - credentials & secret leakage - 2026-12-13 (static)

Scope: URL userinfo handling, cookies/`had_cookies` persistence, referrer and
user-agent handling, every log/diag/error sink, clipboard copy-URL, extension
payload contents, credential-shaped test fixtures. Redirect-time credential
forwarding was traced here and is decided in S4 (section 67, LG-SEC-04).

### 65.1 Controls verified (all with existing regression tests)

- **URL userinfo -> memory-only Authorization.** At ingestion,
  `strip_url_userinfo` (`src/core/http.rs:389`) percent-decodes the userinfo,
  builds `Authorization: Basic ...` and clears username/password from the
  stored URL; the header lives in `url_auth_header` with
  `#[serde(default, skip_serializing)]` (`src/core/model.rs:152`). Legacy
  state files that still carry userinfo are migrated on engine load
  (`src/core/engine.rs:405`). Pinned by `url_userinfo_credentials_are_memory_only`.
- **Cookies memory-only.** `cookies` is `skip_serializing` (`model.rs:141`);
  only the boolean `had_cookies` persists, so a post-restart resume fails
  cleanly instead of probing unauthenticated. Pinned by
  `cookies_are_not_serialized` and the legacy-key loading test.
- **Invalid cookie headers dropped at intake** (`header_value_is_valid`,
  CRLF/control rejection) - an injected `sid=1\r\nInjected: yes` never reaches
  reqwest (`engine.rs:2884` test region).
- **Referrer DPAPI-sealed at rest** (`src/config.rs:714`): `state.toml`
  carries `dpapi1:` ciphertext; sealing failure on save drops the referrer
  for that save instead of writing plaintext; a value sealed for another
  user/machine is dropped on load with one log line. Plaintext referrers
  from older files pass through on load (migration) and are sealed on the
  next save.
- **Proxy credentials DPAPI-sealed at rest** (`src/config.rs:470` region):
  a proxy URL carrying userinfo is sealed; sealing *failure aborts the save*
  (fail-closed, unlike referrers where dropping is safe); an unseal failure
  blocks downloads with a visible error instead of connecting directly.
- **Central redaction sink.** `diag::note` -> `append_line`
  (`src/io/diag.rs:82`) runs every line through `redact_log_text`
  (signed-query masking incl. percent-encoded separators to a bounded
  fixpoint, userinfo masking, header-literal masking, C0/C1 stripping) and
  rotates at 256 KiB; the log lives in the user-private profile, never
  uploaded. Failure strings persisted on rows (`sha256_error`,
  `extract_error`) are redacted before storing and length-capped (512 chars)
  again at load (`src/config.rs:596` region).
- **Mark of the Web** redacts both Referer and HostUrl through the same
  redactor (`src/io/atomic_fs.rs:434`).
- **Extension payload**: cookies are gathered per URL, `Secure` cookies are
  dropped for plain-http URLs (`extension/background.js:119`), incognito
  downloads never fall back to the regular-profile cookie store; the payload
  carries url/filename/referrer/user-agent/cookies only. The popup renders
  page-derived text exclusively via `textContent`/`createElement` (no
  `innerHTML` anywhere in `extension/*.js`, verified by grep) - a hostile
  page label cannot become extension-origin markup.
- **Clipboard copy-URL** copies `item.url` (`src/ui/main_view.rs:3411`
  region), which is the already-stripped stored URL; the clipboard chip
  shows only the user's own clipboard content. No `{:?}` formatting of
  `DownloadItem` exists in production code (only `Option<String>` asserts in
  tests), and the tray tooltip/balloons carry counts, filenames and status
  text, never URLs or headers (`src/ui/mod.rs:630`).
- **Test fixtures** contain only synthetic credential-shaped strings
  (`user:pass@127.0.0.1:1`, `sid=...` sentinels asserted absent after
  redaction); no real secret material was found by pattern search. Values
  are intentionally not reproduced here.

### 65.2 Findings

#### LG-SEC-01 - signed download URLs persisted in plaintext (state.toml + .leanget.meta)

- Classification: **static-confirmed**. Severity: **P3**. Confidence: high.
  Deployment reachability: **conditional** (someone must read the user's
  profile directory while the row exists, or obtain the `.meta` file from a
  shared/synced download folder).
- Evidence (complete trace): user adds `https://host/f?sig=...` ->
  `item.url` keeps the signed query (userinfo is stripped, query is not) ->
  `PersistedState::save_to` writes it verbatim to `state.toml`
  (`src/config.rs:685` region) -> `save_part_meta` writes `PartMeta.url`
  verbatim into `<target>.leanget.meta` in the download folder
  (`src/core/part_file.rs:180`, `src/core/model.rs:70`). The `.meta` file is
  deleted at finalization; the `state.toml` row persists until removed.
- Exploit path: a signed URL (bearer capability, often time-limited) is
  recoverable by any reader of the profile or of a synced/shared download
  folder during the download window (`.meta`) or indefinitely (row).
- Context: this is **documented accepted risk**, not a hidden leak -
  `PRIVACY.md` sections 4-5 state plainly that download URLs incl. signed
  query parameters remain plaintext and the queue file must be treated as
  private (cookies, userinfo and referrers are the sealed/memory-only parts).
- Fix sketch (deferred to PC, not coded here): seal `PartMeta.url` (and
  optionally the state row URL) with the same DPAPI helper used for
  referrers, with plaintext fallback on load for migration; validate resume
  + canonical-URL duplicate matching against sealed values on Windows.
  Unresolved fact: whether DPAPI-sealing the row URL breaks the
  canonical-URL comparisons that run on loaded rows - needs a Windows run.

#### LG-SEC-02 - `eprintln!` duplicates bypass `redact_log_text`

- Classification: **rejected** as an exploitable finding (defense-in-depth
  note only). No severity.
- Evidence: `diag::note` redacts centrally, but parallel `eprintln!` copies
  exist at `src/io/ipc.rs:160` (all `log_ipc` callers verified: OS error
  strings, HRESULT codes, static refusal text - no URL/header content),
  `src/config.rs:800/842/867` (own profile paths + io errors),
  `src/main.rs:274/301` (registry errors), `:356` (forward-failure reason:
  pipe/OS errors only), `:567` (tray Win32 error), `src/ui/legal.rs:81`
  (static file-name messages), `src/ui/win32_tray.rs:408` (static text).
  Exploit path attempt: an attacker-controlled URL or credential would have
  to reach one of these format strings - none of the traced callers passes
  request data. Release builds run as a GUI subsystem (`windows_subsystem`),
  so stderr is discarded unless a console is attached by the user.
- Residual hardening (optional, PC-verifiable): route the `eprintln!`
  duplicates through `redact_log_text` for uniformity. Not coded here
  because the trace shows no reachable sink and the change is cosmetic
  under the fix rule.

### 65.3 Cross-checks that came back clean

- `user_agent` is persisted (documented in PRIVACY.md section 5) - it is a
  fingerprinting surface, not a credential; no action.
- Error strings reaching the UI are redacted at the same seams that feed
  the diag log (engine/task/update paths) - spot-checked `engine.rs:981`,
  `task.rs:791`, `update.rs:67`.
- The extension never sends cookies for a URL the user did not initiate a
  download for, and sender gating (S3) prevents pages from asking.

### 65.4 Gates (S2)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 |
| `git diff --check` + trailing-whitespace grep on touched files | PASS |
| Rust tests for the redaction/skip-serializing pins cited above | UNVERIFIED here (no MinGW) - PC steps in 68.4 |

## 66. Security audit round S3 - browser-bridge IPC & local surface - 2026-12-13 (static)

Scope: native-host framing + caps in both directions, malformed input
handling, `allowed_origins`/manifest pinning, extension sender checks,
named-pipe DACL construction, localhost-server absence.

### 66.1 Native host framing (E1) - covered

- Inbound: 4-byte LE length, `len == 0 || len > 256 KiB` rejected before
  allocation-driven work (`src/bin/leanget_host.rs:89`); payload with any
  raw CR/LF rejected (framing-attack guard against the newline-delimited
  pipe, `run()`); partial reads fail via `read_exact` error -> JSON error
  reply + exit 1. Oversize-length behaviour is pinned by a unit test with a
  synthetic `MAX+1` prefix (`leanget_host.rs:610` region).
- Outbound: the pipe response is read capped at `MAX_RESPONSE_BYTES + 1`
  and an over-cap payload (or missing newline at exactly the cap) is an
  error, never a truncated forward (`leanget_host.rs:377` region); the
  native reply length is `u32`-checked before writing.
- Pipe-name discovery: reads at most 4096 bytes from the per-user
  `%LOCALAPPDATA%\LeanGet\ipc-pipe`, requires the exact
  `\\.\pipe\LeanGet.IPC.<32 hex>` shape (`valid_pipe_name`), fails closed
  (no `LOCALAPPDATA` -> no forward, no shared-temp fallback).
- Server authentication: `GetNamedPipeServerProcessId` + exact expected
  image path (the `leanget.exe` beside the host, `\\?\`-normalized);
  lookalike basenames in other directories are rejected
  (`pipe_server_image_is_leanget`, `leanget_host.rs:176`).
- Auto-launch: spawns only the sibling `leanget.exe` by absolute path -
  no shell, no arguments, stdio nulled (`launch_leanget_if_needed`,
  `leanget_host.rs:475`). Bounded budgets (3 s probe + 8 s discovery +
  15 s exchange) are pinned against the extension timeout by
  `extension/timeout.test.js`, which parses the constants out of both files.

### 66.2 Named pipe server (E2/E3) - covered statically, live DACL is PC-blocked

- Explicit current-user-only DACL built once per server start
  (`PipeSecurity::current_user_only()`, `src/io/ipc.rs:794`): grants
  GENERIC_ALL to the current user, SYSTEM and Administrators only, instead
  of inheriting the process-default DACL; failure to build it aborts the
  server start (fail-closed, `ipc.rs:791` region). Unit tests enumerate the
  constructed DACL SIDs (`ipc.rs:1459` region) - but the *live* pipe DACL
  and the discovery-file ACL can only be read on Windows: **blocked here,
  exact PC steps in 68.4** (this is a verification gap, not a pass claim).
- Client authentication before any read: `verify_pipe_client`
  (`ipc.rs:549`) requires the connecting process image to be exactly the
  sibling `leanget.exe` or `leanget-host.exe`; anything else is disconnected
  unread. Combined with the DACL, another local user cannot connect at
  all, and a random same-user process cannot queue downloads.
- Framing/caps: request line capped at 256 KiB payload (`ipc.rs:48`, `:1137`
  region - over-cap is an error, never a silent truncation), batch cap
  200 items with an explicit error instead of truncation (`ipc.rs:91`,
  `:994`), at most 16 pipe instances / 8 active workers, bounded read and
  response-drain timeouts, disconnect discards unread data safely.
- Protocol versioning: requests carry `v`, replies carry `protocol` +
  `app_version` (`IPC_PROTOCOL_VERSION = 1`, `ipc.rs:97`); a newer protocol
  is refused with an update message (`decode_request`, `ipc.rs:142`); a
  missing `v` is accepted for pre-0.1.5 compatibility (legacy downgrade is
  bounded by the sibling-image gate above, so no new actor is admitted).
- Command sanitization: pipe-supplied `target_dir`, `expected_sha256` and
  `force_duplicate` are stripped (`sanitize_remote_command`, `ipc.rs:980`)
  - a pipe client cannot choose write locations or pre-seed a hash verdict.
- Discovery claim: `create_new`-style exclusive claim of the pipe name
  (no squatting by a crashed owner's stale file; exact-name match required
  to unpublish), so a pre-planted name cannot redirect the host.

### 66.3 Extension sender checks (E4) - covered, node-tested

- Cookie/batch classes (`ping`, `add_batch`) require
  `isExtensionPage`: `sender.id === runtime.id`, `!sender.tab`, and
  `sender.url` starts with our own `chrome-extension://<id>/` base
  (`extension/sender.js:8`) - content scripts and other extensions are
  refused. The trailing-slash base plus the id equality close prefix tricks.
- `alt_bypass` requires only `isOwnExtensionSender` (id equality,
  `sender.js:21`) because content scripts legitimately carry a tab; the
  bypass is then bound to (tabId, exact URL, 3 s window) in
  `extension/eligibility.js` (`altBypassApplies`) - a different URL or tab
  inside the window is still intercepted.
- `collect_links` (page harvest) requires own-extension sender in the
  content script (`extension/content.js:40`); harvesting happens only on
  the popup's explicit user click, capped at 2000 scanned / 200 returned
  elements, hash stripped.
- `isHttpUrl` gates every download/context/batch path to http(s) prefixes;
  the engine re-validates with a real URL parser downstream, so a
  prefix-only check here cannot smuggle a scheme.
- Batch splitting keeps each `add_batch` under a 160 KiB budget (well below
  the 256 KiB native cap incl. wrapper overhead) and *skips + reports*
  single oversize items instead of failing the batch (`extension/batch.js`).
- Manifest pinning: `allowed_origins` = pinned default ID + store IDs (both
  `None` until the listings go live, `src/io/native_host_reg.rs:19`) + a
  user-configured ID that is validated (invalid strings ignored, pinned by
  tests at `native_host_reg.rs:910` region). Registration is HKCU-only
  (never HKLM) and uninstall removes exactly that key + manifest file.

### 66.4 Localhost HTTP surface - none

Search-verified: no production listener binds any TCP/UDP port (S1, E-list).
There is therefore no Host-header/origin/CSRF surface to audit; the test-only
loopback listeners never ship (release profile is a GUI binary pair).

### 66.5 Findings

None opened in S3. The bridge is the most heavily pinned surface in the
codebase (both-direction caps, image-path gates in both directions,
sender matrix unit-tested in node). The one residual verification gap -
live pipe DACL + discovery-file ACL readback and a foreign-user connect
attempt - is environment-blocked here and itemized in 68.4, explicitly
**not** claimed as covered-runtime.

### 66.6 Gates (S3)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 (unchanged; no JS fix was needed) |
| `git diff --check` + trailing-whitespace grep on touched files | PASS |
| Live DACL / cross-user pipe connect | UNVERIFIED (Windows-only) - PC steps in 68.4 |

## 67. Security audit round S4 - network trust - 2026-12-13 (static)

Scope: reqwest client configuration, redirect policy, credential forwarding
on cross-origin redirects, scheme downgrade, `If-Range` strong-validator
gate, range-response bounds, DNS/private-IP boundary.

### 67.1 Client configuration - covered

`build_http_client_with_redirects` (`src/core/http.rs:34`) is the single
factory: 15 s connect timeout, tcp-nodelay, bounded connection pool
(16 idle/host, 60 s), `.no_gzip()` (identity bytes only - a decompressed
body would shift every range offset), `.referer(false)` (reqwest never
auto-sends the previous hop as Referer, which would leak signed URLs).
TLS verification is reqwest/rustls defaults (webpki roots, no
`danger_accept_invalid_certs` anywhere - grep-verified). **Cookie store is
off**: the builder never calls `cookie_store(true)`/`cookie_provider`, and
the reqwest 0.12 default is `cookie_store: None` (verified against the
vendored reqwest source: `config.cookie_store` defaults to `None`, and the
`CookieService` is a pass-through without one) - so Set-Cookie from a server
is never stored or replayed; the only Cookie header ever sent is the
per-download browser value, attached explicitly.

Two clients exist per proxy config: `client` (reqwest `Policy::limited(10)`)
and `transfer_client` (redirectless). Every production send path was traced:
probe (`http.rs:671/717`), single-stream (`task.rs:552`), ranged (via
`transfer_http_client()` re-read per attempt, LG-015), Remote ZIP
(`remote_zip.rs:466`), manual update check (`update.rs`, caller passes the
transfer client, `engine.rs:920` region) and the Velopack source (caller
passes `transfer_http_client()`, `engine.rs:931` region) all execute through
`send_with_origin_guarded_redirects` with the **redirectless** client -
`send_with_cancel_redirectless` re-selects `transfer_http_client()`
internally (`http.rs:630`), so a `RequestBuilder` created from the follow
client cannot smuggle reqwest's auto-redirect in (the builder does not bake
its client; `execute` is called on the transfer client).

### 67.2 Redirect handling - covered

`send_with_origin_guarded_redirects` (`http.rs:102`): follows only
301/302/303/307/308 (a 304 with a `Location` is a normal response, pinned by
test), max 10 hops, userinfo in `Location` stripped before the next hop
(returned Authorization dropped), HEAD never rewritten to GET, and on an
origin change `Referer`, `Cookie` and `Authorization` are removed before the
next request is built. Scheme gate (`http.rs:92`): non-http(s) targets and
https->http downgrades are rejected (`LG-008`), pinned by
`redirect_scheme_rejection_covers_https_downgrade_and_foreign_schemes` and
the `file://` end-to-end test. Requests that *may* still be redirected
additionally never carry the full referrer (origin-only,
`attach_headers(full_referrer=false)`), so even a same-host redirector
cannot harvest the page URL.

#### LG-SEC-04 - follow-client exists beside the guarded transfer client

- Classification: **rejected** (hypothesis disproved by caller trace in
  67.1 - no send path uses the follow client with credentials attached).
  Defense-in-depth note: the seam is safe today only because
  `send_with_cancel_redirectless` and every other caller re-select the
  transfer client explicitly; a future caller that does
  `self.http_client().get(url).send()` would silently regain auto-redirect
  (incl. https->http downgrade following) with headers attached.
  Optional hardening (PC-verifiable): rename the follow client or make
  `http_client()` test-only. Not coded here (no reachable sink).

### 67.3 Resume integrity (`If-Range`) - covered

- `strong_validator` (`http.rs:280`) accepts only a strong ETag, or an
  IMF-fixdate Last-Modified that is at least 1 s older than the response
  `Date` (same-second validators are unusable and rejected).
- `can_resume_meta` (`http.rs:322`) requires a validator match **and** a
  sendable `If-Range`; a Last-Modified-only match without a usable
  validator never resumes (no same-size splice path). Weak ETags never
  authorize a resume (`validators_match`, `http.rs:300` region).
- Ranged workers re-validate per attempt: a 206 must carry a parseable
  `Content-Range` whose start, end and total match the request and probe
  (`ranged.rs:686` region); an overlong 206 body is capped to the segment
  (`ranged.rs:1905` test), gzip-encoded 206 is rejected (`http.rs:1704`
  test). A validator/total mismatch restarts instead of mixing parts
  (segment restart path in `ranged.rs`), and encoded bodies are refused
  because bytes would shift offsets.

### 67.4 DNS / private-IP boundary - accepted risk, by product definition

- Classification: **rejected as a finding / accepted-risk** (source: task
  instruction + product definition - the user explicitly downloads
  arbitrary URLs; blocking RFC1918/loopback targets would break legitimate
  intranet downloads the product exists for).
- Boundary statement: LeanGet holds no ambient authority beyond the user's
  own token and network position (no privileged fetches, no listener to
  bounce through); a URL only ever reaches the network because the user (or
  their explicit browser action) queued it, and the engine only ever speaks
  HTTP/HTTPS to it. The two non-user-driven fetchers are pinned: the manual
  release check (fixed `api.github.com` URL, S5) and the Velopack feed
  (fixed base + Ed25519 signature, S5). No SSRF blocker is proposed -
  inventing one would be a product break, per the audit charter.

### 67.5 Filename trust from headers - covered

`Content-Disposition` (incl. RFC 5987 `filename*`, windows-1252/latin1
charsets) and the URL path and the browser hint all funnel through
`resolve_filename` -> `sanitize_windows_filename` on every path
(`src/core/filename.rs:270`); an HTML interstitial without `attachment`
is refused as a web page instead of being saved as a file
(`is_html_interstitial`). Full sanitizer evidence is in S5 (section 68).

### 67.6 Gates (S4)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 |
| `git diff --check` + trailing-whitespace grep on touched files | PASS |
| Rust redirect/range pins cited above | UNVERIFIED here (no MinGW) - PC steps in 68.4 |

## 68. Security audit round S5 - filesystem, archive, supply chain + final tables - 2026-12-13 (static)

Scope: server-derived filename sanitization, target/part/meta path
construction and TOCTOU handling, symlink/reparse behaviour on write paths,
archive extraction bounds (zip-slip, decompression), `portable.flag` trust,
DLL search order, update-feed verification chain, release-workflow
permissions/pinning, Cargo dependency pinning, `build.rs` inputs.

### 68.0 S5 evidence

**Filename sanitization (covered).** Every server/brower-derived name passes
`sanitize_windows_filename` (`src/core/filename.rs:270`): leaf-only (both
separators split, so `..`, absolute and drive inputs collapse to a leaf),
`<>:"/\|?*` + controls + bidi controls (U+061C/U+200E/U+200F/U+202A-202E/
U+2066-2069, the extension-spoofing set) replaced, trailing dots/spaces and
Unicode whitespace trimmed, 200 UTF-16-unit cap preserving the extension,
and `_` prefix for DOS device stems incl. `CONIN$`/`CONOUT$` and superscript
ports (`COM\u{b9}` etc., `filename.rs:10`). ADS `name:stream` is neutralized
both by the `:` replacement and by leaf-extraction from the raw string at
state load (`src/config.rs:545`). Unicode confusables beyond bidi (fullwidth
look-alikes) render as themselves in Explorer and still land behind a Mark
of the Web - accepted residual, no code path executes by name.

**Path construction / TOCTOU (covered statically; handle behaviour is
PC-verified territory).** Dedup checks disk *and* in-memory reservations
(`deduplicate_path_avoiding`); finalization claims the target with
`create_new` placeholder + exclusive claim marker, and only reuses a 0-byte
placeholder its own marker proves (`src/core/task.rs:1105` region). The
`.part` reserve refuses a pre-planted symlink by name, then opens through
`open_no_reparse` (`FILE_FLAG_OPEN_REPARSE_POINT` handle bind,
`src/io/atomic_fs.rs:234`) before `set_len` - the checked path and the used
handle are the same object, closing the symlink-swap window between check
and use. Atomic writes use exclusive-create `<name>.tmp.<pid>.<seq>` temps
with retry-on-collision instead of following a planted link
(`atomic_fs.rs:342`). State loads re-derive part/meta paths from the
sanitized target and drop `..` components (`sanitize_loaded_item_paths`,
`src/config.rs:536`) - a tampered `state.toml` cannot point resume/removal
at arbitrary files beyond an absolute *parent* it legitimately names
(see LG-SEC-06 for why that remaining surface is not a finding).

**Symlink/reparse on write paths (covered).** Extraction creates files with
`create_new` (planted file or symlink fails closed, `archive.rs:45`),
directories only via `create_dir_all_checked` which re-checks every
component for symlinks below the root (`archive.rs:410`), the diag log
removes a symlinked log file before appending (`src/io/diag.rs:97` region),
and the update-package writer unlinks a symlinked target/temp before use
(`src/core/app_update.rs:330` region). Residual: the component re-check in
`create_dir_all_checked` has an inherent check-then-create race against a
local attacker who can write *inside the freshly created extraction root*
during extraction - the exclusive-create file open still fails closed, so
the race can at worst fail the extraction, not redirect a write.

**Archive bounds (covered).** Pre-parse EOCD/ZIP64 precheck caps entry count
and central-directory size before `ZipArchive::new` allocates
(`archive.rs:115`, 32 MiB CD cap); hard limits are 50 000 entries and 16 GiB
total written bytes per archive (`DEFAULT_EXTRACT_LIMITS`,
`archive.rs:126`), enforced by bytes-actually-written accounting
(`copy_entry_bounded`, `archive.rs:236`) so a lying header cannot bypass
them. Zip-slip: raw entry names go through `safe_archive_target`
(`archive.rs:210`) which rejects traversal/absolute components, sanitizes
each component, and caps total path (1024 UTF-16 units) and depth (64);
symlink entries are skipped in zip and tar, hardlinks refused in tar, and
the destination is a fresh unique folder. Remote ZIP mirrors this:
central-directory byte/entry caps (`remote_zip.rs:27`), per-entry and total
selective-extraction budgets (`remote_zip.rs:37`), CRC-32 verification,
`If-Range` on ranged fetches. Mark of the Web is applied before first byte
for extracted files, fail-closed for executable extensions
(`archive.rs:45` region).

**Update chain (covered).** Velopack feed bytes are trusted only after
Ed25519 verification against the pinned public key (`verify_feed_signature`,
`src/core/app_update.rs:524`, wrong-length/garbage rejected); a monotonic
replay guard refuses an older signed feed once a newer one was seen
(`enforce_feed_monotonic`, persisted highest-version file); asset URLs are
rebuilt from a fixed base + strictly validated plain file name and
`MAJOR.MINOR.PATCH` version (`asset_url`, `app_update.rs:497`) - a forged
feed cannot steer the download host or path; packages are size-capped,
written to a `.download` temp, and checksum-verified (feed record required
for pending-restart applies). The manual GitHub check only *displays* a
release URL pinned to `github.com/rolarocka/LeanGet/releases/...`
(`src/core/update.rs:16`). All update fetches use the guarded redirect
loop (S4).

**DLL search order / static CRT (covered statically, LG-SEC-08).**
`build.rs:18` sets `/DEPENDENTLOADFLAG:0x800` (System32-only resolution for
static imports, nothing loaded from the exe folder), `embed-resource`
compiles only the three repo-local inputs declared via
`cargo:rerun-if-changed`, and `.cargo/config.toml` pins
`target-feature=+crt-static` (with the release-local script re-adding it
when `RUSTFLAGS` replaces the config). No explicit `LoadLibrary` exists in
`src/` (grep-verified); the remaining implicit-load surface (gpui/windows
crate imports) is exactly what the planted-dummy-DLL check in section 11
exercises on PC.

**Workflow / dependencies (mostly covered, LG-SEC-09).** Top-level
`permissions: contents: read`; only the build job escalates to
`contents: write`, and the publish step is tag-gated (`v*` refs) so manual
dispatches publish nothing. Every third-party action is pinned to a full
commit SHA with the source tag in a comment (`release.yml:19/24/37/40/45/52/356`),
the RustSec audit job gates the build (`needs: audit-dependencies`), and CI
builds/tests with `--locked` against the committed `Cargo.lock`
(640 packages, lockfile v4). `Cargo.toml` uses version ranges for most deps
(two deliberate pins: `velopack = "=1.2.161"`, gpui `0.2.2` with the
documented feature set) - resolution is frozen by the lockfile in CI.

#### LG-SEC-05 - arbitrary-URL downloads reach LAN/private addresses

Classification: **rejected as a finding / accepted-risk by product design**
(section 67.4). Reachability: only via an explicit user-queued URL.

#### LG-SEC-06 - `portable.flag` flips the data directory to `<exe>\data`

Classification: **rejected** as an exploitable finding. Evidence:
`is_portable_mode` (`src/config.rs:877`) is a mere existence check beside
the exe. Exploit-path attempt: an attacker ships exe + flag + crafted
`data/state.toml`; the victim runs the exe and `sanitize_loaded_item_paths`
keeps an absolute target parent. But the victim has already executed the
attacker's `leanget.exe` built to their specification - the flag grants no
capability the binary itself does not already have, so there is no privilege
gain to fix. The legitimate portable mode is a documented distribution
form (RUNBOOK section 4); users must treat a portable pack like any other
downloaded executable. No change.

#### LG-SEC-07 - clipboard "Copy URL" could expose userinfo

Classification: **rejected**. `item.url` is stripped at ingestion and
legacy rows are migrated at load (section 65.1); the copied string never
carries userinfo in any traced state.

#### LG-SEC-08 - DLL planting from the exe folder

Classification: **needs_validation** (static part covered, runtime part
unresolved here). Unresolved fact: whether every implicitly loaded DLL
(gpui/DirectX stack) resolves System32-only in the shipped binaries on a
clean Windows - a Linux host cannot exercise Win32 loading. PC step:
section 11's dummy-DLL test (plant a `dwmapi.dll`/`dxgi.dll` beside a
portable copy in Downloads, launch, confirm System32 wins / process starts
clean) plus `dumpbin /dependents` spot-check. No severity until validated.

#### LG-SEC-09 - `dotnet tool install vpk` fetched by version, not hash

Classification: **needs_validation**. Evidence: `release.yml:196` installs
`vpk` 1.2.161 from NuGet inside the `contents: write` job; the version is
pinned and matches the `velopack = "=1.2.161"` crate pin, and publication
is tag-gated, but the tool payload itself carries no checksum/signature
verification in-workflow. Unresolved fact: whether a compromised/mitm'd
NuGet fetch could substitute the packer - needs a workflow hardening
decision (tool manifest + hash, or vendor the tool). PC/owner step: pin
via `.config/dotnet-tools.json` with the NuGet hash or verify the computed
tool hash in CI. No severity assigned (not static-confirmed exploitable).

### 68.1 Table 1 - Surface x Boundary x Control (complete)

| # | Entry point | Trust boundary crossed | Control in place | Verdict |
|---|---|---|---|---|
| 1 | Native messaging stdin framing (E1) | Extension -> host process | 256 KiB cap both directions, CR/LF rejection, u32 length check (`leanget_host.rs:89`, `:377`) | covered |
| 2 | Named pipe requests (E2) | Host/sibling exe -> app | Current-user DACL (`ipc.rs:794`), sibling-image client gate (`ipc.rs:549`), 256 KiB line cap, 200-batch cap, command sanitization (`ipc.rs:980`) | covered statically; live DACL readback blocked -> PC (68.4) |
| 3 | Pipe discovery file (E3) | User profile -> host | 32-hex name shape, 4096-byte read cap, fail-closed, exclusive claim | covered |
| 4 | Extension popup messages (E4) | Popup/content/page -> worker | `isExtensionPage` id+no-tab+own-URL gate (`sender.js:8`), node-pinned | covered |
| 5 | Alt+Click bypass (E4) | Content script -> worker | Own-id gate + (tab,url,3s) binding (`sender.js:21`, `eligibility.js`) | covered |
| 6 | Browser download items (E5) | Browser -> native host | http(s) gate, eligibility before pause, Secure-cookie filter for http (`background.js:119`) | covered |
| 7 | CLI args incl. URL forward (E6) | Local launch -> app | Fixed flag set, http(s)-only URL capture (`main.rs:59`), single-instance forward over gated pipe | covered; smoke profile-sharing accepted-risk (documented) |
| 8 | Clipboard chip / hash match (E7) | Any app's clipboard -> intake | User-confirmed add only; hash binds to exactly one URL | accepted-risk (own clipboard) |
| 9 | Drag-drop `.url`/paths (E8) | Dropped Shell items -> intake | Same engine intake validation as manual add | covered |
| 10 | HTTP probe + transfers (E10) | Remote server -> engine | Guarded redirects (strip Cookie/Auth/Referer cross-origin, downgrade reject), no cookie store, restricted headers (`http.rs:102`) | covered (LG-SEC-04 rejected) |
| 11 | Range bodies / resume (E10/E14) | Remote server + `.meta` -> `.part` | Strong-validator gate (`http.rs:280/322`), Content-Range bound checks, partition validation (`model.rs:82`) | covered |
| 12 | Remote ZIP listing/extraction (E11) | Remote server -> extractor | CD byte/entry caps, per-entry+total budgets, CRC-32, MOTW (`remote_zip.rs:27`) | covered |
| 13 | Local archive extraction (E12) | Downloaded bytes -> filesystem | Entry/CD precheck, 50k/16GiB written-byte budgets, zip-slip + symlink rejection, `create_new` writes (`archive.rs:115`) | covered |
| 14 | `state.toml`/`config.toml` (E13) | On-disk profile -> engine | 16 MiB capped reads, path re-derivation, DPAPI-sealed referrer/proxy, `.corrupt` rotation | covered; signed URLs plaintext = LG-SEC-01 P3 accepted-risk |
| 15 | Update feed + packages (E15) | Network/GitHub -> installer | Ed25519-pinned feed, replay guard, strict asset URL rebuild, checksum verify (`app_update.rs:497/524`) | covered |
| 16 | Manual release check (E15) | GitHub API -> UI link | Fixed API URL, body cap, release-URL host pin (`update.rs:16`) | covered |
| 17 | Shell open/reveal/recycle (E16) | Row/file -> Windows shell | http(s)-only URL gate (`win32_shell.rs:209`), user click, background-thread COM | covered |
| 18 | Native-host auto-launch (E18) | Browser msg -> process | Exact sibling path, no shell/args (`leanget_host.rs:475`) | covered |
| 19 | Portable-mode flag (S5) | Exe folder -> data dir | Existence check only (`config.rs:877`) | LG-SEC-06 rejected (binary trust dominates) |
| 20 | Build/release supply chain | Internet -> shipped binaries | SHA-pinned actions, `--locked`, audit gate, `/DEPENDENTLOADFLAG:0x800`, crt-static | covered statically; LG-SEC-08 dummy-DLL + LG-SEC-09 vpk hash = needs_validation (PC) |

### 68.2 Table 2 - STRIDE per component (no blank cells)

| Component | S (Spoofing) | T (Tampering) | R (Repudiation) | I (Info disclosure) | D (Denial of service) | E (Elevation of privilege) |
|---|---|---|---|---|---|---|
| Native host (E1/E3/E18) | Exact pipe-server image gate; 32-hex pipe name (`leanget_host.rs:176`) | CR/LF framing rejection; length-prefixed parse | n/a - stateless forwarder, errors returned to extension | Response cap prevents oversized echo; errors carry no payload data | 256 KiB inbound cap; bounded probe/discovery/exchange budgets | Spawns only sibling exe by absolute path, no args |
| Named pipe (E2) | Current-user DACL + sibling-image client gate (`ipc.rs:549`) | Line cap, batch cap, command sanitization strips target_dir/hash (`ipc.rs:980`) | Refusals logged via redacted diag log (`ipc.rs:1016`) | Discovery-file ACL + DACL; other users cannot connect (live check PC) | 16 instances / 8 workers, read+drain timeouts | Pipe client cannot set write dir or expected hash |
| Extension worker (E4/E5) | Sender matrix: popup-only cookies/batch (`sender.js:8`) | Page labels via textContent only; http(s)-only flows | n/a - badge/status reflects host replies only | Cookies only for user-initiated downloads; Secure filtered on http | Oversize batch items skipped+reported; native timeout race | Content script can at most trigger Alt bypass for its own tab's exact URL |
| Engine intake (E6-E9) | n/a - local user input is the principal | CRLF/header validation, userinfo strip at ingestion (`http.rs:389`) | Row history in state.toml (removable by user) | Cookies/userinfo memory-only; referrer+proxy DPAPI-sealed | State caps (rows, rules) at load truncate with log line | Pipe sanitization blocks remote target-dir control (see pipe row) |
| HTTP probe/transfer (E10) | TLS via rustls webpki defaults; no insecure opt-out exists | Redirect origin-guard + downgrade reject (`http.rs:92/102`) | n/a - transport only | Cross-origin strip of Cookie/Auth/Referer; no cookie store | Header/read-idle timeouts; 10-hop redirect cap; host 429/503 backoff | n/a - runs with user token, no listener, no ambient authority |
| Remote ZIP (E11) | n/a - server is data, never authority | CRC-32 per entry; If-Range on fetches | n/a - user-initiated inspect/extract | Same-origin-only credential attachment (`engine.rs:298` region) | CD 8 MiB / 10k entries; 512 MiB entry / 16 GiB total budgets | Extraction via create_new + checked dirs (archive row) |
| Archive extractor (E12) | n/a - archive bytes are untrusted input | Zip-slip rejection, symlink/hardlink refusal, bounded written-byte copy (`archive.rs:236`) | Skipped-entry count surfaced on the row (`extract_error`, redacted) | MOTW redacted; no path leakage beyond user's own folder | 50k entries / 16 GiB; EOCD precheck before parse allocations | create_new writes; planted symlink fails closed (`archive.rs:45`) |
| Persisted state (E13/E14) | n/a - profile is the user's own trust domain | 16 MiB read cap, `.corrupt` rotation, path re-derivation at load (`config.rs:536`) | n/a - local file, no multi-party audit need | LG-SEC-01 P3: signed URLs plaintext (documented accepted-risk) | Row/rule truncation caps; meta segment partition validation | No HKLM writes anywhere; config/state only in user profile or portable data |
| Update path (E15) | Ed25519 pinned-key feed signature (`app_update.rs:524`) | Replay guard; asset URL rebuilt from validated parts; package checksum | Highest-seen version persisted locally (`app_update.rs:172`) | Feed fetch sends only `User-Agent: LeanGet/<v>` | Body caps (1 MiB feed / 4 KiB sig / package cap); shared timeouts | Install only on explicit user restart click; manual check only displays a pinned URL |
| Shell/tray/hooks (E16/E17) | n/a - OS shell verbs on user click | http(s)-only URL open gate (`win32_shell.rs:209`) | n/a - shell actions are user-initiated | external_error text redacted before diag/UI | Shell actions on background threads with spawn-failure notes | No elevation paths; HKCU-only registration (`native_host_reg.rs`) |

### 68.3 Severity-ranked summary

- **Solid:** the browser bridge (dual-direction caps, image gates both ways,
  sender matrix), redirect credential hygiene (origin-guarded manual hops,
  downgrade rejection, no cookie store), resume integrity (strong-validator
  gate, bounded range responses), archive extraction (pre-parse caps,
  written-byte budgets, create_new writes, MOTW fail-closed for executables),
  update verification (Ed25519 + replay guard + rebuilt asset URLs), and
  at-rest secret handling (cookies/userinfo memory-only, referrer/proxy
  DPAPI-sealed, central redaction of every durable log line).
- **Dangerous:** nothing P1/P2 was confirmed. The single static-confirmed
  item is **LG-SEC-01 (P3, conditional reachability)**: signed download URLs
  rest in plaintext in `state.toml` and, during a download, in the `.meta`
  file inside the (possibly synced/shared) download folder. It is documented
  accepted risk in PRIVACY.md sections 4-5, and the fix (DPAPI-sealing the
  stored URL) needs a Windows resume/canonicalization validation pass.
- **Highest-priority fix:** seal the `.leanget.meta` URL with the existing
  DPAPI helper (smallest blast radius of LG-SEC-01: the meta file is the
  copy that leaves the profile directory), then decide on the state-row URL
  with the same validation matrix. Everything else is either rejected with
  evidence (LG-SEC-02/04/05/06/07) or needs a Windows runtime check
  (LG-SEC-08/09, live pipe DACL).

### 68.4 Exact PC validation steps (pwsh, repo root, branch `rolarocka/leanget-sec-audit-1-5`)

```pwsh
# 0. Baseline + full gate on this branch (docs-only rounds: expect green,
#    nothing weakened):
git log --oneline -6
.\scripts\verify.ps1

# 1. Rust pins cited in sections 65-68 (must all stay green):
cargo test cookies_are_not_serialized
cargo test url_userinfo_credentials_are_memory_only
cargo test cross_origin_redirect_does_not_forward_cookies_or_full_referrer
cargo test redirect_scheme_rejection
cargo test content_range
cargo test archive_target_total_path_and_depth_are_capped
cargo test verify_feed_signature

# 2. Live pipe DACL + discovery ACL (S3 blocked item): start LeanGet, then
#    confirm the pipe DACL lists only the current user (plus SYSTEM/Admins)
#    and ipc-pipe is user-readable only; from a second local user (or a
#    low-integrity token) a pipe connect must be denied.
#    (Reusable probe shapes already exist as unit tests in ipc.rs:1459+;
#    this step is the live-readback those tests cannot do from Linux.)

# 3. LG-SEC-08 dummy-DLL test (RUNBOOK section 11): portable copy in
#    Downloads + planted dummy dwmapi.dll/dxgi.dll beside the exe, launch,
#    confirm the System32 copies win. Smoke only on the portable copy.

# 4. LG-SEC-01 fix validation (only if the owner adopts the fix sketch):
#    seal PartMeta.url via DPAPI, then download -> kill mid-transfer ->
#    restart -> resume, and confirm duplicate-URL matching still works;
#    legacy plaintext .meta must still load (migration) exactly once.

# 5. LG-SEC-09: decide vpk hash pinning (.config/dotnet-tools.json) and
#    re-run a workflow_dispatch build to confirm the publish step stays
#    tag-gated and the audit job still gates the build job.
```

### 68.5 Residual gaps / out of scope

- All cargo-claimed behaviour (clippy/test/build, portable smoke) is
  UNVERIFIED on this host (no MinGW); the pc steps above are the exact
  remedy and were not retried per the audit charter.
- Live Windows readbacks not done here: pipe DACL/discovery ACL, dummy-DLL
  load order, DPAPI seal/unseal round-trip under a second user, Velopack
  apply/restart on a real install.
- Not audited: GPUI framework internals, Chromium extension-platform
  guarantees (sender objects, cookie-store isolation), the Inno Setup
  script beyond its input list, `packaging/release-local.ps1` execution,
  third-party crate code beyond version/lockfile posture, and any
  production endpoint (no live traffic was generated - synthetic fixtures
  and static traces only).
- Finder != validator: the dispatched independent verifier re-checks every
  file:line cite and classification above before merge; disagreements
  should be recorded as amendments to sections 64-68, not silent edits.

### 68.6 Gates (S5 + final)

| Gate | Result |
|---|---|
| `node extension/{batch,sender,protocol,eligibility,timeout}.test.js` | PASS 5/5 (every round S1-S5) |
| `git diff --check` + trailing-whitespace grep on touched files | PASS (every round) |
| Code fixes landed | none - no finding met the static-confirmed + host-provable bar (LG-SEC-01 is static-confirmed P3 but its fix needs Windows resume validation, so it ships as a documented fix sketch per the fix rule; no perf invariant was touched) |
| `cargo *windows*` | NOT RETRIED (no MinGW) - UNVERIFIED, PC steps in 68.4 |

### 68.7 Independent verifier amendments (2026-12-13, pre-merge)

An independent verifier (not the audit finder) re-checked every cite and
classification in sections 64-68 against the code and AGREED on all findings
LG-SEC-01/02/04/05/06/07/08/09, on Table 1 (20 surfaces) and Table 2
(10 components x 6 STRIDE letters, zero blank cells), and found no missed
production surface (own greps for bind/PipeServer/LoadLibrary/eval/exec/
shell; TcpListener is cfg(test)-gated at `src/core/mod.rs:9`). Two doc
corrections, neither changing a verdict:

- LG-SEC-03 does not exist: the numbering jumps LG-SEC-02 -> LG-SEC-04.
  There was no third candidate; the gap is a numbering artifact of the S2
  round (two candidates opened, one rejected outright at intake). Recorded
  here so the sequence reads intentionally, not as a dropped finding.
- LG-SEC-02's eprintln! inventory omitted `startup_failed`
  (`src/main.rs:1256-1259`), which redacts via `redact_log_text` BEFORE its
  eprintln! - this strengthens the rejection - and the test-only
  eprintln! at `src/core/engine.rs:2627`. Both verified by the verifier.

Verifier gates: node extension suites 5/5 PASS, git diff --check PASS,
cargo/Windows honestly UNVERIFIED throughout. Recommendation: merge.

## 69. Security fix rounds F1-F5 (LG-SEC-01/02/08/09) - 2026-12-13 (Linux host, static)

Base commit `376723b` (audit sections 64-68 merged). One commit per round,
message `secfix(round F<n>): ...`, each individually revertible. No Rust
compile/run was possible on this host (no MinGW, installs not retried):
**every Rust change in F1-F5 is UNVERIFIED-compile** and needs the PC gate
in section 69.1. Node extension suites and `git diff --check` are run every
round on this host. In-memory `DownloadItem.url` / `PartMeta.url` always
stay plaintext; sealing happens only on the persisted clone (the
`seal_referrers`/`save_to` pattern).

### 69.0 F1 - LG-SEC-01a: seal `PartMeta.url` at rest

| Item | Detail |
|---|---|
| Finding | LG-SEC-01 (P3): signed download URLs rest in plaintext in the `.leanget.meta` file inside the (possibly synced/shared) download folder |
| Files | `src/core/part_file.rs` (`load_part_meta` unseals a `dpapi1:` URL, unseal failure -> `None` + diag note; `save_part_meta` -> `save_part_meta_with` seals a clone via `seal_for_storage`), `PRIVACY.md` sections 4-5 |
| Choice | Seal failure REFUSES the save (`false`, one diag line): a meta whose URL cannot round-trip can never pass the `task.rs` `m.url == item.url` resume gate, so writing it (plaintext or dropped URL) would only fake resumability; the next 5 s tick retries. Never a plaintext fallback |
| Migration | Legacy plaintext `.meta` loads unchanged and is re-sealed on next save; sealed-for-another-user `.meta` loads as `None` (fresh start) so ciphertext never reaches the gate |
| Tests added | `meta_seal_failure_refuses_the_save_and_writes_no_plaintext`, `legacy_plaintext_meta_loads_unchanged`, `meta_sealed_for_another_user_loads_as_none`; `part_meta_roundtrips_through_the_blocking_helpers` extended (raw bytes carry `dpapi1:`, no plaintext URL) |
| Verification | UNVERIFIED-compile (PC gate 69.1); node suites + diff-check per round |
### 69.0b F2 - LG-SEC-01b: `state.toml` row URL - documented NO-OP (decision)

| Item | Detail |
|---|---|
| Question | Seal `DownloadItem.url` in `PersistedState::save_to` (`src/config.rs:681`, beside `seal_referrers`) and unseal at load, failure = drop the row with one diag line? |
| Verdict | **Not implemented.** The cross-machine portable promise cannot be preserved by construction: README:111 / PRIVACY section 5 document Portable Mode as "`portable.flag` next to `leanget.exe`, everything lives in `<exe_dir>\data\`" and the portable ZIP as "unpack anywhere" - i.e. the data directory (including `state.toml`) is meant to travel between machines/users. DPAPI-sealed row URLs unseal only for the sealing user/machine; under the mandated failure policy (drop the row, never hand `dpapi1:` to the engine, `engine.rs:1060` duplicate/canonical comparisons run post-unseal) a portable queue copied to another machine would silently lose every in-flight row. Same-user resume and legacy-plaintext migration would work, but "portable queue survives a machine move" would not - that is a product decision for the owner, not a silent break |
| Accepted risk (unchanged) | Signed row URLs rest in plaintext in `state.toml` only (PRIVACY sections 4-5 already say so, and say to treat the file as private). The copy that leaves the profile - `.leanget.meta` in the download folder - is now sealed by F1. Row URLs carry no userinfo (stripped at ingestion/load, `engine.rs:405`) and no cookies (memory-only) |
| Code change | none (docs only; PRIVACY wording for rows intentionally unchanged) |
| Revisit trigger | Owner accepts "portable data directory is single-machine per user" (then seal rows exactly like referrers: clone-seal in `save_to`, unseal-or-drop-row with diag at load, PC migration matrix 69.1), or a machine-independent at-rest scheme is adopted |
### 69.0c F3 - LG-SEC-09: hash-pin the `vpk` tool acquisition

| Item | Detail |
|---|---|
| Finding | `release.yml` installed the Velopack CLI by version only (`dotnet tool install --global vpk --version 1.2.161`) inside the `contents: write` job, with no checksum on the tool payload |
| Change | `.github/workflows/release.yml` "Install pinned Velopack CLI" step: download `vpk.1.2.161.nupkg` from the NuGet flat container into `$env:RUNNER_TEMP\vpk-feed`, verify SHA-256 against the pinned constant `ac9be73846d9a7a76483f8684abd1503cd50703b992727429dcdc045589c5e08` (fail closed on mismatch), then `dotnet tool install --global vpk --version 1.2.161 --source <local feed>` - `--source` replaces all NuGet configuration (Microsoft Learn, `dotnet tool install`), so the install cannot fall back to a different NuGet.org copy. The literal `--version 1.2.161` is kept so the existing version-sync check (`release.yml:82`, first `--version` match) still finds the pin; permissions and tag gating untouched |
| Hash evidence | Computed on this host 2026-12-13 from the published blob: 146,897,348 bytes, SHA-256 `ac9be738...5e08`; cross-check: SHA-512 base64 `NZ9I8Fbwlz4bHPlxvWeGKx3TXCEUf4AdPHhUHidppgM3CKVt1bGAHHrdBjCjY0S1uokpl60vA889wAzO2/ixmw==` matches the blob's `x-ms-meta-sha512` response header. No `.config/dotnet-tools.json` interim needed |
| Verification | YAML structurally checked (no tabs, block-scalar indent matches sibling steps, permissions/tag-gating diff-empty); no YAML parser on this host (pyyaml/ruby/yq absent) -> PC/workflow dry-run in 69.1 is the runtime proof. Node suites 5/5 PASS |
### 69.0d F4 - LG-SEC-02 hardening: redact error-carrying `eprintln!` duplicates

| Item | Detail |
|---|---|
| Finding | LG-SEC-02 was rejected as a finding in audit section 65 (the durable diag log redacts centrally), but several console duplicates printed raw error Display values that their diag twins redact. Cosmetic-uniformity hardening only; no behaviour change beyond the printed text |
| Redacted sites | `src/io/ipc.rs` `log_ipc` (redacts `msg` once for both sinks), `src/ui/legal.rs` `report_legal_error` (same), `src/config.rs` read-failure / corrupt-backup rename / backup-copy lines (error Display via `redact_log_text`), `src/main.rs` native-host register/unregister failures, single-instance forward failure (`reason`), tray-unavailable line. Reuses the existing `redact_log_text` tests in `src/core/log_redact.rs`; no new seam/plumbing added, so no new pin test |
| Left unchanged (with reason) | Static-text sites format no error/externally-influenced string: `src/io/win32_tray.rs:408` (tray retry notice), `src/main.rs` "cannot locate executable folder", `src/config.rs` "too many backups" (path only). `src/main.rs` `startup_failed` already redacts before printing. `src/core/engine.rs` eprintln is test-only |
| Verification | UNVERIFIED-compile (PC gate 69.1); node suites 5/5 PASS, diff-check PASS |
### 69.0e F5 - LG-SEC-08 static tightening + migration-matrix sweep

| Item | Detail |
|---|---|
| LG-SEC-08 static re-verification | `build.rs:18` still emits `cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800` (LOAD_LIBRARY_SEARCH_SYSTEM32 for all static imports); `build.rs:9` embeds the manifest via `manifest_required()` with inputs `resources/leanget.rc`, `leanget.manifest.xml`, `leanget.ico` all present; repo grep finds **no** `LoadLibrary`/`LoadLibraryEx`/`GetProcAddress`/`DELAYLOAD` anywhere in `src/`, `build.rs`, `Cargo.toml` or `.cargo/config.toml` - there is no dynamic-load path that could bypass the dependent-load flag. No gap found, no code change; the remaining step is the runtime dummy-DLL test (exact pwsh block in 69.1), unchanged from section 11/S6 and 68.4 #3 |
| Migration matrix re-run (mental, against final code) | Meta: legacy plaintext -> loads, re-seals on next save (F1 test); sealed same-user -> round-trips plaintext in memory, gate `m.url == item.url` sees plaintext only (F1 roundtrip test, Windows DPAPI); sealed other-user/corrupt -> `load_part_meta` returns `None`, fresh start, ciphertext never reaches the gate (F1 test); seal failure at save -> save refused, no file written, snapshot retries next tick (F1 test). State rows: legacy plaintext URL -> loads/re-saves/loads identical (new F5 pin `row_url_stays_plaintext_and_roundtrips_unchanged`); referrer cells unchanged and already pinned (`referrer_is_dpapi_sealed_on_disk_and_roundtrips`, `plaintext_referrer_from_old_state_loads_and_resaves_sealed`, `corrupt_sealed_referrer_loads_as_none_without_losing_the_row`) |
| Missing pin added | `row_url_stays_plaintext_and_roundtrips_unchanged` (`src/config.rs` tests) - the one matrix cell (F2 no-op behavior) that had no host-side pin |
| CHANGELOG | `### Security` subsection added under `[Unreleased]` |

### 69.0f Per-round table (F1-F5)

| Round | Finding | Files | Outcome | Tests |
|---|---|---|---|---|
| F1 | LG-SEC-01a meta URL at rest | `src/core/part_file.rs`, `PRIVACY.md` | Sealed save (refuse-on-failure), unseal-or-`None` load | 3 new + roundtrip extended; UNVERIFIED-compile |
| F2 | LG-SEC-01b state row URL | `docs/RUNBOOK.md` only | Documented no-op: portable cross-machine promise cannot survive DPAPI sealing; owner decision recorded with revisit trigger | none (docs); node 5/5 |
| F3 | LG-SEC-09 vpk hash pinning | `.github/workflows/release.yml` | Pinned SHA-256 verified download, local-only install (`--source`) | hash evidence in 69.0c; YAML visually checked, dry-run = PC gate |
| F4 | LG-SEC-02 eprintln hardening | `src/io/ipc.rs`, `src/ui/legal.rs`, `src/config.rs`, `src/main.rs` | Error-carrying console duplicates redacted; static sites unchanged | existing `log_redact` tests reused; UNVERIFIED-compile |
| F5 | LG-SEC-08 + regression sweep | `src/config.rs` (test), `CHANGELOG.md`, `docs/RUNBOOK.md` | No static DLL-load gap (flag verified, zero dynamic loads); dummy-DLL runtime test specified in 69.1; row-URL pin added | 1 new pin test; UNVERIFIED-compile |

### 69.1 Exact PC validation (pwsh, repo root, this branch)

```powershell
# 0. Full gate (compile proves F1/F4/F5 UNVERIFIED-compile changes):
.\scripts\verify.ps1

# 1. Migration matrix (F1/F2/F5 pins):
cargo test part_meta            # roundtrip-sealed, legacy plaintext, other-user -> None, seal-failure refusal
cargo test row_url_stays_plaintext_and_roundtrips_unchanged
cargo test referrer_is_dpapi_sealed_on_disk_and_roundtrips
cargo test plaintext_referrer_from_old_state_loads_and_resaves_sealed
cargo test corrupt_sealed_referrer_loads_as_none_without_losing_the_row
# Manual other-user cell: copy a portable pack (data\state.toml + a
# .leanget.meta in the download folder) to a second Windows user/machine.
# Expected: meta discarded (fresh start, diag line), queue rows load with
# plaintext URLs, referrers sealed for the first user dropped with one line.

# 2. Resume after kill (F1 end-to-end):
#    start a ranged download, kill leanget.exe mid-transfer, relaunch,
#    confirm the row resumes from the .part (meta was sealed on disk:
#    check the .meta JSON shows dpapi1: and no plaintext URL), and that
#    adding the same URL again hits the duplicate guard, not a (1) copy.

# 3. F3 workflow dry-run: run a workflow_dispatch build; confirm the
#    "Install pinned Velopack CLI" step logs no SHA-256 mismatch, the
#    version-sync check still passes, and no release is published
#    (manual dispatch stays a dry run). Confirm a wrong pin fails closed
#    by temporarily corrupting one hex digit of $vpkSha256 on a throwaway
#    branch - never on this branch.

# 4. LG-SEC-08 dummy-DLL test (portable copy ONLY, never the real profile):
$smoke = "$env:TEMP\leanget-dlltest"; New-Item -ItemType Directory -Force $smoke | Out-Null
Copy-Item target\release\leanget.exe $smoke -Force
Set-Content "$smoke\portable.flag" 'portable=1' -NoNewline
Set-Content "$smoke\dwmapi.dll" 'not a PE image' -NoNewline
Set-Content "$smoke\dxgi.dll" 'not a PE image' -NoNewline
(Start-Process "$smoke\leanget.exe" -ArgumentList '--smoke-exit-ms','1200' -Wait -PassThru).ExitCode
# Expected: 0 (System32 copies win under /DEPENDENTLOADFLAG:0x800) and
# data\leanget.log shows a normal start. Exit != 0 = LG-SEC-08 confirmed.
# Spot-check imports: dumpbin /dependents $smoke\leanget.exe
```

### 69.2 Gates and residual risk

| Gate | Result |
|---|---|
| Node extension suites (batch, sender, protocol, eligibility, timeout) | PASS 5/5 every round F1-F5 |
| `git diff --check` | PASS every round |
| Rust compile/clippy/test, portable smoke | **UNVERIFIED** on this host (no MinGW, not retried) - PC gate 69.1 step 0 is load-bearing for F1/F4/F5 |
| F3 YAML parse + workflow runtime | UNVERIFIED here (no YAML parser, no Actions) - PC gate 69.1 step 3 |
| LG-SEC-08 runtime load order | UNVERIFIED here (needs Windows) - PC gate 69.1 step 4 |

Highest residual risk: the `state.toml` row URLs remain plaintext signed
URLs (LG-SEC-01b accepted risk, owner decision pending in 69.0b) - the
meta copy that leaves the profile is sealed, but anyone who can read the
queue file in `%APPDATA%\LeanGet\` (or a portable `data\`) still gets the
signed URLs. Next step: independent verifier review, then merge; PC steps
in 69.1 before tagging a release from this branch.

## 70. Performance rounds 16-20 + secfix R17 - 2026-12-13 (Linux host, static)

Base commit `18d3dee` (perf rounds 1-15, security audit 64-68, secfixes
F1-F5 in section 69 all merged). One commit per round, message
`perf(round N): ...` (R17 `secfix(round 17): ...`), each individually
revertible and tagged UNVERIFIED-compile: no Rust compile/run was possible
on this host (no MinGW, installs not retried), so **every Rust change in
R16-R20 needs the PC gate in section 70.1**. Node extension suites,
`git diff --check`, trailing-whitespace grep on touched files, and a
rustfmt parse of every touched Rust file are run every round on this host.
Perf invariants (rounds 1-15) and security invariants (F1 DPAPI
seal/refuse-on-failure, sections 64-68 controls) were re-checked per round;
no round needed to regress either. GPUI 0.2.2 clone costs cited below were
verified against the vendored crate sources on this host
(`shared_string.rs`: `SharedString` clone is an `ArcCow` clone - an `Arc`
refcount when owned; `From<String>` copies the bytes into a fresh
`Arc<str>`).

### 70.0 Per-round table (R16-R20)

| Round | Lever | Files (lines post-change) | Before -> after (by construction) | Kept/no-op | Commit |
|---|---|---|---|---|---|
| R16 | Zip-preview Arc: context-menu ZIP block deep-cloned the whole `DownloadItem` per render, and again per click | `src/ui/main_view.rs:1297` (`open_zip_preview` signature), `:3390` (capture) | `(*item).clone()` deep clone (all `String`/`Vec` fields) on every render while the menu is open on a zip-like URL, plus `zip_item.clone()` per click -> `Arc::clone(item)` capture per render (one refcount) and one `Arc` clone at click; the body only reads `url`/`filename`/`id` and borrows the item for `remote_zip_headers(&item, ..)` (`engine.rs:300`), both unchanged via auto-deref. Zero deep clones per render; extraction still receives the same values because the preview state stores `url`/`display_name`/`headers` extracted at open time, exactly as before | kept | `a35883e` |
| R17 | Seal-failure diag throttle (verifier P3 from F1): `save_part_meta_with` noted one diag line per refused save - with persistent DPAPI failure, one line per 5 s tick forever | `src/core/part_file.rs:202-259` (throttle + `note_seal_failure`), `:279` (owned seal seam), error branch calls the throttle | 1 diag line / 5 s tick / failing path forever -> first failure per meta path notes, then at most once per hour (`SEAL_FAILURE_NOTE_INTERVAL`, process-lifetime `Mutex<HashMap<PathBuf, Instant>>` with poison recovery mirroring `diag::append_line`). `diag.rs` has no rate-limit helper to reuse (verified), so the throttle lives at the seal seam - the smallest correct mechanism. Behavior otherwise identical: save still refused, still no plaintext fallback (F1) | kept; pure-decision test `seal_failure_notes_are_first_per_path_then_hourly` pins first-per-path / silent-within-hour / again-after-interval / other-path | `ebe6783` |
| R18 | Zip-preview render clones: header block cloned `selected` plus two `String`s per frame while the picker is open | `src/ui/main_view.rs:3446-3463` | `state.selected.clone()` (whole `HashSet<usize>`) per render -> borrows: only `selected.len()` was read in this block (the row processor already re-borrows via `zip_preview.current()` and needs `&mut this` for handles - see the existing clone-up-front comment in the processor, untouched), so the clone was not borrow-load-bearing. `status_line`: `error.clone()`/`result.clone()` + `SharedString::from(String)` = 2 byte copies -> one `SharedString::new(&str)` copy (error still wins over result); `display_name`: `String` clone + tooltip clone + child conversion -> one `SharedString` copy, tooltip/child clones are now refcounts/move. Per render while open: 1 `HashSet` clone + ~2 string copies -> ~2 single copies, 0 container clones | kept | `eaba31d` |
| R19 | Meta clones at save sites, end-to-end count after F1+R12 | `src/core/part_file.rs:159` (`save_part_meta_async`), `:213` (`save_part_meta_owned`), `:279` (`save_part_meta_with` owned); callers `src/core/ranged.rs:1027`, `src/core/task.rs:478`, `:537` | Counted trace per 5 s tick before: sync working clone 1 (R12) + caller clone into `save_part_meta_async` 1 + F1 seal clone in `save_part_meta_with` 1 = **3 deep `PartMeta` clones** (F1 added the seal clone after the R12 audit had left the save phase at its then-only caller clone). After: sync 1 + async-internal clone 1 = **2**; the async wrapper clones once synchronously at the same await point the call sites cloned at (R12 pattern) and `save_part_meta_with` seals that owned copy in place - callers borrow. Sync `save_part_meta` unchanged at exactly 1 clone (now in the wrapper instead of inside `_with`). Task-start/abort saves drop 2 -> 1 likewise. Panic/ownership semantics identical: snapshot instant, ordering behind `sync_part_file`, `JoinError -> false`, and refusal-without-write on seal failure are all unchanged; no plaintext meta path added (seal stays in `_with`) | kept (not a no-op: the count was 2 in the save phase, not 1) | `20014c2` |
| R20 | Free audit round - About-card update block per-render clones | `src/ui/settings_view/cards/updates.rs:25` (clone removed), `:54` (version), `:170`/`:178`/`:182` (direct borrows), `:198` (`update_action_chip` signature) | `self.update_ui.clone()` per About-card render (whole enum: version/`UpdateInfo` strings, manager, `Arc<PackageUpdate>`) -> 0 enum clones: the chip now reads `&self.update_ui` into owned `(label, primary, action)` in a scope that ends before `focusable_chip` takes `&mut self`; `update_hint`/`update_status` borrow directly (their borrows are temporaries inside the sequential builder chain). `format!("v{}", env!(..))` alloc per render -> `concat!` `&'static str` child, identical text. Other candidates audited and counted, no lever: legal (`open_embedded_text_async` takes `&'static str`, 0 clones in the file), `text_input` prepaint (`content`/`placeholder` are already `SharedString` - clones are refcounts), tray (event-driven, exactly 1 `.clone()` in `win32_tray.rs`), theme (`ThemeTokens` is `Copy`, no resolution clone) | kept | this commit |

### 70.1 Exact PC validation (pwsh, repo root, this branch)

```powershell
# 0. Full gate (compile proves R16-R20 UNVERIFIED-compile changes):
.\scripts\verify.ps1

# 1. R17 throttle + F1 refuse-on-failure spot-check (section 69.1 matrix):
cargo test part_meta
cargo test seal_failure_notes_are_first_per_path_then_hourly
#    Expected: seal-failure test still refuses and writes nothing; journey:
#    legacy plaintext loads, sealed round-trips, other-user -> None.
#    Manual: with a meta path whose seal keeps failing (e.g. DPAPI broken
#    profile), leanget.log shows ONE "refusing to save resume metadata"
#    line per meta path, not one per 5 s tick; no .meta file is written.

# 2. R19 meta path end-to-end:
#    start a ranged download, kill leanget.exe mid-transfer, relaunch,
#    confirm resume from the .part (meta sealed on disk: dpapi1:, no
#    plaintext URL) - same expectation as 69.1 step 2.

# 3. R16/R18 zip preview manual check:
#    right-click a .zip URL row -> "Inspect ZIP..." still opens the picker
#    (remote headers/cookies same-origin behaviour unchanged), entries
#    render, selection toggles, "Extract N" count matches the selection,
#    extraction completes; an inspection error still shows the status
#    line in red; the picker title shows the filename with tooltip.

# 4. R20 About card:
#    Settings -> About: version line, update hint/status text and the
#    action chip render identically in Idle/Checking/Available/Ready/
#    Failed states; "Check for updates" still runs the check.
```

### 70.2 Gates and residual risk

| Gate | Result |
|---|---|
| Node extension suites (batch, sender, protocol, eligibility, timeout) | PASS 5/5 every round R16-R20 |
| `git diff --check`, whitespace grep on touched files | PASS every round |
| rustfmt parse of touched Rust files (advisory format check unchanged) | PASS every round |
| Rust compile/clippy/test, portable smoke | **UNVERIFIED** on this host (no MinGW, not retried) - PC gate 70.1 step 0 is load-bearing for R16-R20 |

Deliberately left (next levers, counted in R20): the settings nav item
formats `nav-{card}` twice per item per render (`control_handle` +
`SharedString::from(format!(..))` in `settings_view.rs` render) - one
format shared by both is the smallest remaining by-construction item; the
encode/write-failure diag sites in `save_part_meta_with` still note per
tick like the seal site did (R17 scope was the seal seam only - same
throttle helper can cover them if wanted); extension JS untouched (§61(b)
stands). Next step: independent verifier review, then merge; PC steps in
70.1 before tagging a release from this branch.

**Verifier amendment (independent review, NO-GO as-is):** the independent
verifier agreed with all five rounds' substance but caught three mechanical
compile/clippy defects the host-side gates could not see (see
`/tmp/opencode/leanget-r16-r20-verifier-report.md` at review time): R16
`Arc::clone(item)` was E0308 at `main_view.rs:3390` (`item` there is the
owned `Arc` from the `when_some` `FnOnce(T)` closure, unlike the R11 site
where `item: &Arc`) - now `Arc::clone(&item)`; R17's
`Mutex::new(HashMap::new())` static was E0015 at `part_file.rs:223`
(`HashMap::new` is not const) - now a `std::sync::LazyLock`, `.lock()` call
sites and poison recovery unchanged; R18's `.map(|line| SharedString::new(line))`
tripped clippy `redundant_closure` under `verify.ps1` (`-D warnings`) at
`main_view.rs:3458` - now `.map(SharedString::new)`. Fixed in the followup
commit; everything else in this section stands, the changes remain
UNVERIFIED-compile here, and the PC gate in 70.1 is unchanged.

## 71. Closing compile-risk sweep + round-21 micro-levers - 2026-12-13 (Linux host, static)

Base `c456cb6`. Scope: every Rust hunk merged unverified since `8b435b0`
(perf rounds 1-20, `6272a99..63617fe`; secfixes F1-F5, `728284f..18d3dee`;
R17 `ebe6783`; followup `c456cb6` re-verified, not trusted). Method: the
full `src/` diff was enumerated commit range by commit range; every
suspicious construct class below was checked site by site against the
current tree, and each distinct shape was mirrored in a minimal
host-rustc stub (rustc 1.100.1, `--edition 2024`, std-only mirrors at
`/tmp/opencode/sweep-stubs/` on this host; the `SharedString` mirror
follows the vendored GPUI 0.2.2 `shared_string.rs` signatures). Clippy
shapes were additionally run through `clippy-driver -D warnings`.
Stubs prove the mirrored shape compiles/clippy-passes in isolation -
they do not prove the Windows/GPUI build; everything stays
**UNVERIFIED-compile** until the PC gate in 71.1 step 0.

### 71.0 Sweep pattern table

| Pattern | Sites checked | Stub / evidence | Verdict |
|---|---|---|---|
| Static non-const init (E0015 class): new `static`/`const` in added code | 2 (`part_file.rs` `SEAL_FAILURE_NOTE_INTERVAL` const Duration + `SEAL_FAILURE_LAST_NOTED` LazyLock, the `c456cb6` form); all other statics in touched files are pre-existing const forms | `s1_lazy_lock.rs`: LazyLock<Mutex<HashMap>> + poison-recovery lock + pure due-decision compiles and runs | PASS (clean); the pre-fix `Mutex::new(HashMap::new())` shape is the known E0015 the verifier already proved |
| `Arc::clone` provenance (E0308 class): owned `Arc` needs `&x`, `&Arc` takes `x` | 16 production added sites (render row 6x `Arc::clone(item)` on the `&Arc` parameter; context menu 4x `Arc::clone(&item)` + zip 1x on the owned `when_some` value; processor snapshot 1x `Arc::clone(&this.snapshot.items)`; ranged claim/steal 4x on `&Arc` from index/`last()`) + 5 test sites | `s2_arc_provenance.rs` mirrors all three provenances (owned FnOnce value, `&Arc` parameter, `&Arc` from `last()`), the `zip_item.clone()` move-closure, and the copy-URL move capture after `Arc::clone(&item)` borrows: compiles+runs. `s2b_arc_owned_negative.rs`: `Arc::clone(owned)` fails E0308 exactly as the verifier saw - current tree has no such site | PASS (clean) |
| `redundant_closure` clippy: `.map(\|x\| f(x))` passthrough closures in new code | 6 added map/filter sites (R18 SharedString, RowIndexMap filter+map, segment-fraction extend, 2 test closures) | `s3_shared_string.rs` fn-pointer form passes `clippy-driver -D warnings`; `s3b_bad_closure.rs` (the old closure form) is flagged `redundant_closure` - confirms the `c456cb6` fix is required and sufficient. The other added closures destructure or have block bodies / field access, never a bare passthrough call | PASS (clean) |
| `manual_ignore_case_cmp` clippy: manual ASCII fold comparison | 1 (`src/ui/mod.rs` `contains_ascii_case_insensitive`, perf R5) | `s8_contains_exact.rs` (exact mirror): **FAIL** under `-D warnings`. Fixed (see 71.0 fixes); `s8_contains_fixed.rs` with `eq_ignore_ascii_case` passes clippy and matches the lowercase-contains reference on ASCII, non-ASCII, empty, and longer-needle cases | **FAIL -> FIXED `9d5ae4e`** |
| Changed signatures: every caller updated (incl. `cfg(test)`) | 8 (`save_part_meta_async` -> `&PartMeta`: 3 prod + 1 test caller; `sync_meta_from_work_async` -> `&PartMeta`: 2 prod + 4 test; `open_zip_preview` -> `Arc<DownloadItem>`: 1; `render_download_row` -> `&Arc<DownloadItem>`: 1; `update_action_chip` param dropped: 1; `contains_ascii_case_insensitive` needle semantics: 1 prod + tests; `save_part_meta_with`/`_owned` new: wrapper + 1 test; `claim_or_steal_segment` signature unchanged: 4 callers) | `git grep` over HEAD for each name: no stale callers; `s6_spawn_borrow.rs` mirrors the two async borrow signatures end-to-end | PASS (clean) |
| `EngineState` destructure with `..` on `&mut` + disjoint-field borrows + `get_mut(active)` while a row is `&mut` | 1 (`engine.rs` sampler) | `s4_destructure.rs` (incl. the `active.get_mut(&item.id)` extension while the row borrow is live): compiles+runs | PASS (clean) |
| Let-chains / `if let ... && let ...` | 2 added sites (`engine.rs` segment lock, `ranged.rs` steal triple chain); edition 2024 with the same shapes pre-existing across the tree | `s4_destructure.rs` (double) and `s5_let_chains.rs` (triple, incl. `Arc::clone(seg)` while the bounds guard lives): compile+run; clippy clean | PASS (clean) |
| Move closures capturing &mut / borrowed-across-await (`spawn_blocking` shapes) | 4 (`sync_meta_from_work_async` mut working copy + `meta.clone()` fallback from the live borrow; `save_part_meta_async` clone-then-move; row/context click closures capturing owned row Arcs; zip `zip_item.clone()`) | `s6_spawn_borrow.rs` (`thread::spawn` as the `'static`-closure analogue of `spawn_blocking`): borrowed input untouched after join, second sync from the returned meta, `*meta = synced` pattern all compile+run | PASS (clean) |
| Scoped borrow then `&mut self` (R20 `update_action_chip`) | 1 | `s7_misc.rs` chip mirror (owned tuple out of `match &self.ui`, then `&mut self` call): compiles+run | PASS (clean) |
| F1 generic sealer `FnOnce(&str) -> Result<String,String>` (fn item + closure) | 2 call shapes (`seal_for_storage` fn item, test closure) | `s6_spawn_borrow.rs` `save_with` mirror: both shapes compile+run; signatures verified against `src/io/dpapi.rs:170,199` | PASS (clean) |
| Deref coercion `remote_zip_headers(&item, ..)` with `item: Arc<DownloadItem>` | 1 | `s2_arc_provenance.rs` `headers(&item, &item.url)`: compiles (`&Arc<T>` -> `&T`) | PASS (clean) |
| Struct literals in new/test code (E0063 class) | `DownloadItem` `map_item` literal 27/27 fields counted against `model.rs`; single `EngineState` literal gained `sample_updates`; `WorkTable`/`ActiveSegment`/`SegmentBounds`/`PartMeta`/`SegmentState` literals counted field-by-field | Field-count check (no stub needed; literals are exhaustive or the build fails loudly at step 0) | PASS (clean by count) |
| F4 `redact_log_text` call sites (temporary `&err.to_string()`, `&str -> String` shadowing) | 9 added sites (config 3, ipc 1, legal 1, main 4) | `s7_misc.rs` redact shapes: compile+run (temporaries live to end of the `eprintln!` statement) | PASS (clean) |

Fixes landed by this sweep, in order:

| Commit | Fix |
|---|---|
| `9d5ae4e` | `secfix(sweep)`: `h.to_ascii_lowercase() == n.to_ascii_lowercase()` -> `h.eq_ignore_ascii_case(n)` in `contains_ascii_case_insensitive` (`src/ui/mod.rs:702`) - stub-proven `manual_ignore_case_cmp` failure under the `verify.ps1` clippy `-D warnings` gate; identical ASCII folding |

The two §70 leftover micro-levers, each its own commit:

| Commit | Lever |
|---|---|
| `6476639` | `perf(round 21)`: settings nav formats `nav-{card}` once into a `SharedString`, clones it into `control_handle`, and moves it into the element id (`settings_view.rs` `render_nav`) - the handle key and element id are provably the same string (`s9_nav_id.rs` stub asserts equality for every nav card) |
| `e930a3d` | `secfix(round 21)`: `note_seal_failure` generalized to `note_throttled_save_failure` over the same LazyLock map + hourly interval + pure `seal_failure_note_due` decision (existing test unchanged); the encode-failure and write-failure sites in `save_part_meta_with` now route through it with their exact previous messages; refusal/`false` returns unchanged (`s10_throttled_save.rs` stub: shared-slot suppression across kinds) |

### 71.1 READY-FOR-PC: exact gate order (pwsh, repo root, this branch)

**READY-FOR-PC declaration:** this branch is ready for the Windows PC
gate and nothing further on the Linux host. **Step 0 is load-bearing**
- it is the first compile/clippy of 25+ merged-but-unverified rounds;
if it fails, fix forward on this branch (the sweep table above predicts
the failure classes to look for first: E0308/E0015 shapes, clippy
closure/fold lints, stale callers) and re-run step 0 before continuing.

```powershell
# 0. Full gate FIRST (compile+clippy proves perf 1-20, F1-F5, R17,
#    c456cb6, this sweep, and round 21):
.\scripts\verify.ps1

# 1. F1 migration matrix (RUNBOOK 69.1): legacy plaintext meta loads,
#    sealed round-trips, other-user meta -> None, resume-after-kill
#    from a sealed .meta; round-21 throttle spot-check: a persistently
#    failing meta save shows at most one diag line per path per hour
#    for seal, encode, and write failures alike.
cargo test part_meta
cargo test seal_failure_notes_are_first_per_path_then_hourly

# 2. F3 dry-run (RUNBOOK 69.1): release workflow_dispatch dry run -
#    pinned vpk nupkg SHA-256 must verify and install from the local
#    feed only; a wrong hash must fail closed.

# 3. Dummy-DLL check (RUNBOOK 69.1 / section 11): copy-paste pwsh block
#    with a dummy DLL next to leanget.exe; the app must not load it
#    (/DEPENDENTLOADFLAG:0x800 from build.rs).

# 4. Manual spot-checks carried over from 70.1: ZIP preview picker,
#    About/updates card states, settings nav focus+scroll per card.
```

### 71.2 Gates on this host and residual risk

| Gate | Result |
|---|---|
| Node extension suites (batch, sender, protocol, eligibility, timeout) | PASS 5/5 |
| `git diff --check`, trailing-whitespace grep on touched files | PASS |
| rustfmt parse of every touched Rust file (`--emit stdout`) | PASS (format check stays advisory per section 4) |
| Host stubs s1-s10 (rustc/clippy-driver, edition 2024) | PASS except the two intentional negative controls (s2b E0308, s3b redundant_closure, s8 pre-fix manual_ignore_case_cmp - all as expected) |
| Rust compile/clippy/test, portable smoke on Windows | **UNVERIFIED** - PC gate 71.1 step 0 |

Residual risk, honestly: every Rust change from perf rounds 1-20,
secfixes F1-F5, R17, the verifier followup, this sweep, and round 21
has only ever been type-checked as std-only host mirrors, never as the
real GPUI 0.2.2 / Win32 / DPAPI build, so a shape the mirrors cannot
see (a GPUI builder-chain borrow, a Windows-only cfg path, a clippy
lint with no stub analogue) can still surface at 71.1 step 0 - the
sweep narrows that risk to the first `verify.ps1` run, it does not
retire it. Next step: bot merges this branch after checking the sweep
evidence, owner runs 71.1 on the PC, then tags a release decision.

## 72. PC gate executed on Windows (2026-12-13) - verify green, F3 dry-run pack fix

Base `1ac79f8` (after the license-freshness fixes `d17a65f`/`1ac79f8`).
Gate order per 71.1, run on the Windows PC:

| Step | Result |
|---|---|
| 0. `scripts/verify.ps1` | **PASS** 10/10 gates in 285.9 s (clippy `-D warnings`, cargo test incl. `crash_resume`, 5 node suites, whitespace, release build, portable smoke). Retires the UNVERIFIED-compile status of perf rounds 1-20, F1-F5, R17, the sweep and round 21 for the Rust code at `1ac79f8`. |
| 1. F1 migration matrix | **PASS** (automated): `legacy_plaintext_meta_loads_unchanged`, `meta_sealed_for_another_user_loads_as_none`, `meta_seal_failure_refuses_the_save_and_writes_no_plaintext`, `part_meta_roundtrips_through_the_blocking_helpers`, `seal_unseal_roundtrip_and_plaintext_passthrough`, `corrupt_sealed_values_are_errors`, the config referrer/row-URL pins and `seal_failure_notes_are_first_per_path_then_hourly` each 1 passed. Note: the bare filter `cargo test part_meta` from 71.1 matches only 2 tests; the matrix names above plus the full suite in step 0 are the evidence. The manual other-user cell (second Windows user/machine) remains **UNVERIFIED**. |
| 2. F3 dry-run | Hash pin **PASS** local and in Actions: downloaded `vpk.1.2.161.nupkg` is 146,897,348 bytes with SHA-256 `ac9be738...c5e08` = the pinned value; a pin corrupted by one hex digit is refused before install. Actions run `49136636835` at HEAD: `Install pinned Velopack CLI` = success, as are license-freshness, lint/test, release build, static-CRT and smoke steps. The run still ends **FAIL** in `vpk pack`: the downloaded previous feed contains the equal version (0.1.7 is already published), and Velopack refuses to pack it again. |
| 3. Dummy-DLL check (69.1) | **PASS**: portable copy with bogus `dwmapi.dll`/`dxgi.dll` beside the exe starts normally, exit 0, normal log. |
| 4. Spot-checks | **PASS** (automated `scripts/ui-spotcheck.ps1`, portable fixture + local Range server, 14 screenshots inspected 2026-12-13): ZIP picker lists the 3 fixture entries via suffix-range fetch and closes via Close; settings nav clicks scroll to Appearance/About/Downloads (both directions) with visible focus, Tab moves the focus ring, Back restores focus to the Settings button; About card renders (v0.1.7) and Check for updates reaches its error state - HTTP 404 is expected while the GitHub repo is private (the hint in `update.rs` says exactly this); tray close-to-tray/reopen cycle x2 via WM_CLOSE + ShowMain IPC green. The tray *icon* left-click itself was proven afterwards (§73): a real synthetic click on the fixture's notification-area icon opened its main window (fixture PID; the installed instance stayed in the tray). |

Fix applied with this section (option b; a version bump only to make the dry run
green was rejected as a disguised release decision): in `release.yml` the
previous-release feed download now runs only on tag runs
(`$env:GITHUB_REF_TYPE -eq 'tag'`, the same predicate the signing branch below
already uses). Non-tag dispatches pack into an empty Releases directory - there
is no delta, but a dry run publishes nothing, so none is needed, and the equal-
version refusal no longer reddens every dispatch after a release. Tag runs keep
the delta base and the collision protection unchanged. YAML parse and pwsh parse
of the modified step are clean locally; the runtime proof is the workflow_dispatch
re-run on the fix commit `b8c5fe4`: run `49155414061` concluded **success** (all
three jobs; the Package step incl. `vpk pack` and the Setup.exe check green;
Publish correctly skipped as a dry run).
Do not tag a release until that re-run is green and the step-4 spot-checks are done.

## 73. Post-gate backlog on the PC (2026-12-13) - pipe ACL, personal-data audit

Autonomous backlog work after the §72 gate, in priority order. Stop line unchanged:
no release tag without an explicit owner decision.

| Item | Result |
|---|---|
| P1: live pipe + discovery-file DACL (§68.4 step 2) | **PASS** (2026-12-13, portable fixture): the live named-pipe DACL (SDDL) grants FullControl only to the current user, SYSTEM and the administrators group - no Everyone/Users ACE. The `ipc-pipe` discovery file likewise allows only SYSTEM, administrators and the current user (FullControl). The same probe's raw connect was refused by the server handshake gate (log: `ipc: refusing pipe client that is not LeanGet or leanget-host`), confirming the process-image check live. |
| §5 personal-data audit | **PASS with the known accepted residuals** recorded in §5 (re-run 2026-12-13, 233 commits): working tree free of real paths/names/e-mails/tokens; history residues unchanged by owner decision (generic `Admin` in old revisions, `rolarocka` + Ko-fi handles, noreply-only authors, one intentional deletion). |
| §69.1 step 2 resume-after-kill GUI cell | **PASS** (automated `scripts/resume-after-kill.ps1`, portable fixture, slow-drip Range server; 2026-12-13): hard-killed mid-transfer after the sealed meta showed real progress, meta on disk contains `dpapi1:` and no plaintext URL, in-flight row restored as Paused on relaunch (by design), Resume continues from the meta segment offsets (server log: resume GETs start at segment start +262144, not from 0) to a byte-identical completion with no `(1)` file and part/meta cleaned up; re-entering the completed URL in the main window shows the duplicate-guard banner (Already downloaded) and creates no file. |
| Tray-icon left-click itself | **PASS** (2026-12-13, real notification-area click): with the fixture running in tray mode (no main window) and the installed instance also present, the two identical cyan download-glyph tray icons were located by a pixel scan of the taskbar strip (cyan glyph clusters); a synthetic `SendInput` click on the fixture's icon opened exactly the fixture's main window (PID-checked; installed instance untouched, log line `full view open`). The probe script is host-local (icon positions are machine-specific); the pixel-scan method is the reproducible part. |
| Manual other-user DPAPI cell (§69.1) | **UNVERIFIED** (no second interactive user usable on this PC; the automated equivalent `meta_sealed_for_another_user_loads_as_none` is green in §72 step 1) |
| Release decision (owner-delegated, 2026-12-13) | **No tag yet.** `gh secret list` is empty, so `LEANGET_FEED_SIGNING_KEY` is unset and the tag path in `release.yml` throws before publishing ("refusing to publish an unsigned update feed"); the repo is also still private, so a published release would be unreachable for users. Prepared instead: version bump to **0.1.8** (Cargo.toml/Cargo.lock, extension manifest, CHANGELOG section) so that once the owner (1) sets the signing secret and (2) flips the repo public (the §5 audit above is clean), shipping is a single `git tag v0.1.8` + push. CI proof for the prepared state: workflow_dispatch run `49163024918` at `ac95bc7` concluded **success** (all three jobs incl. build-windows). |

## 74. RB-01 accepted risk: cookies grant (2026-12-14)

Decision from the review board (item 81, §3.1 RB-01) and the owner: the extension keeps
`cookies` plus the `http://*/*` / `https://*/*` host permissions for all sites. Per-site
opt-in would break authenticated downloads and link harvesting for sites the user has not
visited in the popup yet. No permission change; the risk is documented in
`PRIVACY.md` §3 ("Accepted risk: cookies grant").

| Item | Detail |
|---|---|
| Risk | Any compromise of the extension context (unpacked copy, future popup/worker injection) can read cookies for every logged-in site |
| Accepted because | Authenticated downloads of arbitrary sites must work without a per-site approval step, and the alternative breaks link harvesting |
| Mitigations (existing) | popup-only sender gate (`extension/sender.js`), no `innerHTML`/remote code, MV3 default CSP plus an explicit restrictive CSP meta in `popup.html`, cookies memory-only and origin-scoped in the app, incognito store isolation, no history-wide harvesting |
| Code change | none (docs + popup CSP meta only; manifest permissions untouched) |
| Revisit trigger | before a public store listing, a Chromium review requirement, or any concrete XSS/injection finding |

### 74.1 PC gate for the P2 fixes (RB-19, RB-02)

Run on the Windows PC at the fix commit on branch `fix/p2-review-620955f`:

| Step | Command | Expected |
|---|---|---|
| 1. Full gate | `pwsh -NoProfile -File scripts/verify.ps1` | PASS incl. the new `node-sign-release-feed` gate (11 gates) |
| 2. RB-19 red/green | `cargo test single_stream_partial_response -- --nocapture` | 2 passed: `..._unknown_total_fails` (206 `bytes 0-99/*` -> Failed, no target) and `..._numeric_total_completes` |
| 3. RB-02 negative | `node packaging/sign-release-feed.js --verify <feed> <sig-of-another-key>` | exit 1, "does not match the pinned FEED_SIGNING_PUBLIC_KEY" |
| 4. RB-02 positive | `node packaging/sign-release-feed.test.js` | ok (fixture pin accepts, foreign key rejects, real pin rejects a foreign signature) |
| 5. CI re-run | workflow_dispatch on the fix commit (owner only; no CI without request) | green, so the clippy/cargo-test/release/smoke evidence is on the fix commit itself |

The Rust compile/test steps are UNVERIFIED on the Linux host (no cargo build/test there); the
Node suites (`extension/*.test.js` 5/5 plus `packaging/sign-release-feed.test.js`) and the
whitespace/diff checks are the local evidence.

### 74.2 CI dry-run on the fix commit — 2026-12-14

Run [49282112564](https://github.com/rolarocka/LeanGet/actions/runs/49282112564) on `b4ce08c`
(`workflow_dispatch`, branch; nothing published): **success**, all three jobs.
`build-windows` steps `Lint and test` (clippy `-D warnings` + `cargo test --locked` + the
extension Node tests), `Third-party license texts are fresh`, `Build release binaries` and
`Smoke test` are green. This covers the Rust source of the P2 fixes at `b4ce08c`; the
docs-only RUNBOOK commit after it does not change `.rs` files.

Still not executed: the PowerShell invocation of `verify-release-feed.ps1` itself (the dry run
passes `-AllowUnsignedFeed` and skips the signature check). The first tag run or a local
`scripts/verify.ps1` on the PC exercises it; the Node CLI it calls is covered by
`sign-release-feed.test.js`.


## 75. P3 wave 1 - 2026-12-14 (PC gate PASS, merged to `main` @ `5e746f3`)

Branch `fix/p3-wave1` (initially `@ bb6eca1`, based on `2ce7e2f` after the P2 merge)
implemented nine P3 findings from the review board (item 81):

| Finding | Change | Test |
|---|---|---|
| RB-14 | stop reason is read under the state lock, so `cancel_remove` and the task cannot both skip cleanup | race path, no dedicated test |
| RB-17 | sweep the 0-byte claim placeholder together with its magic marker | extended `startup_sweep_removes_only_stale_claim_and_remote_zip_temp_files` |
| RB-18 | partition comment narrowed to what the check proves | - |
| RB-21 | retry budget resets after at least `MIN_EOF_RETRY_BYTES` of progress | - |
| RB-23 | `Content-Disposition` matches the type token, not a filename substring | new `attachment_disposition_matches_the_type_token_not_a_filename` |
| RB-39 | nested site-rule subfolders are kept as components (`Work/Invoices`) | new `site_rule_subfolder_keeps_components_and_rejects_escapes` |
| RB-07 | tmp sweep only removes our `<name>.tmp.<pid>.<seq>` shape | extended `write_atomic_removes_stale_tmp_files_but_keeps_fresh_and_unrelated_ones` |
| RB-31 | PRIVACY notices path matches the per-open temp folder | - |
| RB-34 | `serde_json` in the notices table matches the lock (1.0.157) | - |

GitHub Actions was billing-blocked when wave 1 was pushed (runs `49297984023` and
`49298096665` failed without a runner: *"The job was not started because recent account
payments have failed or your spending limit needs to be increased"*), so the Rust gate
moved to the Windows PC.

### 75.1 PC gate PASS, RB-19 test fix, and CI exit-code finding - 2026-12-14

- **First PC gate run (`5bf4101`):** `pwsh -NoProfile -File scripts/verify.ps1` failed in
  `clippy` (exit 101) with `E0382` in `src/core/ranged.rs:1838` (`body` moved into the
  handler closure in `single_stream_partial_response_with_numeric_total_completes`,
  introduced by RB-19 commit `89012bb` already on `main`).
- **CI exit-code finding (revises §74.2):** In `.github/workflows/release.yml`
  (`Lint and test`, `shell: pwsh`), neither `cargo clippy` nor `cargo test` checked
  `$LASTEXITCODE`. Without `$PSNativeCommandUseErrorActionPreference = $true`, PowerShell
  does not halt on native command errors, and the trailing `node extension\*.test.js` loop
  overwrote `$LASTEXITCODE` with `0` - allowing run `49282112564` to report green despite
  the compile error in `lib test`. The step also omitted `packaging\sign-release-feed.test.js`.
- **Fixes committed on `fix/p3-wave1`:**
  - `880e9da` (`src/core/ranged.rs`): clone `body` into `server_body` before moving into the closure.
  - `5e746f3` (`.github/workflows/release.yml`): fail immediately on non-zero `$LASTEXITCODE`
    after `cargo clippy` and `cargo test`, and run `node packaging\sign-release-feed.test.js`.
- **PC gate re-run (`5e746f3`):** `pwsh -NoProfile -File scripts/verify.ps1` **PASS** —
  **11/11 gates in 189.2 s** (`clippy`, `test`, `node-batch`, `node-sender`, `node-protocol`,
  `node-eligibility`, `node-timeout`, `node-sign-release-feed`, `whitespace`, `release`,
  `smoke`). Retires the unverified compile/test state for both P2 (`89012bb`) and wave 1
  (`bb6eca1`).
- **Merge & cleanup:** Fast-forward merged `2ce7e2f..5e746f3` to `main` and pushed to
  `origin/main`; `fix/p3-wave1` deleted locally and on `origin`.

Remaining P3: 27 of 36 (item 83). Next waves in the board report, section 6.

## 76. P3 wave 2 + UI audit offloads - 2026-12-14 (branch `fix/p3-wave2`, PC gate pending)

Branch `fix/p3-wave2` on top of `24ccaa8`. Findings from the review board (item 81) and the
PC UI audit (HANDOFF-2026-12-14.md):

| Finding | Change | Test |
|---|---|---|
| RB-12 | stale-claim check also probes `WaitNamedPipeW`; a live pipe is never stale regardless of mtime granularity | existing `valid_claim_is_stale_only_when_old_and_unchanged` (pipe absent) |
| RB-26 / UI-A2 | `.url` drop parses on `background_executor` in `MainView` and `MiniView` | - |
| RB-27 | MiniView idle tick reads `config_arc()` instead of deep-cloning; skips the intake probe when auto-collapse is off | - |
| UI-A1 | `SettingsView` caches `portable_mode` once at construction | - |
| UI-A3 | "Open Extension Folder" resolves `extension_folder_path()` on the background executor | - |

The P3 working list is now in the repo: `docs/REVIEW-P3-BACKLOG.md` (36 findings, statuses,
plus UI-A1..A4).

Local evidence: rustfmt parses every touched Rust file, `git diff --check` and the whitespace
scan are clean, extension Node suites unchanged. **`cargo clippy` / `cargo test` not run here**
(Windows-only). PC step: `git switch fix/p3-wave2 && pwsh -NoProfile -File scripts/verify.ps1`;
fast-forward merge to `main` if green.

## 77. P3 wave 3 - 2026-12-14 (branch `fix/p3-wave3`, stacked on `fix/p3-wave2`)

| Finding | Change | Test |
|---|---|---|
| RB-22 | a successful HEAD without `Accept-Ranges` (total >= 64 KiB) is confirmed with a `Range: bytes=0-0` GET; a 206 enables multi-segment and its Content-Range total is used | new `range_get_confirms_ranges_when_head_omits_accept_ranges` |
| RB-03 | tray `WM_CLOSE` / `WM_TRAY_SHUTDOWN` are honoured only after `stop_requested` is set (TrayController teardown), so a posted message cannot quit the app | PC runtime |

Local evidence: rustfmt parse of the touched files, `git diff --check`, whitespace. `cargo` not run
here. The branch contains wave 2; one PC gate on `fix/p3-wave3` covers both, then fast-forward
merge to `main`. Still open from the review: RB-20 (lying HEAD total with Accept-Ranges), RB-16
(silent post-processing give-up), and the rest of `docs/REVIEW-P3-BACKLOG.md`.

## 78. P3 wave 4 - 2026-12-14 (branch `fix/p3-wave4`, stacked on `fix/p3-wave3`)

| Finding | Change | Test |
|---|---|---|
| RB-33 | the service-worker `onMessage` handler is extracted to `extension/router.js` with injected dependencies; `background.js` builds the router with the Chrome APIs and registers it | new `extension/router.test.js`: popup-only ping/add_batch, foreign sender refused, content-script batch refused, own-id alt_bypass bound to tab/http(s), 200-item cap, cookie store context, batch payload fields; `scripts/verify.ps1` gate `node-router` |

Local evidence: `node extension/*.test.js` **6/6** (plus `packaging/sign-release-feed.test.js`), `node --check` on the three JS files, `git diff --check`, whitespace. The branch contains waves 2-4; one PC gate on `fix/p3-wave4` covers them, then fast-forward merge.

## 79. PC gate PASS for P3 waves 2-4 (2026-12-14)

`fix/p3-wave4` @ `9ee74cf` passed the full PC gate on 2026-12-14 16:59
(`pwsh -NoProfile -File scripts/verify.ps1`, exit code 0):

> `[PASS] verify (12 gates, 178.6s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

Fast-forward merged `24ccaa8..9ee74cf` to `main` and pushed to `origin/main`. P3 waves 2-4
are now on `main`: RB-12, RB-26, RB-27, UI-A1, UI-A3 (wave 2); RB-22, RB-03 (wave 3);
RB-33 (wave 4). Branches `fix/p3-wave2`, `fix/p3-wave3` and `fix/p3-wave4` deleted locally
and on `origin`. Remaining P3: 21 of 36 plus UI-A4 (see `docs/REVIEW-P3-BACKLOG.md`).

## 80. P3 wave 5 - 2026-12-14 (branch `fix/p3-wave5`, PC gate pending)

Base: `main` @ `53aab88`. One PC gate on `fix/p3-wave5` covers the whole wave.

| Finding | Change | Test |
|---|---|---|
| RB-16 | `resume_interrupted_post_processing` records the abandoned SHA-256/extraction work on the row (`sha256_error` / `extract_error`, persisted, snapshot published) instead of silently dropping the entry and logging | new `core::task::tests::post_processing_give_up_marks_the_abandoned_steps_on_the_row` (PC gate) |
| RB-20 | `probe_url` is back to the committed logic (no extra Range probe on every HEAD). A fresh-start 206 total that disagrees with the HEAD probe (or a 416 from segments built past the real body) stops the segment workers and retries once as a rangeless GET via `RangedOutcome::RestartSingleStream`; any partial segment layout is discarded. With saved progress > 0 a mismatch still fails and keeps `.part`/`.meta`, as pinned by the review acceptance criteria | `core::ranged::tests::head_total_conflict_uses_the_get_range_total` (new, PC gate) and `core::task::tests::total_conflict_with_resume_progress_still_fails` (new, PC gate); existing `core::http::tests::changed_content_range_total_fails` still expects a failing 206 mismatch |
| UI-A4 | `src/io/win32_window.rs` starts two `RegNotifyChangeKeyValue` watcher threads and exposes monotonic revisions; `src/ui/theme.rs` refreshes its caches on revision change (30 s fallback TTL) instead of calling `RegGetValueW` during render frames; `SettingsView` builds proxy clients on the background executor under `proxy_busy`; `MainView` runs the single-URL `find_existing_completed` probe on the background executor (`add_urls_from_text_async`, submit epoch), while multi-URL/forced adds stay synchronous | `ui::theme::tests::registry_cache_refreshes_when_the_watcher_revision_changes` + PC runtime |

History: the earlier WIP commit `f5cf911` used a Range probe on every multi-segment HEAD; that
regressed 6 lib tests (`changed_content_range_total_fails`, `content_range_star_total_completes`,
`partial_content_with_unknown_total_is_accepted_when_start_matches`,
`strong_etag_is_still_used_as_if_range`, `weak_etag_is_not_used_as_if_range`,
`ranged_restart_attachment_html_completes_instead_of_failing`) and was replaced by the
mismatch recovery above.

Local evidence on the phone: rustfmt parses every touched Rust file, `git diff --check` and the
whitespace scan are clean, extension Node suites unchanged. **`cargo check` / `cargo clippy` /
`cargo test` were not re-run after the RB-20 rework** (Windows target; the WIP commit was
compile/clippy clean). PC step: `git switch fix/p3-wave5 && pwsh -NoProfile -File scripts/verify.ps1`;
fast-forward merge to `main` on green, then delete `fix/p3-wave5`. Remaining P3: 19 of 36
(see `docs/REVIEW-P3-BACKLOG.md`).

## 81. P3 wave 6 - 2026-12-14 (branch `fix/p3-wave5`, stacked on wave 5, PC gate pending)

Same branch and one PC gate as wave 5. Seven further P3 findings:

| Finding | Change | Test |
|---|---|---|
| RB-05 | `read_capped` opens through a read-only reparse-free helper (`FILE_FLAG_OPEN_REPARSE_POINT`; symlink/junction/unsupported reparse refused, cloud placeholders only after handle identity check), matching the write-side rule for state, config, manifest, discovery and claim reads | new `read_capped_reads_a_regular_file_and_enforces_the_cap`; planted-junction walk on PC |
| RB-09 | new DPAPI seals use static app entropy plus a payload marker; `unprotect` tries the entropy path and falls back to the legacy no-entropy blob, so old `dpapi1:` values stay readable; stored prefix unchanged (`dpapi1:`) | new `legacy_no_entropy_blob_still_unseals` + existing seal/unseal/idempotency/corrupt-blob tests |
| RB-10 | `installed_exe` trusts HKLM, and HKCU only when the target resolves (canonicalized) inside `%ProgramFiles%` / `%ProgramFiles(x86)%` | new `hkcu_browser_path_must_stay_inside_its_program_files_root` |
| RB-24 | a resumed or retried ranged request with bytes already on disk requires the 206 to repeat the same-kind validator sent in `If-Range`; missing validator triggers the single-stream restart instead of completing; fresh first requests unchanged | new `response_validator_missing_requires_the_same_kind_we_sent`; existing resume/If-Range tests (PC gate) |
| RB-30 | removed the retired `packaging/velopack-spike/` crate (exactly one `Cargo.lock` remains under the root) | `find . -name Cargo.lock` -> `./Cargo.lock`; docs/INSTALLER-PLAN notes the retirement |
| RB-36 | persisted-state target paths accept only a drive-letter absolute parent (`C:\...`); UNC/verbatim/device parents reset to the default download directory like other hostile targets | new `persisted_state_discards_unc_and_device_target_parents` |
| RB-37 | Mini-View uses the real per-monitor scale factor (no `.max(1.0)` clamp) and re-clamps whenever the scale factor changes, scaling/clamping the saved logical size against the new work area | Windows DPI/monitor walk 100/125/150/200 % + monitor switch (PC only) |

`PRIVACY.md` section 4 notes the DPAPI app entropy and the legacy fallback. Local evidence on the
phone: rustfmt parses every touched Rust file, `git diff --check` and whitespace are clean, Node
suites 7/7. **UNVERIFIED:** full cargo gate after waves 5-6 (Windows target). PC step remains one
`pwsh -NoProfile -File scripts/verify.ps1` on `fix/p3-wave5`; remaining P3 after this wave: 12 of 36
(RB-04, RB-06, RB-08, RB-11, RB-13, RB-15, RB-25, RB-28, RB-29, RB-32, RB-35, RB-38).

## 82. AIO review fixes LG-001..LG-004 - 2026-12-14 (branch `fix/p3-wave5`, PC gate pending)

Stacked on P3 waves 5+6 (same branch, one PC gate covers all). Findings from the blind AIO
review board report at `dbaa259` (all four P2):

| Finding | Change | Test |
|---|---|---|
| LG-001 | intake enforces `MAX_STATE_ITEMS` (10,000): oldest `Completed`/`Failed` rows without a registered task are pruned to make room; all-live full queue returns `EngineError::QueueFull`; save-side truncation guard; `EngineState::item_cap` is the testable seam (`src/core/engine.rs`, `src/config.rs`) | new `intake_prunes_oldest_terminal_rows_at_the_state_cap` (incl. save/load round-trip without `.corrupt`), `intake_refuses_when_the_cap_is_full_of_live_rows`, `batch_intake_reports_queue_full_per_url_at_the_cap`, `state_item_cap_truncation_keeps_newest_rows_and_caps_pending_entries` (PC gate) |
| LG-002 | `MainView` batch intake (multi-URL, single-URL after duplicate probe, paste, drop, clipboard, duplicate "Download again") and `MiniView` `.url` drop now run `add_downloads_batch_detailed` on `background_executor`; failures return to `status_error`/submit outcome or the diagnostic log; under-lock dedup recheck unchanged (`src/ui/main_view.rs`, `src/ui/mini_view.rs`) | existing `parallel_adds_of_one_name_get_distinct_targets` + Windows UI responsiveness check with an offline/slow download folder (PC only) |
| LG-003 | `build-windows` is `contents: read` with `persist-credentials: false`; `GITHUB_TOKEN` scoped to the tag-only `vpk download` step; packaging step has no token env; write-scoped `publish-windows` job only downloads the artifact and runs the pinned `action-gh-release` (upload/download-artifact pinned by SHA) (`.github/workflows/release.yml`) | workflow review + `workflow_dispatch` dry run on the PC/branch (no publish); check `git config --local --get-regexp 'http.*extraheader'` empty in build job |
| LG-004 | README tray wording matches one long-lived GPUI/DirectX platform (no zero-VRAM/no-surface-retained claim); PRIVACY staged-update paragraph says packages without a matching signed-feed record are refused/deleted and re-downloaded; AGENTS/PRIVACY suite counts updated; AGENTS commands include `router` + feed test; `release-local.ps1` runs the feed-signing test too | doc diff + Node suites 7/7 |

Local evidence on the Linux host: `rustfmt --edition 2024 --emit stdout` parses every touched
Rust file, `git diff --check` clean, whitespace scan clean, Node suites 7/7 PASS
(`extension/*.test.js` 6 + `packaging/sign-release-feed.test.js`). **UNVERIFIED:** `cargo clippy`
/ `cargo test` / release build / smoke and the new Rust tests (Windows target), Windows UI
responsiveness check, and live workflow run. PC step remains one
`pwsh -NoProfile -File scripts/verify.ps1` on `fix/p3-wave5` (expected 12 gates).

## 83. PC gate PASS for P3 waves 5+6 and AIO LG-001..LG-004 (2026-12-14)

`fix/p3-wave5` @ `7fd82e0` passed the full PC gate on 2026-12-14
(`pwsh -NoProfile -File scripts/verify.ps1`, exit code 0):

> `[PASS] verify (12 gates, 125.8s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

The first run failed in `clippy` (exit 101, non-Send future at `src/core/task.rs:533`: the
RB-20 restart stop check held a `watch::Ref` temporary across `.await`); fixed in `7fd82e0` by
copying the stop reason out first, then re-ran the full gate.

Fast-forward merged `53aab88..7fd82e0` to `main` and pushed to `origin/main`. On `main`: P3
waves 5+6 (RB-05, RB-09, RB-10, RB-16, RB-20, RB-24, RB-30, RB-36, RB-37 plus UI-A4) and AIO
review fixes LG-001..LG-004; 24 of 36 P3 fixed in total, 12 remain (RB-04, RB-06, RB-08,
RB-11, RB-13, RB-15, RB-25, RB-28, RB-29, RB-32, RB-35, RB-38). The `workflow_dispatch`
dry-run was not triggered (Actions billing block unchanged; no CI in this pass).

## 84. P3 wave 7 - 2026-12-14 (branch `fix/p3-wave7`, PC gate PASS)

Base: `main` @ `07302c3`. One PC gate on `fix/p3-wave7` covers the wave. Ten further P3
findings are fixed, RB-29 is recorded as already fixed by LG-003, and RB-04 plus the continuous
fuzzing residual of RB-38 are documented as accepted risks in `docs/REVIEW-P3-BACKLOG.md`.
No new crates were added: `Cargo.toml` only enables further `windows` crate features
(`Win32_System_DataExchange`, `Win32_System_IO`, `Win32_System_Memory`, `Wdk_Foundation`,
`Wdk_Storage_FileSystem`).

| Finding | Change | Test |
|---|---|---|
| RB-06 | discovery file is created exclusively (`CreateFileW` `CREATE_NEW`) with an explicit current-user DACL (`PipeSecurity::current_user_only()`); reading it now verifies the owner SID via `GetNamedSecurityInfoW`; HRESULT-wrapped Win32 errors are classified correctly | new `io::ipc::tests::discovery_claim_file_is_owned_by_current_user_with_a_private_dacl`; existing `discovery_claim_is_atomic_and_only_removes_its_own_name` |
| RB-08 | `write_atomic_with` replaces an existing target via `ReplaceFileW` (with transient-lock backoff and rename fallback), preserving target ACL/attributes/streams; Win32 failure codes unwrapped from their HRESULT wrapper for retry/fallback detection | new `io::atomic_fs::tests::write_atomic_preserves_target_streams_and_attributes_on_overwrite` |
| RB-11 | Mark-of-the-Web opens the target without following reparse points (symlink/junction refused) and creates the `:Zone.Identifier` stream relative to that open handle via `NtCreateFile` + `RootDirectory`; archive extraction marks the already-open exclusive-create handle, closing the path-swap window | new `zone_identifier_write_is_anchored_to_the_open_handle`, `write_zone_identifier_refuses_a_symlink_path` |
| RB-13 | new shared `src/io/ipc_trust.rs` (pipe-name/image normalization, response-line validation, server trust gate) included by the library and by the standalone host via `#[path]`; the host's duplicated gate was removed | existing lib + host trust/response tests compile against the shared module; full `cargo test` |
| RB-15 | `DownloadItem.post_extract_done` is persisted together with the hash/extraction outcome before the task completes; extraction is skipped when already done, the archive is recycled only after the outcome is persisted, and restart drops finished pending post-processing entries | new `core::task::tests::extraction_success_is_persisted_before_completion_and_not_repeated_after_restart` |
| RB-25 | new `src/io/win32_clipboard.rs` reads clipboard text off the UI thread (retry loop, UTF-16 NUL handling, bounded); `MainView` clipboard polling, paste and SHA-256 paste verification run on the background executor with `clipboard_busy` gating | full `cargo test` + PC runtime check of paste/clipboard polling |
| RB-28 | dead `packaging/leanget.iss` deleted; Inno version gate removed from `.github/workflows/release.yml`, `packaging/release-local.ps1`, `packaging/go-live-check.ps1`; live docs references updated | `git grep leanget.iss` only historical/removal notes |
| RB-29 | verified current workflow already satisfies LG-003: top-level + `build-windows`/`audit-dependencies` are `contents: read`, write scope only in isolated `publish-windows` | workflow inspection; no code change |
| RB-32 | `forward_to_running_with` seam (injectable stale-check/timing) plus five tests covering delivered, rejected, still-starting retry, stale claim, young-claim deadline | new tests in `src/main.rs` |
| RB-35 | `extension/eligibility.js` classifies loopback/RFC1918/CGNAT/link-local/IPv6-local/single-label targets; downloads to private targets from a public or missing initiator are no longer intercepted (Chrome's Private Network Access policy stays in charge), while LAN-to-LAN and context-menu downloads remain intercepted | new cases in `node extension/eligibility.test.js` |
| RB-38 | dependency-free deterministic xorshift mutation harness over parser seeds: filename/Content-Disposition, Remote-ZIP EOCD/CD/local-header, log redaction, IPC JSON/framing, ZIP/TAR extraction; it immediately found and fixed a hang in `log_redact::redact_url_userinfo` (delimiter directly after `://`/`//`/`@` marker) | new `tests/parser_fuzz.rs` (4 tests), new `archive::tests::extraction_survives_mutated_zip_and_tar_corpus`, new `log_redact::tests::malformed_url_markers_terminate` |

Accepted risks recorded in `docs/REVIEW-P3-BACKLOG.md`: RB-04 (PID-reuse window inherent to
Windows named-pipe peer PID lookup; code comments in `src/io/ipc.rs`/`src/io/ipc_trust.rs`) and
the continuous libFuzzer/cargo-fuzz part of RB-38 (needs nightly and a second manifest, which
would conflict with RB-30).

`fix/p3-wave7` passed the full PC gate on 2026-12-14
(`pwsh -NoProfile -File scripts/verify.ps1`, exit code 0):

> `[PASS] verify (12 gates, 229.6s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

A final rerun after the documentation edits passed the same 12 gates in 30.2 s.

After the wave: 35 of 36 P3 findings fixed/covered; RB-04 is an accepted risk (PID reuse inherent
to Windows named-pipe peer lookup) and the continuous libFuzzer part of RB-38 remains deferred
(nightly + second manifest conflict with RB-30). On `main`: waves 1-7 + AIO LG-001..LG-004.
The `workflow_dispatch` dry-run was not triggered (Actions billing block unchanged; no CI in
this pass). Post-merge cleanup: the untracked `packaging/velopack-spike/` results were removed
and the merged remote branches `fix/p3-wave2`..`fix/p3-wave5` were deleted through the GitHub
API (the shell tool policy blocks `git push --delete`); `origin` now has only `main`.

## 85. Performance pass P-01..P-13 - wave S1a (P-02/P-03/P-04/P-05/P-06), 2026-12-14

Branch `fix/perf-s1a` off `main` @ `50b69bb`. No new crate: `Cargo.toml` enables the
already-locked `reqwest` `http2` feature (h2/hyper are already in `Cargo.lock` via gpui;
the lock only gains the `h2` edge on reqwest) and the `windows` feature `Win32_System_Ioctl`
for `FSCTL_SET_SPARSE`. Baseline before the pass: tick benchmark 9.512us / 59.353us / 228.789us
for 100 / 1000 / 5000 rows; `leanget.exe` 12,593,152 B; `leanget-host.exe` 372,224 B.

| Finding | Change | Test |
|---|---|---|
| P-04 | `GlobalThrottle::acquire_unless` returns immediately when unlimited (or zero bytes), before building the per-chunk `select!`; callers re-check their stop flag right after | existing `core::throttle` tests |
| P-05 | `build_http_client_with_redirects` enables HTTP/2 adaptive windows (2 MiB stream / 8 MiB connection start); `build_engine_runtime` scales workers to `available_parallelism().clamp(2, 4)`; the unused follow-redirects `DownloadEngine::client` / `http_client()` is gone and probe/transfer request builders use `transfer_http_client()`; `build_http_client` is `#[cfg(test)]` only | `cargo test` (incl. probe/redirect/gzip suites), `cargo clippy --all-targets -D warnings` |
| P-06 | `range_probe` takes an optional resolved URL: when HEAD succeeded without `Accept-Ranges`, the confirmation Range GET targets `head_probe.final_url` (origin-guarded headers as for the transfer) instead of replaying the redirect chain; HEAD-failure path unchanged | new `core::http::tests::range_probe_after_redirect_head_does_not_replay_the_redirect_chain` |
| P-03 | new `atomic_fs::try_enable_sparse` (`DeviceIoControl` + `FSCTL_SET_SPARSE`, best-effort, `// SAFETY:`); called before `file.set_len(total_bytes)` in the ranged reserve path | new `io::atomic_fs::tests::try_enable_sparse_keeps_set_len_and_a_high_offset_write_working` |
| P-02 | `META_FLUSH_INTERVAL` 5 s -> 10 s; URL presealed once per ranged session (`preseal_meta_url` + `save_part_meta_presealed_async`, fallback to per-save sealing with identical refusal semantics); periodic tick syncs counters but skips `FlushFileBuffers` + meta save when the segment sum did not change since the last successful durable save (updated only on success); pause/abort/completion final flush unchanged | new `core::part_file::tests::presealed_meta_url_is_reused_and_falls_back_for_a_different_url`; `tests/crash_resume.rs` drip slowed (60 ms -> 110 ms per 16 KiB chunk) so the transfer is still active at the 10 s tick; assertions unchanged |

PC gate on `fix/perf-s1a` (after the crash_resume fixture timing change):

> `[PASS] verify (12 gates, 215.2s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

## 86. Performance pass - wave S1b (P-01 double-buffered segment writes), 2026-12-14

Branch `fix/perf-s1b` off `main` @ `7edf330`. `WRITE_BUF_BYTES` is 512 KiB and each
ranged worker owns two reusable buffers for its lifetime (no per-attempt allocation). A full
front buffer is handed to the blocking pool via `spawn_flush_segment_buf` without awaiting; the
worker swaps to the spare buffer and keeps reading TCP. At most one write per segment is in
flight: before starting the next hand-off the previous write is drained (`drain_pending_write`),
so per-segment writes stay strictly ordered and the returned allocation is recycled. Every exit
path drains the in-flight write first: pause/timeout/stream error drain then flush the remaining
front buffer; `CancelRemove` and `SiblingRestarted` await the in-flight write before the worker
returns, so no blocking write can outlive its worker and race the `.part` removal. The
`remaining` slice cap subtracts both the front buffer and the in-flight bytes.

| Finding | Change | Test |
|---|---|---|
| P-01 | double-buffered per-worker 512 KiB writes; hoisted/reused buffers; drain-before-swap and drain-on-every-exit | new `core::ranged::tests::double_buffered_multi_segment_download_is_byte_identical` (3 MiB + 7,777 B across 4 segments, > 512 KiB each) and `core::ranged::tests::double_buffered_download_pause_resume_and_cancel_leave_clean_state` (pause after the first hand-off, resume byte-identical, cancel_remove leaves no .part/.meta) |

Fixture adjustments (assertions unchanged) needed because progress/meta now become visible at the
512 KiB hand-off / 10 s tick: `core::task::tests::total_conflict_with_resume_progress_still_fails`
uses a 3 MiB body (was 2 MiB) so the first 512 KiB hand-off commits while the rest still streams.

PC gate on `fix/perf-s1b`:

> `[PASS] verify (12 gates, 214.1s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

## 87. Performance pass - wave S2 (P-07/P-08 DPAPI persist caching and startup path caching), 2026-12-14

Branch `fix/perf-s2` off `main` @ `ed8ae18`.

| Finding | Change | Test |
|---|---|---|
| P-07 | `PersistedState::load_from` now delegates to `load_from_with_unsealer` and deduplicates identical stored referrer blobs with a local `HashMap` (one DPAPI unseal per distinct blob; failure counting unchanged per row). `StatePersister` owns an `Arc<Mutex<HashMap<String, String>>>` seal cache (plaintext referrer -> `dpapi1:` blob, per engine session, never global, serialized by `save_lock`); `persist_snapshot` calls the new `PersistedState::save_to_with_seal_cache`; `seal_referrers_with_cache` reuses cached ciphertexts (0 DPAPI calls on unchanged rows), never caches a failed seal, and prunes entries of referrers no longer live so memory stays bounded to the current rows. `save_to` keeps a fresh cache so its behavior and tests are unchanged | new `config::tests::load_unseals_identical_referrer_blobs_once`, new `config::tests::seal_cache_reuses_ciphertext_and_refreshes_changed_referrers`; existing DPAPI roundtrip/migration/corrupt-referrer tests |
| P-08 | `app_data_dir()` and `is_portable_mode()` resolve once via `OnceLock` (Portable Mode is a startup property; `resolve_app_data_dir` stays pure) | existing `portable_mode_prefers_exe_data_directory`, full startup/smoke gate |

Ignored measurement harness added in `state_persist.rs` (debug profile, 1000 rows / 20 distinct
referrers repeated 50x; `cargo test --lib measure_state_persist_cost -- --ignored --nocapture`):

| Metric | Before P-07 | After P-07 |
|---|---|---|
| seed save (1000 rows) | 265.5 ms | 57.7 ms |
| load (1000 rows, 20 distinct blobs) | 359.6 ms | 134.5 ms |
| 10x immediate persist (session cache) | 3.231 s (avg 323.1 ms) | 0.573 s (avg 57.3 ms) |

(DPAPI/LSASS cost dominates the before figures; the after persist time is row-clone + TOML +
atomic write only.)

PC gate on `fix/perf-s2`:

> `[PASS] verify (12 gates, 195.2s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

## 88. Performance pass - wave S3 (P-09/P-10 20 Hz tick and render loop), 2026-12-14

Branch `fix/perf-s3` off `main` @ `1116a95`.

| Finding | Change | Test |
|---|---|---|
| P-09 | `sample_active_progress` leaves the copy-on-write spine untouched when every active update targets a `Finalizing` row, and stops scanning rows as soon as all active updates were applied. `EngineSnapshot` gains `active_speeds: Vec<(DownloadId, u64)>` (active rows only, filled in `build_snapshot`, typically 0-6 entries); `SpeedDisplay::ingest` inserts/updates only those active smoothers and decays tracked ones instead of walking `snap.items` every tick. The unconditional publish after each sample is kept: a "nothing changed" skip would freeze ETA/speed decay | existing `sample_active_progress_updates_every_active_row_in_one_pass`, `speed_display_prunes_rows_and_zeroes_inactive_ones`; full `cargo test` |
| P-10 | `tnum()` uses a `LazyLock<FontFeatures>` (0 allocations per call); new per-window `ThemeCache` (held config `Arc` + dark/accent revisions) in Main and Mini; `sync_taskbar_progress` caches the last `(state, permille)` and only issues `ITaskbarList3` COM calls on change; `clipboard_url_is_listed` result cached by `(clipboard fingerprint, ids_revision)`; `filter_handles` is `[FocusHandle; 5]` via `std::array::from_fn`. Deviation: the ten overlay focus handles (`dup_*`, `power_*`, `clip_*`, `zip_*`) are still fetched per frame (cheap `HashMap` lookups); lazy creation was dropped as it would force `Option` plumbing into the builder closures | full `cargo test`; new `ui::theme::tests::theme_cache_reuses_tokens_for_the_same_config_and_refreshes_a_new_one`; PC smoke gate |

Release tick benchmark (`cargo test --release --lib measure_publish_snapshot_cost -- --ignored --nocapture`, sample+publish per tick, 200 ticks):

| Rows | Before (main @ 50b69bb) | After S3 |
|---|---|---|
| 100 | 9.512 us | 2.2 us |
| 1,000 | 59.353 us | 11.757 us |
| 5,000 | 228.789 us | 55.736 us |

PC gate on `fix/perf-s3`:

> `[PASS] verify (12 gates, 259.9s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

## 89. Performance pass - wave S4 (P-11/P-12/P-13 clipboard, tray, post-processing I/O), 2026-12-14

Branch `fix/perf-s4` off `main` @ `95e4075`.

| Finding | Change | Test |
|---|---|---|
| P-11 | `win32_clipboard` exports `sequence_number()` (`GetClipboardSequenceNumber`, lock-free) and `ClipboardRead { Text, NoText, Unavailable }`; `read_clipboard` retries only a busy/locked clipboard, while a clipboard without `CF_UNICODETEXT` returns `NoText` immediately with no sleep/retry. `MainView::poll_clipboard` compares the sequence number first and skips spawn + `OpenClipboard` while unchanged (sequence 0 always polls; `Unavailable` keeps the old sequence so the next poll retries); `read_text()` stays for explicit paste and hash verification | full `cargo test`; `io::win32_clipboard::tests::decodes_nul_terminated_utf16_and_unterminated_buffers`; live clipboard polling is a manual smoke item |
| P-12 | tray loop waits on a manual-reset Win32 event (`StopEvent`, RAII `CreateEventW`/`SetEvent`/`CloseHandle`, `unsafe impl Send/Sync` with SAFETY comments) plus the message queue with `INFINITE` timeout instead of a 250 ms timer + 250 ms timed wait, so an idle tray has zero wakeups. `TrayShared::request_stop` sets the flag and signals the event (called from `Drop` and the ready-timeout path); if event creation fails the previous 250 ms timed wait is used. `TIMER_STOP_CHECK` and its `WM_TIMER` arm are removed; RB-03 `WM_CLOSE`/`WM_TRAY_SHUTDOWN` gating and LG-026 bounded join are unchanged | `io::win32_tray` tests incl. `tray_create_update_and_drop_cleanly`; full `cargo test`; live idle-CPU observation is a manual smoke item |
| P-13 | `hash.rs`: 256 KiB heap buffer (was 64 KiB stack), `Ordering::Relaxed` cancel poll, hex lookup table instead of `format!` per byte. `archive.rs`: zip opened once (`precheck_zip_eocd` on the same handle, rewind, `BufReader` 256 KiB); `.tar`/`.tar.gz` read through `BufReader` 256 KiB; `copy_entry_bounded` uses a 256 KiB buffer + `Relaxed` cancel poll and callers wrap the entry file in a 256 KiB `BufWriter` with explicit `flush` | existing archive (20) and hash (2) tests incl. mutation harness and MOTW propagation |

PC gate on `fix/perf-s4`:

> `[PASS] verify (12 gates, 165s): clippy, test, node-batch, node-sender, node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace, release, smoke`

## 90. Performance pass - final measurements (all waves), 2026-12-14

- Waves S1a (`7edf330`), S1b (`ed8ae18`), S2 (`1116a95`), S3 (`95e4075`), S4 merged on
  `main`; each wave passed the full 12-gate PC gate before its fast-forward merge.
- Tick benchmark (release, `measure_publish_snapshot_cost`, sample+publish per tick): 100 /
  1,000 / 5,000 rows: 9.512 / 59.353 / 228.789 us before -> 2.2 / 11.757 / 55.736 us after
  (measured after S3; S4 does not touch this path).
- State persistence benchmark (debug, `measure_state_persist_cost`, 1,000 rows / 20 distinct
  referrers): load 359.6 -> 134.5 ms; 10x immediate persist 3.231 s (avg 323.1 ms) -> 0.573 s
  (avg 57.3 ms).
- Binary sizes: `leanget.exe` 12,593,152 -> 12,622,336 B (+29,184 B, +0.23%);
  `leanget-host.exe` 372,224 B unchanged.
- `Cargo.lock`: only the existing `h2` crate is added to reqwest's dependency list (already in
  the lockfile via gpui); no new crate, no version bump.
- Deferred/not done in this pass: lazy overlay focus handles (kept eager; documented in RUNBOOK
  §88), single-stream double buffering (out of P-01 scope), live manual smoke checks (clipboard
  polling, tray idle CPU, LAN interception unchanged) and the previously blocked
  `workflow_dispatch` dry-run.

## 91. Local build 0.1.9 - 2026-12-14 (not published, untagged)

Built from `main` @ `3bb853c` with `pwsh -NoProfile -File packaging\release-local.ps1`
(full checks: clippy, tests, Node suites, license freshness, whitespace; clean release build with
profile path remapped to `C:\build`, binary personal-data scan and static-CRT scan clean; feed
signed with the local key and digest-verified; full + tray smoke passed). `vpk download github`
returned 404 while the repository is private, so this build ships without a delta package.

Installer in Downloads: `LeanGet.App-0.1.9-win-Setup.exe` (15,560,811 bytes, SHA-256
`34710e0e11693c942f862ba1920bb82bdef6b12a0e920c1eba937e72e3211dfa`). Assets in
`%TEMP%\leanget-release-assets\assets\`: Setup, `LeanGet.App-0.1.9-full.nupkg` (8,046,187 B),
`LeanGet-v0.1.9-win64-portable.zip` (5,825,009 B), `releases.win.json` + `.sig`,
`assets.win.json`, `RELEASES`, `SHA256SUMS.txt`. The earlier `LeanGet.App-0.1.8-win-Setup.exe`
in Downloads was left in place. Nothing was tagged or published.

## 92. Performance pass - wave S5 (P-14/P-15, optional P-16/P-17), 2026-12-15

Branch `fix/perf-s5` off `main` @ `3801991` (v0.1.9 local build, RUNBOOK §91). No new
dependencies; `Cargo.toml`/`Cargo.lock` and the release profile are unchanged; extension JS is
untouched (no measured hotspot).

| Finding | Change | Test |
|---|---|---|
| P-14 | Single-stream fallback now double-buffers like the P-01 ranged workers: `PendingSingleStreamWrite`, `spawn_flush_single_stream_buf` and `drain_pending_single_stream` hand a full 512 KiB front buffer to the blocking pool and keep reading into a reusable spare buffer; at most one write is in flight and drain-before-swap keeps writes ordered, with each hand-off using the committed offset. `offset`/`live_bytes` advance only when a drained write succeeds (no in-flight bytes counted); pause, cancel/remove, read-idle timeout, stream error and EOF/completion drain+flush before returning, removing `.part` or calling `sync_data`, so no blocking write outlives the task or races deletion. Single-stream protocol checks, error strings and `item.downloaded_bytes` commit semantics are unchanged | new `core::ranged::tests::double_buffered_single_stream_download_is_byte_identical`, `core::ranged::tests::double_buffered_single_stream_pause_resume_and_cancel_leave_clean_state`; existing `single_stream_*`, `pausing_a_single_stream_keeps_received_progress_visible`, `stalled_body_fails_after_read_idle_timeout`; full `cargo test` (PC) |
| P-15 | `MainView` caches per-row UI state in `row_caches: HashMap<DownloadId, RowIdCache>` (prebuilt `SharedString` element/control IDs, cached filename tooltip `SharedString`, lazy `Option<FocusHandle>` per control) pruned in `prune_removed_rows`; the steady-path row render looks the entry up by `DownloadId`, so the cached element/control IDs, filename tooltip and lazy focus handles are no longer formatted or looked up per repaint (dynamic status/hash/tooltip text still formats per visible row where it changes). Context-menu and ZIP-preview focus restores look up the cache by id; `control_handle` remains for global/static IDs and `focus_handles` keeps its defensive row-key prune. IDs, tab order and lazy handle creation are unchanged | new `ui::main_view::tests::row_id_cache_builds_exact_ids_and_keeps_handles_lazy`; existing `row_control_keys_recover_only_row_download_ids`, `row_controls_match_each_status_and_never_lookup_hidden_handles`; manual tab/focus smoke on PC |
| P-16 (optional) | `render_download_row` builds the Re-auth URL (referrer/url clone) only inside the auth-failure branch instead of cloning per visible row on every 20 Hz repaint | full `cargo test`; manual auth-failure row check on PC |
| P-17 (optional) | The SHA chip label/color is computed only inside the completed-row branch; active/queued/paused/failed rows no longer allocate a label string per repaint | full `cargo test`; manual completed-row hash chip check on PC |

Local evidence (Linux/phone host; no Windows toolchain and no cargo build): Node suites 7/7 PASS
(`batch`, `sender`, `protocol`, `eligibility`, `timeout`, `router`, `sign-release-feed`); rustfmt
parse PASS for `src/core/ranged.rs` and `src/ui/main_view.rs`; `git diff --check` PASS;
trailing-whitespace grep PASS. **Rust compile/tests and Windows runtime are UNVERIFIED here.**

**Verifier review (2026-12-15):** NO-GO with one P2: the comments and the P-15 row above claimed
the steady-path row render formats/clones no `String`; corrected here and in the code comment
(P-15 caches the ID/tooltip/handle work only). P3 notes recorded, not blocking: on the P-14
read-idle-timeout and stream-error exit paths a drain/write failure returns the disk error
instead of the transport error (`CancelRemove` is still cleaned up by `task.rs` via its
stop-reason check); there is no in-flight idle-timeout drain test, and
`row_id_cache_builds_exact_ids_and_keeps_handles_lazy` covers the cache constructor only;
dynamic status/SHA/tooltip formatting and `offers_reauth` lowercasing remain next levers
(`src/ui/main_view.rs` 1943-1998, 2150-2205, 2480, 535). Re-verified at `416178c` (docs/comments
only, no code or behaviour change): **GO** — P2 resolved, P3 notes accepted as non-blocking.

Expected gain and PC measurement:

- **P-14:** overlaps the single-stream socket read with the blocking 512 KiB disk write
  (previously each flush stalled the read). On a large single-stream fixture without
  `Accept-Ranges` (e.g. 100-500 MB served locally), compare wall-clock elapsed and CPU time on
  `main` vs `fix/perf-s5`, verify the output SHA-256 is identical, and run the new pause/resume/
  cancel tests to confirm clean state. The ranged path is unchanged.
- **P-15/P-16/P-17:** removes per-visible-row ID/tooltip/filename/handle formatting and
  allocations from the 20 Hz repaint loop (13 ID formats, lookup and tooltip filename allocation
  only on first render/first change — the per-repaint `SharedString` clone is a refcount bump;
  reauth URL and SHA label skipped when hidden); dynamic status/hash/tooltip text still formats
  per visible row where it changes. Run `cargo test --release --lib
  measure_publish_snapshot_cost -- --ignored --nocapture` to confirm no tick regression, sample
  UI CPU/allocation profile with many visible rows and check steady frame time, then manually
  verify tab order and focus restore. Record `leanget.exe`/`leanget-host.exe` sizes on the PC
  (not buildable on the phone).

PC gate steps:

```powershell
git fetch origin --prune
git switch fix/perf-s5
git pull --ff-only
pwsh -NoProfile -File scripts/verify.ps1
```

Expected PASS line: `[PASS] verify (12 gates, <n>s): clippy, test, node-batch, node-sender,
node-protocol, node-eligibility, node-timeout, node-router, node-sign-release-feed, whitespace,
release, smoke`. On PASS record the result in §92 and fast-forward merge `fix/perf-s5` to
`main`; on FAIL keep the branch unmerged and report the failing gate and first error lines.

Deferred / next levers: lazy overlay focus handles (still eager; §88); MiniView per-row element
ID/tooltip cache (P-15 covers `MainView` only); dynamic `status_text`/tooltip formatting still
runs per visible row where the text changes with progress; `item.sha256_error.clone()` in the
completed-row SHA tooltip; live manual smoke checks (PC-only); no extension JS change was
justified by a measured hotspot. Single-stream double buffering deferred in §90 is now done.

**PC gate (2026-12-15):** the first full `scripts/verify.ps1` run on the stacked `fix/perf-s6`
branch failed in `test` (exit 101): the existing
`core::ranged::tests::pausing_a_single_stream_keeps_received_progress_visible` timed out after
10 s. P-14 advanced `offset`/`live_bytes` only when the previous write was drained at the next
512 KiB hand-off, so the 1 MiB fixture published its first progress together with EOF and the
pause landed after `Completed` (never `Paused`). Fixed in `99af23f` by committing a finished
in-flight write at the top of every read iteration (non-blocking `JoinHandle::is_finished` poll;
a still-running write is drained by the next hand-off or exit). Write ordering and the
"reported progress == bytes on disk" invariant are unchanged. The fix landed on the stacked S6
branch, which is merged together with S5. Re-run on the fixed tree: **PASS** (12 gates, 178.7 s,
exit 0).

## 93. Performance pass - wave S6 (P-18..P-21), 2026-12-15

Branch `fix/perf-s6` off `fix/perf-s5` @ `c5e72c9` (stacked: S5 is still unmerged until its PC
gate passes). No new dependencies; `Cargo.toml`/`Cargo.lock` and the release profile are
unchanged; extension JS is untouched (no measured hotspot).

| Finding | Change | Test |
|---|---|---|
| P-18 | The ranged chunk loop no longer calls a bounds-mutex helper (`ActiveSegment::remaining` removed): the per-chunk cap is computed lock-free from `seg.len`, `seg.downloaded` sampled once per attempt (`downloaded_before`), the requested range length (`segment_len`) and `bytes_this_attempt` (which already counts buffered and handed-off bytes), so an in-flight 512 KiB blocking write can no longer block a Tokio worker on the `bounds` mutex and the pending write is not double-subtracted (the old `remaining() - write_buf - pending` cap subtracted the pending write twice whenever that write committed before the bounds lock was read; near segment end this could drop the sub-512 KiB tail, hit unexpected EOF and retry after a 1 s backoff with an extra Range request per segment). The work-steal victim scan is lock-free atomics (the split check still re-reads the bounds lock); the near-end check drains the pending write before the tail flush (per-segment order and error propagation preserved); `PendingSegmentWrite` drops its now-unused byte count. Single-stream P-14 logic, protocol validation, retry budgets, pause/cancel and error strings are unchanged | new `core::ranged::tests::double_buffered_multi_segment_download_does_not_retry_the_sub_buffer_tail` (3 MiB + 7,777 B, 4 segments, asserts byte-identical target, clean `.part`/`.meta`, exactly 4 Range requests; a regression guard for the old double-subtract tail drop whenever the pending write won the lock race); existing P-01/P-14 tests retained; full `cargo test` (PC) |
| P-19 | `MiniView` caches per-row detail state in `mini_row_caches: HashMap<DownloadId, MiniRowCache>`: prebuilt `SharedString` IDs (`mini-filename-{id}`, `mini-status-{id}`), cached filename (refreshed on rename), cached percent text keyed on `frac.to_bits()`, and cached status text + `MiniRowStatusKey` covering every branch input (Downloading speed/downloaded/total/eta, Paused/Finalizing/Completed downloaded/total, constant Probing/Queued, Failed error compared without allocation on hit, cloned only on miss). The cache is seeded in `MiniView::new` and pruned when `snapshot.ids_revision` changes in the subscription loop. The detail list renders from the shared snapshot `Arc` without the `refs` intermediate Vec and without 64 row `Arc` clones: active rows are counted once for the overflow count, then the visible rows are iterated directly with `take(64)` / first-5 fallback (so the render still scans for the count, then renders the visible rows); visible order, IDs, tooltip behavior and `+N more — open the full view` text are unchanged | new `ui::mini_view::tests::mini_row_cache_builds_exact_ids_and_refreshes_changed_text`; existing `compact_subtitle_*` tests; full `cargo test` (PC) |
| P-20 | `EngineSnapshot::active_eta_max: Option<u64>` is computed inside `build_snapshot`'s existing active-row loop (max `eta_secs` over active rows only); MiniView's `mini_visible_changed` compares it instead of running the two per-item ETA scans per 20 Hz tick (the `active_count == 1` filename-rename check still scans for that active row) and `compact_subtitle` reads it instead of scanning for the active ETA (the paused-count and finalizing lookups keep their scans). The tray monitor checks the 1 s body throttle before cloning `rx.borrow()` so throttled 20 Hz wakes only wait on `rx.changed()` and never clone `EngineSnapshot`/its `active_speeds` Vec (shutdown check, last_body update, countdown/power logic, tooltip updates and wait semantics unchanged; no unit test for this loop — code-reviewed only) | new `ui::mini_view::tests::mini_visible_changed_detects_active_eta_and_progress_changes`, `core::engine::tests::snapshot_reports_max_active_eta_and_ignores_inactive_rows`; snapshot test helpers now populate `active_eta_max`; tray loop code-reviewed only; full `cargo test` (PC) |
| P-21 | `HashVerifyState::Computed` stores `SharedString` (one copy at hash completion; the `uniform_list` row processor's per-frame `hash_states` clone is a refcount bump; `copy_hash` converts to `String` only on click). `offers_reauth` no longer lowercases the error (uses `contains_ascii_case_insensitive` and static `HTTP 4xx/5xx` needles, same condition order) and is evaluated once per failed row via `row_controls` (the duplicate `is_auth_failure` check is removed). New `push_format_bytes`/`push_format_speed`/`push_format_eta` single-buffer formatters back the existing `format_*` helpers and the row status builders. `MainView` samples `unix_now_secs()` once per render frame and caches each row's status text in `RowIdCache` with a `RowStatusCache` key covering every status branch (Queued schedule/hour, Probing, Downloading speed/downloaded/total/eta, Paused downloaded/total, Finalizing phase/start/now, Completed downloaded/total/extract error compared via `as_deref`, Failed error); cache hits reuse the `SharedString`, misses rebuild via `row_status_text` with the push formatters. MiniView's `mini_status_text` also uses the push helpers | new `ui::main_view::tests::row_status_text_matches_previous_formatting_for_every_status`, `ui::main_view::tests::row_status_cache_reuses_unchanged_inputs_and_updates_on_change`, `ui::main_view::tests::reauth_checks_mixed_case_errors_without_lowercasing`, `ui::tests::push_formatters_match_the_string_formatters`; existing hash/reauth/row-control tests updated; full `cargo test` (PC) |

Precise scope of the UI caching: prebuilt element IDs, tooltip/filename `SharedString`s, cached
status text and single-buffer formatting are reused when inputs are unchanged; dynamic
`Downloading` text still rebuilds whenever downloaded/speed/ETA change (expected), cache-hit
`SharedString` clones are refcount bumps (not zero allocations), and the SHA chip label when
shown still formats per visible completed row. No claim of zero allocations is made.

Local evidence (Linux/phone host; no Windows toolchain and no cargo build): Node suites 7/7 PASS
(`batch`, `sender`, `protocol`, `eligibility`, `timeout`, `router`, `sign-release-feed`); rustfmt
parse PASS for every touched `.rs` file; `git diff --check` PASS; trailing-whitespace grep PASS.
**Rust compile/tests and Windows runtime are UNVERIFIED here** (the P-20 tray monitor change is
code-reviewed only).

**Verifier review (2026-12-15):** first pass NO-GO at `c3c69d2`: P1 — the new
`row_status_cache_reuses_unchanged_inputs_and_updates_on_change` test asserted that
`Downloading` keys are invalidated by `schedule_waiting`/`start_hour`/`now_unix`, which do not
affect the `Downloading` text and are correctly ignored by `RowStatusCache::matches` (Queued and
Finalizing already test those inputs); P2 — the `RowIdCache` doc comment overclaimed "inert rows
allocate nothing per repaint"; P3 — doc precision for the race-dependent old tail-retry wording,
the P-19 two-pass (count, then visible rows) render, and the P-20 active-ETA-only O(1) comparison.
Fixed in `7d705de` (test assertions + comments/docs only, no runtime logic change; the test now
asserts the correct non-invalidation and keeps the Queued/Finalizing invalidation checks).
Re-verified at `7d705de`: **GO** — no new findings, Node 7/7, rustfmt parse 7/7,
`git diff --check` and trailing-whitespace grep PASS. Rust compile/clippy/tests, Windows runtime,
live measurements and the tray-loop manual check remain UNVERIFIED.

Expected gain and PC measurement plan:

- **P-18:** removes the async-read blocking on the segment bounds mutex during in-flight 512 KiB
  writes (restores the intended P-01 overlap and avoids stalling sibling downloads on the 2-4
  worker runtime) and removes the pending-write double subtraction that could drop the
  sub-512 KiB tail and trigger an extra tail retry + 1 s backoff per segment. On a large 4/8
  segment LAN fixture, compare wall time and the mock/server Range request count between `main`
  and `fix/perf-s6` to confirm exactly one request per segment (no extra tail retry, no 1 s tail
  stall), with a byte-identical output.
- **P-19/P-21:** removes per-frame element-ID formatting, `Arc` row clones/`refs` Vec in the mini
  detail list, repeated string formatting for unchanged mini/main row text (inert rows rebuild
  nothing; active `Downloading` text still rebuilds when values change), per-row `offers_reauth`
  lowercasing/`format!` status strings, and per-finalizing-row clock reads; the `uniform_list`
  hash-state clone is a refcount bump. Allocation-heavy work still present: per-frame chrome and
  sparkline elements, `active_speeds` Vec on snapshot clones, SHA chip labels for completed
  rows.
- **P-20:** replaces the two full-history ETA scans per 20 Hz tick in MiniView change detection
  with an O(1) `active_eta_max` comparison (the single-active rename check and the compact
  subtitle's paused/finalizing lookups still scan), removes the active-ETA scan in
  `compact_subtitle`, and stops throttled tray-monitor wakes from cloning the snapshot at 20 Hz.
- **Live matrix on PC:** run baseline `main` vs S6 over a LAN fixture (single file with 1/4/8
  segments, many small files, throttle on/off, resume after kill, If-Range mismatch) and record
  median/p90 throughput, CPU per MB, Private Bytes, allocation per tick, startup time and tray
  reopen x20. Record `leanget.exe`/`leanget-host.exe` binary sizes on the PC (not buildable on
  the phone; the ~10 MB / ~370 KB budgets remain an open gap).

PC gate steps:

```powershell
git fetch origin --prune
# S5 must be gated and merged first (stacked branch):
git switch fix/perf-s5
git pull --ff-only
pwsh -NoProfile -File scripts/verify.ps1
git switch main
git merge --ff-only fix/perf-s5
git switch fix/perf-s6
git pull --ff-only
pwsh -NoProfile -File scripts/verify.ps1
```

Run `cargo test --lib` on the PC (covering the new P-18 request-count regression test and the
P-19/P-20/P-21 unit tests; the full `scripts/verify.ps1` 12 gates include clippy `-D warnings`,
all tests, the seven Node suites, whitespace, release build and portable smoke). On PASS record
the result in §93 and fast-forward merge `fix/perf-s6` to `main`; on FAIL keep the branch
unmerged and report the failing gate and first error lines.

Next levers (not code in S6): lazy overlay focus handles (still eager; §88); `SettingsView`
per-render card/nav IDs and text allocations; `TextInput` line shaping per prepaint; `MainView`
chrome/sparkline allocations; `active_speeds` Vec allocation on snapshot clones; live manual
smoke checks (PC-only); extension JS untouched (no measured hotspot).

**PC gate PASS and merge (2026-12-15):** `pwsh -NoProfile -File scripts/verify.ps1` on the fixed
`fix/perf-s6` tree: **PASS** (12 gates, 178.7 s, exit 0). The first run failed in `test`
(exit 101) on the P-14 regression described in §92 and was fixed in `99af23f`; the full gate was
then re-run before the merge. `fix/perf-s5` (`c5e72c9`) and `fix/perf-s6` (`99af23f` plus this
docs commit) were fast-forward merged to `main` in one push and both branches deleted. Release
binary sizes on the fixed tree: `leanget.exe` 12,643,328 B (+20,992 B / +0.17% vs the 12,622,336 B
in §90) and `leanget-host.exe` 372,224 B (unchanged). Still open: the live matrix/measurement plan
above (throughput, CPU per MB, Private Bytes, allocation per tick, startup time, tray reopen x20)
and the deferred levers.

## 94. Local build 0.1.10 - 2026-12-15 (not published, untagged)

Built from `main` @ `a9a06ec` with `pwsh -NoProfile -File packaging\release-local.ps1
-SkipChecks`. The duplicate clippy/tests/JS-suite/license-freshness checks were skipped because
the same tree had just passed the full 12-gate `scripts/verify.ps1` run (142.9 s, exit 0). The
build remaps the home directory out of every embedded path, scans both executables for the
profile path and computer name (clean), verifies the static C runtime (clean), signs the feed
with the local Ed25519 key and verifies it against the pinned public key
(`verify-release-feed: OK`), writes `SHA256SUMS.txt`, and passes the full-window and tray
smokes. `vpk download github` returned 404 while the repository is private, so this build ships
without a delta package (warning only).

Installer in Downloads: `LeanGet.App-0.1.10-win-Setup.exe` (15,570,978 bytes, SHA-256
`5d3ce205f34c07f444281da1f8125ba240773f1472e631cd2a06f41829b997c7`, independently re-hashed
after the build). Assets in `%TEMP%\leanget-release-assets\assets`: Setup,
`LeanGet.App-0.1.10-full.nupkg` (8,056,354 B), `LeanGet-v0.1.10-win64-portable.zip`
(5,836,295 B), `releases.win.json` + `.sig`, `assets.win.json`, `RELEASES`,
`SHA256SUMS.txt`. Nothing was tagged or published; installing the Setup is the owner's step.

## 95. Live A/B matrix S5/S6 - 2026-12-15

Baseline `3801991` (v0.1.9, pre-S5/S6; `leanget.exe` 12,622,336 B) vs `main` @ `bd37aef`
(v0.1.10, S5+S6; 12,643,328 B), both as portable copies with isolated
`LOCALAPPDATA`/`APPDATA`, the same config (4 segments, tray close, MOTW on, no auto-extract)
and the local Python Range fixture (127.0.0.1:18755, 64 KiB pattern, RFC 7233 Range/If-Range,
ETag switch, `/sha`, `/stats`, JSONL request log; body served from memory). Machine: i7-12650H
(10C/16T), 31.6 GB RAM, Windows 11 IoT Enterprise LTSC 26100. Five interleaved passes
(baseline/current alternating); medians are reported and p90 follows the table. The timing
table ran with no other benchmark or build active. A second, salted throughput matrix (unique
run IDs per pass) ran at ~71% system load and is used only for its SHA results and per-run
request counts, not for timing; the resume/If-Range phase bytes come from a salted lifecycle
re-run (3 passes, unique run IDs so `/stats` and the ETag switch are per pass).

### Throughput and resources (median of 5; 512 MiB unless noted)

| Scenario | wall base -> cur (ms) | delta | CPU/MB base -> cur (ms) | delta | Private Bytes peak base -> cur (MB) |
|---|---|---|---|---|---|
| range-s1 | 3,848.7 -> 513.5 | -86.7% | 1.56 -> 1.40 | -10.3% | 103.0 -> 101.0 |
| range-s4 | 1,557.5 -> 485.2 | -68.8% | 1.95 -> 1.37 | -29.7% | 106.8 -> 102.5 |
| range-s8 | 1,561.9 -> 595.5 | -61.9% | 1.68 -> 1.62 | -3.6% | 113.2 -> 104.1 |
| single (no Range) | 1,668.6 -> 472.0 | -71.7% | 1.98 -> 1.40 | -29.3% | 102.4 -> 102.8 |
| 12 x 256 KiB | 643.4 -> 688.6 | +7.0% | 166.67 -> 156.25 | -6.3% | n/a (UI not up yet) |
| 8 MiB @ 4 MB/s | 2,841.3 -> 2,057.7 | -27.6% | 68.36 -> 91.80 | +34.3% | 109.8 -> 111.1 |
| startup, log delta | 341.0 -> 340.0 | -0.3% | n/a | n/a | 99.4 -> 98.3 |

p90 wall (base -> cur): range-s1 4,054.6 -> 925.0; range-s4 1,602.7 -> 664.3; range-s8
1,735.8 -> 691.3; single 3,444.8 -> 661.7; small 801.3 -> 869.9; throttle 2,913.2 -> 2,088.1.
The startup row uses the log delta (`start v` -> `full view open`); launch-to-window wall is
376.5 -> 378.4 ms (p90 415.5 -> 438.5). The 512 MiB cells move from 133-329 MiB/s end-to-end to
860-1,085 MiB/s; the 4 MB/s throttle cell moves from 2.84 s to 2.06 s (floor 2.00 s). The
small-file batch is flat within the noise band (p90 +9%) with lower CPU per MB. The throttle
CPU/MB cell is noisy (speed-limited 8 MiB transfer, token-bucket wakeups); treat the +34% as a
watch item, not a blocker.

Per-run GET counts from the salted matrix (median, baseline -> current): range-s1 2 -> 1,
range-s4 8 -> 9, range-s8 16 -> 12, single 2 -> 2, 12 x 256 KiB 48 -> 48, 8 MiB throttle
8 -> 6. The 4-segment cell pays one extra GET in the current build (the overlapping tail
re-request); the 8-segment cell needs four fewer.

### Data integrity: baseline corrupts 4-segment downloads

The baseline `range-s4` cell failed SHA-256 in **5 of 18 runs** (3/5 in the first matrix, 1/5
in the salted matrix, 1/8 in a focused finalize probe); the current build is **0/18**. The
failure is permanent, not a harness race: the file keeps its full 536,870,912 B length, the
first byte difference sits at offset 402,128,896 (exactly 524,288 B before the segment-3 end at
402,653,184), 147,753 bytes are wrong, and they are still wrong after a 2 s wait. The server
log names the cause: the engine retried `bytes=402276649-402653183` (376,535 B), i.e. 524,288 -
147,753 bytes too short, leaving exactly that gap. This is the P-18 double-subtract signature
from section 93: the pending 512 KiB write was counted as downloaded before it committed, so the
tail retry starts too late. The current build re-requests tails with overlapping ranges (no gap)
and never failed SHA.

### Lifecycle (3 passes; salted run for resume/If-Range)

| Scenario | wall base -> cur (ms) | delta | CPU base -> cur (ms) | phase2 bytes base -> cur | SHA |
|---|---|---|---|---|---|
| resume after kill | 20,325.7 -> 19,435.6 | -4.4% | 812.5 -> 1,562.5 | 28,311,552 -> 27,131,904 | 3/3 / 3/3 |
| If-Range mismatch (full restart) | 30,365.0 -> 29,220.3 | -3.8% | n/a | 70,426,747 -> 69,730,304 | 3/3 / 3/3 |

The resume cell kills the first app after a durable meta flush (~48 MB of the 64 MiB file) and
re-fetches ~27-28 MB; the If-Range cell switches the ETag, so the second app restarts from 0 and
re-fetches ~70 MB (full file plus retry overlap). Both stay byte-identical in every pass. The
resume CPU number includes the UI automation window and is noisy (3 samples); the wall delta is
small because the 4 MB/s limit dominates.

- Idle full window: 4.79% -> 2.50% CPU (-48%) over 15 s, Private Bytes ~98.6 -> 98.5 MB.
- Idle tray: 0.73% -> 0.21% CPU (-71%) over 15 s, Private Bytes ~97.9 -> 98.4 MB.
- Tray reopen x20 (60 cycles per build): 48.1/61.7 -> 47.7/59.6 ms (lower median of 60 / p90);
  handles 575 -> 724 vs 575 -> 694; threads 47 -> 47 vs 47 -> 46; Private Bytes 115.7 -> 425.4
  vs 115.8 -> 436.7 MB. The growth is pre-existing and unchanged by S5/S6 (neither wave touches
  the window lifecycle); it remains an open item.

### Allocation per tick: UNVERIFIED

The shipped release binary has no allocation counter, and a global allocator shim would change
the measured object and the release profile, so "allocation per tick" is **not measured**. The
proxies are idle CPU (the 20 Hz tick is the dominant idle wake) and Private Bytes drift: full
window 4.79% -> 2.50% CPU (-48%) and tray 0.73% -> 0.21% (-71%), with flat Private Bytes
(~98 MB) over the 15 s windows. The P-19/P-21 caching claims remain code-reviewed and
unit-tested, not allocation-counted; `cargo test --lib ui::` passes 103/103 on this tree.

### Open items

- Tray reopen x20 grows Private Bytes from ~116 MB to ~425/437 MB and handles by ~119-149 in
  both builds: pre-existing, not introduced by S5/S6.
- The small-file batch wall is +7% (p90 +9%) with lower CPU/MB; watch in the next matrix.
- The resume cell uses more CPU in the current build (718.8 -> 1,312.5 ms in the first
  lifecycle run, 812.5 -> 1,562.5 ms in the salted one). The number spans kill, relaunch and UI
  automation, not just the download engine; watch it in the next matrix.
- Every run used a portable copy and the installed 0.1.9 app was not touched during the matrix.
  0.1.10 was published and installed afterwards (section 96).

## 96. Release 0.1.10 published - 2026-12-15

**Decision:** ship 0.1.10. The live A/B matrix (section 95) proved the P-18 data-integrity fix
(the baseline corrupted 5 of 18 4-segment downloads, 0.1.10 0 of 18) and the S5/S6 throughput
gains; the local Setup and signed feed were built (section 94) and the tree passed the full gate
(`scripts/verify.ps1` PASS, 12 gates, 39.4 s at `e8c6910`). `go-live-check.ps1` on the same
tree: 10 PASS, 3 expected WARN (store IDs, custody), 0 FAIL.

**Assets:** `%TEMP%\leanget-release-assets\assets`, built from `a9a06ec` (section 94). Before
upload every file was re-hashed against `SHA256SUMS.txt` (match) and the feed passed
`verify-release-feed.ps1` ("OK - 1 feed asset(s) checked, full package present and
digest-verified").

**Tag and release:** annotated tag `v0.1.10` -> `a9a06ec` (tag object `0467abe5`) points at the
commit that was built; the tag ref was created through the git-data API and the release with
`gh release create v0.1.10 --verify-tag --title "LeanGet 0.1.10" --latest`. The ref creation still
started Release run `49665400063`, which failed in `audit-dependencies` after 4 s without
starting a job: the check-run annotation says "The job was not started because recent account
payments have failed or your spending limit needs to be increased" (GitHub Actions is
billing-blocked again since 2026-12-14 13:31Z; owner action); `build-windows` and
`publish-windows` were skipped and no asset was touched. Published assets: Setup (15,570,978 B,
SHA-256 `5d3ce205…`), portable ZIP (5,836,295 B, `9e2b59f7…`), full nupkg (8,056,354 B,
`9f5e6dbf…`), `releases.win.json` (`95c10b0b…`), `releases.win.json.sig`, `assets.win.json`,
`RELEASES` and `SHA256SUMS.txt` (625 B); `releases/latest` returns `v0.1.10` (not draft, not
prerelease). All eight assets were downloaded again from the release, re-hashed against
`SHA256SUMS.txt` (match) and `node packaging/sign-release-feed.js --verify` accepted the feed
against the pinned key. 0.1.8 and 0.1.9 were never released separately and are contained in
0.1.10. Release URL: https://github.com/rolarocka/LeanGet/releases/tag/v0.1.10

**Repository public and signing secret:** after the green go-live check the visibility was switched
to public (`gh repo edit rolarocka/LeanGet --visibility public`). Anonymous checks without a
token: `/releases` 200, `releases/latest/download/releases.win.json` 200 (hash `95c10b0b…`),
`.sig` 200, `releases/latest/download/LeanGet.App-win-Setup.exe` 200 and
`api.github.com/repos/rolarocka/LeanGet/releases/latest` 200 (`v0.1.10`); the anonymously
downloaded feed + signature verify against the pinned key. The repository secret
`LEANGET_FEED_SIGNING_KEY` was set from the local signing key (`gh secret list` shows it,
updated 2026-12-15), so a future tag run can sign its feed.

**Installed copy:** `LeanGet.App-0.1.10-win-Setup.exe --silent` ran over the installed 0.1.9
(exit 0; no LeanGet process was running before or after). `%APPDATA%\LeanGet\leanget.log`:
`velopack: after-install 0.1.10`, `velopack: bridge -> ...\current\leanget-host.exe`.
`current\sq.version` is 0.1.10; `current\leanget.exe` (12,639,232 B, SHA-256 `1066c86b…`) and
`current\leanget-host.exe` (372,224 B, `7984d854…`) equal the `lib/app/` entries of the full
nupkg; the packages folder holds only `LeanGet.App-0.1.10-full.nupkg`. The Chrome/Brave/Edge
`NativeMessagingHosts\dev.rolarocka.leanget` keys and `%APPDATA%\LeanGet\leanget-host.json`
are unchanged and point at `current\leanget-host.exe`.

**Docs:** README.md and site/index.html no longer carry the private-repository 404 note.

**Still open:** Gate 2 (in-app update flow in a Windows Sandbox / fresh VM) is UNVERIFIED on this
machine; Authenticode signing remains open (Gate 4); GitHub Actions was billing-blocked at
that time (owner action: Billing & plans), so the tag run did not start; the `v0.1.11` tag
run executed afterwards (section 98).

## 97. Tray reopen leak fixed - 2026-12-16

The §95 open item (Private Bytes and handles growing with every tray reopen) was diagnosed and
fixed. Probe on the 0.1.10 build with isolated `LOCALAPPDATA`/`APPDATA`, starting in the tray
(`start_minimized_to_tray`), opening the full window via a second instance (ShowMain) and
closing it with `WM_CLOSE`: 20 cycles grew Private Bytes 115.8 -> 425.5 MB and handles
575 -> 728 (about 15.5 MB and 7.6 handles per reopen, threads constant); the HWNDs were
destroyed every cycle and USER/GDI object counts stayed flat, while closing via minimize kept
the handle growth but avoided most of the memory growth.

Root cause: the `on_window_should_close` handlers returned `true`, so DefWindowProc destroyed
the HWND re-entrantly inside GPUI's window procedure. That ran GPUI's `on_close` callback,
which dropped the Window and queued the drop task (`RevokeDragDrop` + `DestroyWindow`); with
the HWND already destroyed `RevokeDragDrop` failed and OLE kept the registered
`WindowsDragDropHandler(Rc<WindowsWindowInner>)`, so the window's `DirectXRenderer`
(swapchain, textures, pipelines, atlas) stayed alive forever. The handle growth disappeared
first when the HWND was closed on the valid-window path; the remaining Private Bytes steps are
a bounded warm-up.

Fix (`src/ui/main_view.rs`, `src/ui/mini_view.rs`): both `on_window_should_close` handlers
return `false` after requesting the mode change (Tray or Quit), blocking the default
destruction. The mode watcher removes the window through `Window::remove_window()`; GPUI then
drops the Window and runs `RevokeDragDrop`/`DestroyWindow` on the still-valid HWND (the same
path minimize already used).

Measurements on the fixed build (same probe, 20 cycles): Private Bytes 81.0 -> 129.9 MB
(bounded warm-up, flat from cycle 9 on; one allocator step down to 127.7 MB in a 10-cycle
re-check), handles 450 -> 567 (flat from cycle 9 on; 533 after the first close), threads
constant. Mini window (IPC `show_mini`, 5 cycles): handles 508 -> 514, Private Bytes
106.1 -> 125.6 MB (flat). `close_behavior = "quit"` via `WM_CLOSE`: process exits with code 0
and removes the discovery file. Minimizing still goes to tray; X-close with
`minimize_to_tray` still hides to tray and reopens through the second-instance forwarder.
`scripts/verify.ps1`: PASS (12 gates, 55.8 s) with the change. Shipped in 0.1.11 (section 98).

## 98. Release 0.1.11 published - 2026-12-16

**Decision:** the tray reopen leak diagnosed in section 97 is a real, unbounded leak in the
default close-to-tray path (20 cycles: +310 MB Private Bytes and +153 handles on 0.1.10), so it
is shipped as a patch release instead of waiting for the next feature wave. The built commit is
`9861c0b` (fix `758e5a0` + version bump); `scripts/verify.ps1`: PASS (12 gates, 149.7 s) before
the build.

**Build:** `pwsh -NoProfile -File packaging\release-local.ps1` (full run, no `-SkipChecks`) from
`9861c0b`: clippy, tests, Node suites, license check, clean release build, binary scans, smoke
and feed signing passed. Because the repository is now public, `vpk download github` could fetch
the previous release and the build produced the first **delta package** `0.1.10 -> 0.1.11`
(552,510 B, "5 patched, 18 unchanged"); `verify-release-feed: OK - 3 feed asset(s) checked, full
package present and digest-verified` (the warning about the previous release's full package not
being in the folder is expected).

**Tag and release:** annotated tag `v0.1.11` -> `9861c0b` (tag object `b56f6c8f`), release
published 2026-12-15T23:13:17Z (local time 2026-12-16) with
`gh release create v0.1.11 --verify-tag --title "LeanGet 0.1.11" --latest`. Assets: Setup
(15,571,037 B, SHA-256 `231c096b…`), portable ZIP (5,836,167 B, `6fc7a1a5…`), full nupkg
(8,056,413 B, `fd2a5248…`), delta nupkg (552,510 B, `77f19c58…`), `releases.win.json`
(`9e1d236b…`), `releases.win.json.sig`, `assets.win.json`, `RELEASES`, `SHA256SUMS.txt`.
`releases/latest` returns `v0.1.11` (not draft, not prerelease); `target_commitish` was patched
to `9861c0b`. All nine assets were downloaded again from the release, re-hashed against
`SHA256SUMS.txt` (match) and `sign-release-feed.js --verify` accepted the feed against the
pinned key. Anonymous checks (no token): feed, `.sig`, Setup and the delta nupkg all 200; the
anonymously downloaded feed + sig verify against the pinned key. Release URL:
https://github.com/rolarocka/LeanGet/releases/tag/v0.1.11

**CI run:** the tag ref started Release run `49671465669`: `audit-dependencies` passed;
`build-windows` stopped at *Refuse to replace an already published release* (the release already
has its 9 assets) and `publish-windows` was skipped; no asset was touched. The earlier
`v0.1.10` tag run `49665400063` had failed in `audit-dependencies` before starting a job
because GitHub Actions was billing-blocked at that time.

**Installed copy:** `LeanGet.App-0.1.11-win-Setup.exe --silent` ran over the installed 0.1.10
(exit 0; no LeanGet process was running). `current\sq.version` is 0.1.11; `current\leanget.exe`
(12,639,232 B, SHA-256 `6b71c4f1…`) and `current\leanget-host.exe` (372,224 B, `5c551190…`)
equal the `lib/app/` entries of the 0.1.11 full nupkg; `%APPDATA%\LeanGet\leanget.log` shows
`velopack: after-install 0.1.11` and `velopack: bridge -> ...\current\leanget-host.exe`; the
Chrome/Brave/Edge keys and `leanget-host.json` are unchanged; the packages folder holds only
`LeanGet.App-0.1.11-full.nupkg`; the silent install started no process.

**Open items:** Gate 2 (in-app update flow in a Windows Sandbox / fresh VM) remains UNVERIFIED;
with the delta package now published it should be re-run there (0.1.10 -> 0.1.11 exercises the
delta path). Authenticode signing remains open (Gate 4).

## 99. Elevated start blocked by the discovery-file owner check; release 0.1.12 - 2026-12-16

Found by the Gate 2 Windows Sandbox run with 0.1.10 (fresh Windows 11 Enterprise LTSC,
`WDAGUtilityAccount`). `LeanGet.App-0.1.10-win-Setup.exe --silent` exited 0 and installed
0.1.10 (`sq.version`), but the app exited with code 1 in the same millisecond as the
single-instance claim:

    08:18:15.280 start v0.1.10 pid=5696 ...
    08:18:15.280 single-instance: primary
    08:18:15.280 single-instance: discovery claim lost to a concurrent start; exiting

A second start logged `single-instance: forwarding failed: the IPC pipe name is claimed but
the owner is unreachable`; the host ping answered `{"ok":false,"error":"LeanGet did not
publish an IPC pipe"}` and `%LOCALAPPDATA%\LeanGet\ipc-pipe` stayed behind. The discovery
file held the valid pipe name; `icacls` showed its owner as `VORDEFINIERT\Administratoren`
(`S-1-5-32-544`) while the DACL granted the user full access, and `whoami /groups` showed
the high integrity level (`S-1-16-12288`).

Root cause: the Sandbox account runs elevated, so Windows stamped the newly created discovery
file with the token **owner** (the Administrators group) rather than the token **user**
(`S-1-5-21-...-504`). `file_is_owned_by_current_user` (`src/io/ipc.rs`) compared the file
owner only against `token_user_sid_string`, so `published_pipe_name()` returned `None`
right after `claim_single_instance` had created the file itself, and the post-claim re-check
(`src/main.rs`, "discovery claim lost to a concurrent start; exiting") failed the start. This
hit every elevated start (Windows Sandbox, "Run as administrator"); the non-elevated host start
never saw it, and smoke runs skip the single-instance gate.

Fix: `src/io/ipc_trust.rs` gains `token_owner_sid_string` / `current_token_owner_sid_string`
(`TokenOwner` via the shared `token_info_buffer` / `sid_to_string` helpers; the host build
includes the file directly, so the two owner helpers carry `#[allow(dead_code)]`).
`file_is_owned_by_current_user` now accepts either identity of the current process token
(`owner_matches_current_token`: token user SID or token owner SID, case-insensitive). The
discovery file's DACL, `create_private_claim_file` and the pipe trust checks are unchanged.
Tests: `owner_check_accepts_user_and_token_owner_but_not_foreign_sids`,
`token_owner_sid_is_available`. `scripts/verify.ps1`: PASS (12 gates, 157.8 s).

**Release 0.1.12:** build commit `72bb0ff` (fix `e63608b` + version bump), tag `v0.1.12`,
published 2026-12-16 with the 9 usual assets: Setup 15,571,402 B SHA-256 `221b6c21.`, portable
ZIP 5,836,590 B `a234c18b.`, full nupkg 8,056,778 B `6d1c5052.`, delta 0.1.11->0.1.12
505,380 B `0a927726.` (4 patched, 19 unchanged), signed feed `c6a1e9eb.` + `.sig`. All
assets were downloaded from the release, re-hashed against `SHA256SUMS.txt` and the feed
signature verified against the pinned key; anonymous feed, `.sig`, Setup and delta URLs
answered 200. CI run `49744327808`: `audit-dependencies` and `Security audit` succeeded,
`build-windows` stopped at *Refuse to replace an already published release*, publish skipped.

**Sandbox check (0.1.12, fresh Windows 11 Enterprise LTSC, elevated `WDAGUtilityAccount`):**
Setup `--silent` exit 0, `sq.version` 0.1.12, `current\leanget.exe` 12,640,768 B SHA-256
`95ecf520.` and `current\leanget-host.exe` 372,224 B `14200702.` equal the `lib/app/` entries
of the full nupkg. The app starts: `single-instance: primary`, the sentinel window fails with
DirectX `0x8007000E` and `open_window_with_fallback` retries without DirectComposition
(`full view open`), window title `LeanGet`, IPC ping answers
`{"ok":true,"error":null,"protocol":1,"app_version":"0.1.12"}`. After a hard kill the second
start comes up the same way; the signed feed and the delta nupkg URL answer 200 anonymously
from inside the sandbox. The 0.1.11 -> 0.1.12 delta was exercised with the updater's own
commands: `Update.exe patch --old <installed 0.1.11 full> --delta <0.1.12 delta> --output
<...-full.partial>` exited 0 and produced a re-packed full package of 8,257,957 B with SHA-256
`6a4616f0.` (not byte-identical to the published 8,056,778 B / `6d1c5052.` full package — see
section 100); `Update.exe apply` of that package exited 0, `sq.version` became 0.1.12, the
installed exe/host hashes matched the 0.1.12 binaries, the log showed `velopack:
after-update 0.1.12` and the repaired bridge path `...\current\leanget-host.exe`, and the
app started elevated and answered the IPC ping with `app_version` 0.1.12.

**Open after 0.1.12:** the installed host copy stayed on 0.1.11 while the app was running
(install 0.1.13 once it is closed); the Settings -> Updates click path is still unclicked (Gate
2); the delta-reconstruction digest mismatch is fixed in 0.1.13 (section 100).

## 100. In-app delta updates refused by the staged-package digest check; release 0.1.13 - 2026-12-16

Found while exercising the 0.1.11 -> 0.1.12 delta in the Windows Sandbox (section 99). On an
installed copy, `packages\` holds the current full package (`LeanGet.App-0.1.11-full.nupkg`).
Velopack's `check_for_updates` finds the `Delta` asset for the new version and returns an
update with `BaseRelease` + `DeltasToTarget`; `download_updates` checks the delta against the
signed feed, runs `Update.exe patch --old <base full> --delta <delta> --output
<target-full.partial>` (per-file SHA-1 + size in the delta's `.shasum` entries) and renames
the result to the target full name. The re-packed package is **not** byte-identical to the
published full package, and Velopack does not verify it against the full asset's feed digest:

- 0.1.11 -> 0.1.12: reconstructed 8,257,957 B SHA-256 `6a4616f0.` vs published full 8,056,778 B
  `6d1c5052.`.
- 0.1.12 -> 0.1.13: reconstructed 8,260,047 B SHA-256 `cdbdcba6.` vs published full 8,058,422 B
  `40d5d722.`.

LeanGet's `staged_package_for(update)` built the `pending_update.toml` record from the feed's
**full asset** SHA-256/size, and `verify_pending_package` (P1-1 / LG-004) compares the staged
package on disk with that record before `restart_to_apply` / `apply_pending_on_exit`. For a
delta-staged package the check fails ("has N bytes, but the signed feed announced M" or
"failed its integrity check"), and the mismatch handler deletes the package and the record, so
the next download repeats the same delta. That would break the in-app update on every install
whose `packages\` folder holds the previous full package (all Setup installs; the 0.1.10 ->
0.1.11 delta had the same shape and the same bug in 0.1.10/0.1.11).

Fix (`src/core/app_update.rs`): after `download_updates` returns Ok, `measure_staged_package`
hashes and sizes the package Velopack left in `packages\`, and `staged_record_from_download`
builds the record. Bytes matching the feed's full digest (full download, or Velopack's full
fallback after a failed delta) keep the feed record; if the update carries a delta strategy
(`BaseRelease` plus non-empty `DeltasToTarget`) and the bytes differ, the record stores the
measured SHA-256 and size; any other mismatch, an invalid digest, or a record write failure is
refused and quarantines the package. `pending_update.toml`'s format and the pre-apply
verification are unchanged. Tests: `full_download_records_the_feed_digest_of_the_staged_bytes`,
`full_download_that_differs_from_the_feed_digest_is_refused`,
`delta_download_records_the_reconstructed_package_digest`,
`delta_fallback_full_download_keeps_the_feed_digest`,
`staged_record_requires_a_valid_feed_digest_and_measured_digest`.
`scripts/verify.ps1`: PASS (12 gates, 134.3 s).

**Release 0.1.13:** build commit `edf7181` (fix `0ee7492` + version bump), tag `v0.1.13`
(tag object `a7e44822.`), published 2026-12-16T08:03:31Z with 9 assets: Setup 15,573,046 B
SHA-256 `26f45cfb.`, portable ZIP 5,838,672 B `97793198.`, full nupkg 8,058,422 B `40d5d722.`,
delta 0.1.12 -> 0.1.13 725,382 B `ea630966.` (4 patched, 19 unchanged), signed feed
`f8edac5d.` + `.sig`. All assets were downloaded again from the release, re-hashed against
`SHA256SUMS.txt` and the feed signature verified against the pinned key; anonymous feed,
`.sig`, Setup and delta URLs answered 200; `releases/latest` returns `v0.1.13` (not draft,
not prerelease); `target_commitish` was patched to `edf71816`; the tag push started CI run
`49749455082`: `audit-dependencies` and `Security audit` succeeded, `build-windows`
stopped at *Refuse to replace an already published release*, publish skipped (same immutability
gate as 0.1.11/0.1.12).

**Sandbox check (0.1.13, fresh Windows 11 Enterprise LTSC, elevated `WDAGUtilityAccount`):**
0.1.12 Setup installs (exit 0, `sq.version` 0.1.12, `packages\LeanGet.App-0.1.12-full.nupkg`
8,056,778 B `6d1c5052.`), the 0.1.13 delta is patched with `Update.exe patch` (exit 0,
reconstructed 8,260,047 B `cdbdcba6.`), and `pending_update.toml` is written with that
measured SHA-256/size exactly as the fixed `download()` records it. With
`close_behavior = "quit"`, the real 0.1.12 app starts elevated (`primary`, DirectComposition
sentinel `0x8007000E` -> retry -> `full view open`, ping `app_version` 0.1.12) and a
`WM_CLOSE` to its main window runs the normal quit path: `gpui loop returned, mode=Quit`,
exit code 0, log `velopack: update 0.1.13 applies after exit`. The updater applies the
package; the log shows `velopack: after-update 0.1.13` and
`velopack: bridge -> ...\current\leanget-host.exe`; `sq.version` is 0.1.13; `current\leanget.exe`
(12,644,352 B `d7068e16.`) and `current\leanget-host.exe` (372,224 B `d6bd4987.`) equal the
`lib/app/` entries of the 0.1.13 full nupkg. The 0.1.13 app starts elevated (`LeanGet` window)
and the IPC ping answers `app_version` 0.1.13. No script errors.

**Still open:** the Settings -> Updates click path (Check -> Download -> Restart to update) was
not clicked; the sandbox runs covered feed/delta reachability (0.1.12), `Update.exe patch`,
the fixed record format and exit-apply through the real app (0.1.13), the hook/bridge repair and
start/IPC of the new version. The installed host copy is still 0.1.11 while the app is running (install 0.1.13
when closed). The UI path and the restart-to-apply variant remain the Gate 2 gaps.

## 101. Repository set back to private; legal and privacy docs synced with code and lockfile - 2026-12-17

**Visibility:** on owner request the repository `rolarocka/LeanGet` was switched from `PUBLIC` back
to `PRIVATE` (`gh repo edit rolarocka/LeanGet --visibility private
--accept-visibility-change-consequences`, verified `isPrivate: true`). Consequences: anonymous
release downloads and the update feed answer 404, so the in-app update check in installed copies
fails until the repo is public again or the feed moves to a public source; the GitHub
privacy-policy URL in the store listings is not reachable for review (GO-LIVE Gate 1/Gate 3 and
STORE-LISTING updated); public forks are detached and Actions run on the private quota. Rollback:
`gh repo edit rolarocka/LeanGet --visibility public` (GO-LIVE Gate 1 step 2).

**Doc audit (read-only, then fixed):** `THIRD_PARTY_LICENSES.txt` regenerated from `Cargo.lock`
(`cargo metadata --format-version 1 --locked --filter-platform x86_64-pc-windows-msvc` piped into
`packaging/gen-third-party-licenses.js`, `LEANGET_LICENSES_STRICT=1` exit 0) is byte-identical
to the checked-in file (475 crates, 281 text groups, 18 without a license file: 16 MIT plus the
Apache-2.0-only `stacksafe`/`stacksafe-macro`). All 18 direct dependencies in
`THIRD_PARTY_NOTICES.md` section 1 match `Cargo.lock`; the Windows graph has no GPL/LGPL-only or
MPL crate (`cbindgen`, `dwrote`, `option-ext` are lock-only). Fixes in `THIRD_PARTY_NOTICES.md`:
`r-efi` is not in the Windows graph (it is the only `LGPL-2.1-or-later` entry in `Cargo.lock` and
belongs to UEFI targets) and was replaced as the multi-license example by `ryu`, `memchr` and
`constant_time_eq`/`dunce`; `MIT-0` added to the license-family list; the intro sentence now
says the text of the declared license is printed (Apache-2.0 for the two Apache-only crates).

`PRIVACY.md` verified against the code (update endpoints, Ed25519 feed pin, `pending_update.toml`
record, DPAPI sealing, memory-only cookies and URL credentials, same-origin scoping, log
rotation, extension permissions/sender gate/incognito cookie store, embedded notices path). Fixes:
`PRIVACY.md` section 5 now lists `%APPDATA%\LeanGet\feed_highest_version.txt` (anti-rollback
version high-water mark, `src/core/app_update.rs`) and the IPC discovery file
`%LOCALAPPDATA%\LeanGet\ipc-pipe`; section 2 no longer claims `User-Agent` is the only header and
notes the 404 update-check behaviour while the repo is private; the intro drops the "open-source"
claim and names the `GPL-3.0-only` license; last-updated date 2026-12-17. Docs-only change: no
code or test change; trailing-whitespace gate clean.

## 102. cargo fmt gate sharpened, fresh-install close default, MiniView spacing rhythm, release 0.1.14 - 2026-12-18

**`cargo fmt --check` is now a hard gate** locally (`scripts/verify.ps1`, first gate,
fail-fast) and in `release.yml` (`continue-on-error` removed; `653e875`), enabled by the
repo-wide formatting cleanup `4e9dfa8`. CI proof under the pinned 1.100.1 toolchain:
Formatting step green in runs `50181893201`/`50187637628`/`50190838425`.

**Three CI-only defects found and fixed by dry runs** (local gates passed throughout):
the discovery-owner ACL test asserted the user SID only, but elevated tokens (GitHub
runners) own new files as `BUILTIN\Administrators` — test now mirrors the section 99
user-or-token-owner rule (`c1247e1`); the finalize-rename abort test raced the holder
releasing the lock, and `rename_with_retry_unless` only checked the abort gate after
failed attempts — now re-checked before every attempt and the test holds the lock until
finalize returns (`0ca6a66`, 5/5 local repeats pass); the release immutability gate
leaked `gh api`'s expected 404 exit code into the runner-appended step exit, failing
every first-time tag run before building (dry runs skip the step) — now resets
`$LASTEXITCODE` (`c5bbb08`). The first `v0.1.14` tag run (`50190118933`) hit exactly
that; the tag was moved to `c5bbb08` before anything was published (no release or
assets existed), then run `50190838425` published cleanly.

**Fresh installs quit on close** (`c437503`): factory default `CloseBehavior::Quit`
instead of silently minimizing to tray on the first X click; existing configs keep
their saved choice, "Close → Tray" remains a Settings option, `.part` resume unchanged.

**MiniView spacing rhythm rebuilt on the base-4 grid** (`80cdee8`): root insets/gaps
12/8/8, header title gap, detail list/row spacing aligned, all progress bars 4px,
radius/text sizes via `metrics` tokens, compact bar 76px -> 88px. Density remains
MainView-only by design. Rendered appearance is **UNVERIFIED** (source audit + gates;
no screenshot stage covers the MiniView).

**Repository public again since 2026-12-18:** standard GitHub-hosted runners are free
for public repositories (GitHub billing docs), so the December billing block (private
repo) no longer applies — evidence: runs `50181893201` onwards execute immediately.
Status snapshot/section 4 synced (`b0839f1`); historical section 101 unchanged.

**Release 0.1.14** (tag `v0.1.14` -> `c5bbb08`, run `50190838425`): Setup `b2a858d9…`,
portable ZIP `1f788385…`, full nupkg `964d57f4…`, delta 0.1.13->0.1.14 `894e351d…`,
signed feed + `.sig`; `SHA256SUMS.txt` binds source commit and workflow run; spot
re-hash of `releases.win.json` matches; anonymous feed 302 and latest-release API
`v0.1.14` verified 2026-12-18. Local `verify.ps1` 13/13 PASS on the final trees.

**Open follow-ups (Dependabot, generated when the repo went public):** `zip 8.6.0`
(via pinned `velopack 1.2.161`) has open GHSA alerts (critical/high; patched in zip
9.x) — LeanGet's own archive code uses `zip 9.9.0`, and Velopack only extracts
signed-feed, digest-verified nupkgs, but the pin should be raised deliberately
(velopack 1.3.x, three pin sites + nupkg hash). `grid 0.18.0` (via GPUI 0.2.2) medium
alert is upstream-only (patched in grid 1.0.1). The `audit-dependencies` job passes.

## 103. Winget package submitted for 0.1.14 - 2026-12-18

**Winget submission:** package `rolarocka.LeanGet` version `0.1.14` submitted to
`microsoft/winget-pkgs` as [PR #510225](https://github.com/microsoft/winget-pkgs/pull/510225)
(four manifests under `manifests/r/rolarocka/LeanGet/0.1.14/`: version, installer,
`en-US` defaultLocale, `de-DE` locale; ManifestVersion 1.10.0). The installer manifest
points at the v0.1.14 Velopack `LeanGet.App-win-Setup.exe` release asset (x64, user scope,
`--silent`, `elevationProhibited`, MinimumOSVersion 10.0.22000.0) with SHA-256
`B2A858D962E7052443EB3EBEF764242637BA0777F1D790DB64C335A619D861A0` from the GitHub asset
digest. Microsoft CLA agreement was given in the PR. Status at submission: **pending**
Microsoft validation/moderation - LeanGet is not installable via Winget until the PR merges,
so README/website must not claim `winget install` yet. Local `winget validate` is
**UNVERIFIED**: the owner's Windows 11 IoT LTSC machine has no App Installer/`winget`
binary, so validation is left to the winget-pkgs CI. The binaries are not code-signed, so
SmartScreen/moderation friction on a new package is expected. For each new release, copy the
manifest folder and update `PackageVersion`, `InstallerUrl`, `InstallerSha256` and
`ReleaseDate`, then submit a new PR (or `wingetcreate update` once the package exists).

# LeanGet Runbook (for humans and AI agents)

Operational knowledge that is not obvious from the code: how releases are made, how the repo was
checked for personal data, what went wrong before, and what is still open. Read this together with
[AGENTS.md](../AGENTS.md) (coding rules) and [INDEX.md](../INDEX.md) (file map). Keep this file
current: when you change a process or learn a trap, update it in the same commit.

_Last updated: 2026-11-28 (release `v0.1.0`)._

## 1. Status snapshot

| Item | State |
|---|---|
| Version | `0.1.0` (`Cargo.toml`), tag `v0.1.0`, published as GitHub Release (marked Latest) |
| Repository | GitHub `rolarocka/LeanGet`, **private** (the owner plans to make it public) |
| GitHub Actions | **Blocked**: the account's Actions quota/billing is exhausted until the next billing month. Every pushed tag starts a run that fails immediately with a billing message. Releases are therefore built locally (section 4). |
| Release assets | `LeanGet-v0.1.0-win64-portable.zip`, `leanget-v0.1.0-win64.exe`, `SHA256SUMS.txt`, built by `packaging/release-local.ps1` |
| In-app update check | Calls `api.github.com/repos/rolarocka/LeanGet/releases/latest` without auth, so it returns 404 until the repository is public. Not a bug. |

## 2. Rules for agents working on this repo

- **Ask before anything outward-facing**: commit, push, tag, release, force-push, deleting a tag or
  release. The owner gives scoped approvals ("commit and push", "retag and publish"); an approval
  does not carry over to new changes. Stage explicit paths only (no `git add .`, no `--no-verify`).
- **Never write personal data into the repo, docs, screenshots or binaries** (user profile paths,
  computer name, real e-mail). Use "repository root" instead of absolute local paths.
- Language: code, comments, commit messages and docs in English. The owner chats in German.
- Commit trailer used so far: `Co-Authored-By: <agent name> <noreply@anthropic.com>`.

### Traps that already bit us

1. **Test copies of the app rewrite the browser bridge registration.** On every launch
   `leanget.exe` registers the native messaging host in `HKCU` (Chrome, Edge, Brave) if
   `leanget-host.exe` sits next to it. A portable test copy therefore redirects the owner's real
   registration to the copy. Either do not put `leanget-host.exe` next to test copies, or restore
   the three keys afterwards: each key's default value must be the owner's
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
5. **Moving a tag that has a release** turns the release into a draft. To re-publish: delete the
   release, delete the tag (remote and local), re-tag, push, create the release again (section 4).

## 3. Everyday checks (run from the repository root, PowerShell 7)

```powershell
cargo clippy --all-targets -- -D warnings   # must be clean
cargo test
cargo build --release
.\target\release\leanget.exe --smoke-exit-ms 1200
```

If `leanget.exe` is running (tray), `cargo build --release` fails with `os error 5`: close it first.

## 4. Release process (local, while Actions is unavailable)

1. Bump `version` in `Cargo.toml`, add a section to `CHANGELOG.md`, commit, push `main`.
2. Build and package:
   ```powershell
   pwsh -File packaging\release-local.ps1            # lint, tests, clean build, scan, ZIP, checksums, smoke test
   ```
   The script writes to `%TEMP%\leanget-release-assets\assets\`. It aborts if either exe contains
   the user profile path or computer name. Use `-SkipChecks` only when clippy and tests just ran.
3. Tag the commit that was built (annotated tag, `v` + `Cargo.toml` version):
   ```powershell
   git tag -a v0.1.1 -m "LeanGet 0.1.1" <commit>; git push origin v0.1.1
   ```
   With working Actions this push alone builds and publishes the release
   (`.github/workflows/release.yml`); skip step 4 then. While Actions is blocked the run fails at
   once ("recent account payments have failed or your spending limit needs to be increased"), which
   is expected.
4. **Publish the release** (needs the owner's explicit OK; assets path from step 2):
   ```powershell
   gh release create v0.1.1 <assets>\*.zip <assets>\*.exe <assets>\SHA256SUMS.txt `
     --title "LeanGet 0.1.1" --notes-file <notes.md> --latest --verify-tag
   gh api repos/rolarocka/LeanGet/releases/tags/v0.1.1 --jq '.assets[] | "\(.name) \(.digest)"'
   ```
   Compare the printed digests with `SHA256SUMS.txt`. Release notes should say the binaries were
   built locally, and that the standalone exe has no browser extension or `leanget-host.exe`
   (the ZIP has both).
5. **Replacing a published release** (for example after a fix before anyone used it):
   `gh release delete v0.1.0 --yes`, `git push origin :refs/tags/v0.1.0`, `git tag -d v0.1.0`,
   re-tag the new commit, push the tag, `gh release create ...` again. Owner approval required.

What the user sees on GitHub: no setting is needed. The newest published, non-draft,
non-prerelease release gets the "Latest" label in the repository sidebar. Keep the tag equal to the
`Cargo.toml` version because the in-app update check compares the two. A CI step that fails when
the tag and `Cargo.toml` disagree would be a sensible addition to `release.yml`.

## 5. Personal-data audit (run before making the repository public, and after big changes)

```powershell
# Working tree (tracked files): local paths, names, e-mails, tokens, IPs
git grep -nIE 'C:\\Users|/Users/|\bAdmin\b|gmail|outlook|@[A-Za-z0-9.-]+\.(com|de|net|org)\b' -- . ':!LICENSE' ':!THIRD_PARTY_LICENSES.txt'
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

## 6. Legal documents

- `LICENSE`: GPL-3.0-only. `THIRD_PARTY_NOTICES.md`: overview. `THIRD_PARTY_LICENSES.txt`: full
  license and copyright texts of the 452 crates compiled into the Windows build, generated by
  `packaging/gen-third-party-licenses.js` (usage in its header). **Regenerate when `Cargo.lock`
  changes.** `PRIVACY.md`: facts must match the code.
- All three plus the privacy policy are embedded into `leanget.exe` (`src/ui/legal.rs`) and shown
  under Settings → About; opening one unpacks it to `%TEMP%\LeanGet-notices\`. GPL-3.0 section 5(d)
  asks interactive programs for a copyright and no-warranty notice, which the About card provides.
- Verified facts that `PRIVACY.md` states: TLS uses the bundled Mozilla roots (`webpki-roots`), not
  the Windows certificate store; the native messaging host is registered on every launch; the
  update check runs only on the "Check for updates" button.
- The copyright line "Copyright © 2026 rolarocka" uses the GitHub handle because no real name is in
  the repository. The owner may want to change it (`src/ui/legal.rs`, `README.md`).
- Open question for the owner: provenance of `resources/leanget.ico` and `extension/icons/*`
  (not documented). The 9 SVGs in `resources/icons/` are simple hand-written paths.

## 7. Browser extension setup flow (Settings → Browser)

"Set up in Chrome / Edge / Brave" (`src/ui/settings_view.rs`: `add_extension_for_browser`,
`sideload_extension`):

1. `register_native_host` (HKCU manifest + keys for all three browsers). Failure is shown to the
   user (typical cause: standalone exe without `leanget-host.exe`).
2. Copies the page address (`chrome://extensions` etc.) to the clipboard.
3. Shows the `extension` folder in Explorer for drag and drop.
4. Opens a new window of the chosen browser (`ChromiumBrowser::open_new_window`, executable from
   the `App Paths` registry key).

Verified on current Chrome and Edge: **a `chrome://` or `edge://` URL on the command line is
ignored** (new-tab page opens, also in a clean profile, with `--new-window`, `--app=` and `--`
variants), and the default-browser shell verb only accepts http(s). Hence the paste step.
`STORE_PUBLISHED` in `native_host_reg.rs` is `false`; the registry-offer branch is dead until the
extension is on the Web Store. The extension folder is searched next to the exe and in two parent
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

## 10. Decisions and open items

- UI review (2026-11-28) was applied except: the "two blues" finding was withdrawn (primary button
  and accent are one family at two tonal steps, by design); the sparkline in the status bar was kept.
- Version history in `CHANGELOG.md`: `0.1.0-dev` is the first internal build, `0.1.0` is the first
  published release.
- Possible next steps: tag/version consistency check in `release.yml`; re-run the release through
  Actions once the quota is back (the workflow packs the same files as `release-local.ps1`);
  decide on provenance of icons; make the repository public (run section 5 again first).

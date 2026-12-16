# Plan: Windows installer with browser integration and auto-update

_Status: steps 1–4 and 7 are done (fact check and Windows Sandbox spike 2026-11-29, product integration
and packaging 2026-11-30), and the real package was verified by the owner in Windows Sandbox on
2026-12-01 (install, run, uninstall). Spike verdict: keep **Velopack**. Pack id decided:
**`LeanGet.App`**. Step 5 (in-app update flow): the sandbox pieces (signed public feed, delta
patch, exit-apply through the real app, `after-update` hook, bridge and start/IPC) were verified
with 0.1.12/0.1.13 on 2026-12-16 (see Verification); the Settings click path itself is still
unclicked. The Inno Setup fallback script was removed in RB-28; Velopack is the only installer path.
Releases ship the Setup and the portable ZIP; the standalone exe was dropped on 2026-12-01._

> 2026-12-02: a rebuilt 0.1.4 Setup installed over 0.1.4 on the host (`velopack: after-install
> 0.1.4`, bridge pointing at `current\leanget-host.exe`). The in-app update path (step 5) is still
> unproven. The spike's generated `target\` and `out\` folders were deleted; `spike.ps1` rebuilds
> them.

> 2026-12-01: the earlier silent exit in Windows Sandbox was a failed `open_window`. `src/io/diag.rs`
> now logs it, and the window retries without DirectComposition (RUNBOOK section 9). The owner then
> installed, ran and uninstalled the real package in Windows Sandbox successfully. The log line that
> shows whether the retry was needed was not captured, and the update hook still needed a second
> version at that point.

> 2026-12-01, second pass: the 0.1.4 Setup exists (`packaging\release-local.ps1` now also copies it
> to the user's Downloads as `LeanGet.App-<version>-win-Setup.exe`). Running it over the 0.1.3
> install on the host replaced the app folder, and `leanget.log` proved the hook:
> `velopack: after-install 0.1.4` followed by `bridge -> ...\current\leanget-host.exe`, with all
> three `HKCU` keys and the manifest checked afterwards. A Setup run over an install fires the
> install hook, not `after-update`, so the update hook itself (the in-app path) stays unproven. The
> sandbox kit carries a `update` phase that installs 0.1.3, breaks one key and the manifest path,
> runs the 0.1.4 Setup and asserts the repair (`%TEMP%\opencode\leanget-sandbox`).

> Step 1 (fact check) was done on 2026-11-29 from docs.rs, crates.io and docs.velopack.io; see
> "Verified facts" below. Points still marked _open_ are checked in the spike.

## Verified facts (2026-11-29)

| Topic | Fact | Source |
|---|---|---|
| Crate | `velopack` **1.2.161** is the latest stable (2026-09-29); `1.3.39-g8d2844f` is a pre-release. MIT, MSRV 1.75, no default features. Pin `=1.2.161`. | crates.io API, docs.rs |
| Crate deps | `ureq ^3.4` (second HTTP stack next to `reqwest`), `zip`, `windows ^0.62`, `semver`, `regex`, … TLS backend of `ureq` _open_: must not pull `aws-lc-rs`/CMake (AGENTS.md section 5, item 2); check with `cargo tree -i aws-lc-sys`. | docs.rs |
| Startup | `VelopackApp::build().run()` must be the first call in `main`; it may exit or restart the process. Rust only exposes `on_first_run` and `on_restarted`; `set_auto_apply_on_startup` is **on** by default. | docs.rs `VelopackApp` |
| Hooks | Velopack starts the main exe with `--veloapp-install` (30 s), `--veloapp-obsolete` (15 s), `--veloapp-updated` (15 s), `--veloapp-uninstall` (30 s); no UI, cannot cancel. The crate maps them to `on_after_install_fast_callback`, `on_before_update_fast_callback`, `on_after_update_fast_callback`, `on_before_uninstall_fast_callback` (Windows only); `run()` calls the hook, then `exit(0)`. When the app is not installed, `run()` just returns (dev and smoke runs unaffected). | docs.velopack.io/integrating/hooks; crate source `src/app.rs` 1.2.161 (docs.rs page omits them) |
| Deps check | `cargo tree` with `velopack =1.2.161`: `ureq 3.5.2` with `rustls` + `ring` + `webpki-roots`; no `aws-lc-*`, `cmake`, `native-tls` or `openssl`. | local `cargo tree`, 2026-11-29 |
| Updates | `UpdateManager::new(source, options, locator)` fails when not installed; `check_for_updates` → `download_updates(&info, progress)` → `apply_updates_and_restart` (exits immediately). `wait_exit_then_apply_updates` waits max. 60 s. | docs.rs `UpdateManager` |
| GitHub source | `GithubSource::new(repo_url, access_token: Option<String>, prerelease)`; unauthenticated = 60 requests/h per IP. Proxy support _open_ (`UpdateOptions`/`HttpOptions` not read yet). | docs.rs `GithubSource` |
| Layout | Per-user, no elevation: `%LocalAppData%\{packId}\` holds `Update.exe`, a root stub `{App}.exe` for shortcuts, and `current\` (replaced completely on update). Updater kills processes that lock `current\`. Shortcuts default `Desktop,StartMenuRoot`. Uninstall registry key _open_. | docs.velopack.io/packaging/operating-systems/windows |
| `vpk` | `dotnet tool update -g vpk`, needs the **.NET 8 SDK**. `vpk pack -u <id> -v <ver> -p <dir> -e leanget.exe --icon … --packTitle … --shortcuts … --noPortable --signParams …`; output in `Releases\`. `vpk upload github --repoUrl --token [--publish] [--merge]`. Exact output file names _open_. | docs.velopack.io/reference/cli |
| Caveats | Unsigned packages "may be flagged as a virus" (docs). Setup.exe is one-click (splash only). One `--mainExe`; extra exes like `leanget-host.exe` are just files in the package. | docs.velopack.io |

### Consequences for the design

1. **Hooks via the crate's fast callbacks.** `VelopackApp::build()...run()` goes first in `main`,
   before `claim_single_instance`; the callbacks call `register_native_host` /
   `unregister_native_host` and must not touch GPUI, the pipe or the config UI.
2. **Pack id must not be `LeanGet`.** `%LocalAppData%\LeanGet\ipc-pipe` already holds the pipe
   discovery file, and Velopack installs into `%LocalAppData%\{packId}\`; using `LeanGet` would let
   the uninstaller wipe the discovery folder. Decided 2026-11-30: **`LeanGet.App`**
   (`velopack_hooks::PACK_ID`).
3. **Native host path:** point the manifest at `%LocalAppData%\{packId}\current\leanget-host.exe`;
   the path is stable, the files behind it change on update. Spike checks that Chrome keeps the
   unpacked extension in `current\extension` working after `current\` was replaced.
4. **Auto-apply on startup off** (`set_auto_apply_on_startup(false)`): LeanGet may be mid-download in
   the tray; updates apply only after the user clicks "Restart to update".
5. **Private repository:** an access token must never ship in the binary, so in-app updates work only
   once the repository is public (or via `HttpSource` on another host). Until then: installer only,
   update check stays as today.
   Verified 2026-12-06: both the Velopack feed under `releases/latest/download/` and
   `api.github.com/repos/rolarocka/LeanGet/releases/latest` answer **404** anonymously while the
   repository is private. The in-app update path is wired and unit-tested but cannot run live until
   the repository is public.
6. **Portable mode:** an installed copy must never honour `portable.flag`; build with `--noPortable`
   and keep our own portable ZIP.
7. **Build machine:** only .NET runtimes 8/9/10 are installed, no SDK; Windows Sandbox is not enabled.
   Both are prerequisites for the spike (owner runs the install and enables the feature).

### Spike prepared (2026-11-29)

`packaging/velopack-spike/` (retired and removed from the tree in RB-30, history in git): own crate
`velospike` (own workspace, never shipped; clippy clean) that
registers the native host in the install/update hooks, removes it before uninstall, and updates from
a local feed. `spike.ps1` builds releases 0.0.1 and 0.0.2 with pack id `LeanGet.Spike` and writes a
network-less `out\spike.wsb`; `CHECKLIST.md` holds the seven pass/kill checks.

Build tools: .NET SDK 8.0.428 per user in `%LOCALAPPDATA%\Microsoft\dotnet` (not on PATH; the
script sets `DOTNET_ROOT`), `vpk` 1.2.161 as a global dotnet tool (the fresh SDK has no NuGet
source; install with `--add-source https://api.nuget.org/v3/index.json`; `vpk` has no `--version`).
Packages built 2026-11-29: `Setup.exe` ≈ 10 MB, full `.nupkg` ≈ 2.9 MB, delta 0.0.1 → 0.0.2 5 KB;
the feed is `releases.win.json` (plus a legacy `RELEASES`).

### Spike result (Windows Sandbox, 2026-11-29): keep Velopack

Driven from the host with `wsb exec` and `sandbox-test.ps1` (phases `install`, `edge`, `update`,
`uninstall`); reports land in the writable mapped `results\` folder.

| # | Check | Result |
|---|---|---|
| 0 | First run with default build | **FAIL → fixed:** `VCRUNTIME140.dll` missing on clean Windows, every hook failed, Setup said "partially successful". Spike now builds with `+crt-static`. Same defect in the released LeanGet exes (RUNBOOK section 10). |
| 1 | Install 0.0.1 | PASS: no UAC, `%LocalAppData%\LeanGet.Spike\{current,packages,Update.exe,LeanGet Spike.exe}`, Start menu `LeanGet Spike.lnk`, uninstall entry `HKCU\…\Uninstall\LeanGet.Spike` → `Update.exe --uninstall`; log `after-install 0.0.1 … Ok`, `first run 0.0.1`. |
| 2 | Native-host keys | PASS: all three keys → `%APPDATA%\LeanGet\leanget-host.json`, `path` = `…\LeanGet.Spike\current\leanget-host.exe`. |
| 3 | Edge loads `current\extension` | PASS (via `--load-extension`, not the "Load unpacked" button): id `dkkgnfiiopeaacamdenhhjpgglpgohfc`, path in `current\`, no disable reasons. |
| 4 | Update 0.0.1 → 0.0.2 | PASS: `update available` → `before-update 0.0.1` → `after-update 0.0.2 … Ok` → `restarted after update 0.0.2`; uninstall entry shows 0.0.2. Restart drops the original args. |
| 5 | After update | PASS: keys and manifest unchanged; Edge kept running during the update (8 processes, not killed); extension still loads from the same path. "Load unpacked" persistence across an update not tested directly (same path, so expected fine). |
| 6 | Uninstall | PASS: hook deleted the three keys and `leanget-host.json`; app folder, uninstall entry and shortcut gone. |
| 7 | Defender / SmartScreen | **UNVERIFIED:** Defender is inactive inside the Sandbox (engine 0.0.0.0) and on the host; files ran from a mapped folder without Mark of the Web, so SmartScreen was not triggered. |

Decision input: no kill criterion hit. Next: product integration (steps 3–7), with `+crt-static`
first, and an AV check of the signed or unsigned Setup on a machine with active Defender.

## Why

The standalone `leanget-<tag>-win64.exe` has neither `leanget-host.exe` nor the `extension` folder,
so Settings → Browser cannot set up the Chrome / Edge / Brave bridge with it. The portable ZIP works
but must be unpacked by hand, has no Start menu entry or uninstaller, leaves the `HKCU` native-host
keys behind when the folder is deleted, and every update is a manual download (the in-app
"Check for updates" only links to the release page).

## Why Velopack first

| | Inno Setup (script removed in RB-28) | Velopack |
|---|---|---|
| Auto-update | no | yes (downloads, applies, restarts; delta packages) |
| Browser bridge on install / cleanup on uninstall | needs new CLI flags called from `[Run]` / `[UninstallRun]` | hooks in our own `main` (Rust crate `velopack`) |
| Install location | `{localappdata}\Programs\LeanGet` | `%LocalAppData%\<AppId>\current\` (stable across updates) |
| Installer UI | wizard (license page, options) | one-click, no options |
| Build tool | `ISCC` (not installed here) | `vpk` CLI (.NET tool, needs the .NET SDK) |
| Portable package | own ZIP | `vpk` can also produce a portable ZIP |

The stable `current\` folder matters: the native-host manifest points to
`current\leanget-host.exe`, and the browser's "Load unpacked" points to `current\extension`; both
survive updates.

## Starting point (verified in the repository)

- Native-host registration is opt-in since 2026-11-30: `leanget.exe --register-native-host`
  registers and exits (`src/main.rs` → `register_native_host` in `src/io/native_host_reg.rs`), the
  Settings buttons register on demand, and a normal launch does not touch `HKCU`. Registration
  writes `%APPDATA%\LeanGet\leanget-host.json` and the
  `HKCU\Software\{Google\Chrome,Microsoft\Edge,BraveSoftware\Brave-Browser}\NativeMessagingHosts\dev.rolarocka.leanget` keys.
- Autostart: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`set_autostart`).
- Update check: `src/core/update.rs` (manual, GitHub `releases/latest`, unauthenticated, so it
  returns 404 while the repository is private).
- User data: `%APPDATA%\LeanGet\` (`config.toml`, `state.toml`), or `<exe_dir>\data\` in portable mode.
- Release builds come from `packaging/release-local.ps1` (remapped paths, binary scan); GitHub
  Actions is blocked until next month.

## Steps (Velopack)

1. **Verify the facts** (timeboxed, read-only) — **done 2026-11-29:** current `velopack` crate version and API (startup
   builder, install/uninstall/update hooks and their time limits), `vpk pack` options for Windows
   (pack id, main exe, icon, signing), GitHub Releases as update source, behaviour with a private
   repository, and the licence. Record versions and links in this file.
2. **Spike in Windows Sandbox** (keep or kill) — **done 2026-11-29; verdict: keep Velopack:** build a minimal LeanGet package with `vpk`, install,
   check the three native-host keys point into `current\`, update 0.1.x → 0.1.x+1, uninstall.
   Kill criteria: hooks cannot do the registry work, updates break the unpacked extension or the
   native host path, or the setup triggers antivirus false positives. Then fall back to Inno Setup.
3. **Startup hook in `main.rs`:** run the Velopack startup handler first, before the single-instance
   IPC claim (`start_early`), so install/update/uninstall invocations never open the UI or the pipe.
   **Done 2026-11-30:** `src/io/velopack_hooks.rs`; `run_startup_hooks()` (with
   `set_auto_apply_on_startup(false)`) is the first statement in `main`.
4. **Hooks:**
   - after install and after update: `register_native_host` with `current\leanget-host.exe`;
   - before uninstall: remove the three native-host keys, `%APPDATA%\LeanGet\leanget-host.json` and
     the `Run` value (new `unregister_native_host` + `set_autostart(false, ..)` in
     `native_host_reg.rs`, unit-tested behind a registry seam). Keep user data by default.
   - Hooks must stay fast and must not show UI.

   **Done 2026-11-30:** `native_host_reg::unregister_native_host` deletes the keys, the manifest and
   the `Run` value best-effort (first error returned) behind the `RegistrationBackend` seam;
   install/update hooks register `DEFAULT_EXTENSION_ID` against the host beside the running exe.
5. **Done 2026-12-01 (code; Windows run pending, RUNBOOK section 17):** `src/core/app_update.rs`
   with an own proxy-aware source on `releases/latest/download/`; Check → Download → Restart to
   update, or apply silently on quit. Original plan: **Updates in the app:** replace the "Check for updates" link flow with Velopack's update manager
   (check → download → "Restart to update"), opt-in as today, proxy-aware if the API allows it. Keep
   `update.rs` semver tests or move them.
6. **Portable vs installed:** registration is opt-in, so a portable copy no longer overwrites the
   installed registration on launch. They still conflict if both are registered (installer or
   Settings button); document that the last registration wins.
7. **Packaging:** extend `release-local.ps1`: after the remapped build and binary scan, run
   `vpk pack` (pinned `vpk` version) with the same binaries, the `extension` folder and the legal
   files (including `THIRD_PARTY_LICENSES.txt`); add `Setup.exe`, the Velopack release files and the
   portable ZIP to the assets and to `SHA256SUMS.txt`. Mirror it in `release.yml` (pinned .NET and
   `vpk`).

   **Done 2026-11-30:** `release-local.ps1` stages the same binaries without `portable.flag`, runs
   `vpk pack -u LeanGet.App -v <version> --runtime win-x64 --noPortable` (pinned `vpk` 1.2.161,
   checked from the tool's file version) and adds `LeanGet.App-win-Setup.exe`, the full `.nupkg`,
   `releases.win.json`, `assets.win.json` and `RELEASES` to the assets and `SHA256SUMS.txt`.
   `release.yml` mirrors it with pinned .NET 8 and `vpk`. Delta packages need the previous
   release's `.nupkg` in the output folder.
8. **Release assets and README:** Setup (recommended) → portable ZIP. **Decided 2026-12-01:** the
   standalone exe is no longer published.
9. **Signing: decided 2026-12-01 — no signing.** The README explains the SmartScreen dialog; a
   possible Microsoft Store listing later would be signed by the Store. Earlier notes: unsigned Setup and exe trigger SmartScreen "unknown publisher".
   Options: Azure Trusted Signing, an OV certificate, or SignPath for open source once the
   repository is public. `vpk` can call the signing tool.
10. **Later:** winget manifest; Chrome Web Store / Edge Add-ons listing (then set
    `CHROME_STORE_EXTENSION_ID` / `EDGE_STORE_EXTENSION_ID` in `native_host_reg.rs` — the
    per-browser store offer keys off those IDs; the old `STORE_PUBLISHED` gate no longer exists).

## Fallback: Inno Setup (removed)

The dead Inno Setup script was deleted in RB-28: Velopack is the only installer path and the
old script had only remained as a version-gate dependency. The CLI hooks it relied on
(`--register-native-host` / `--unregister-native-host`) still exist for other packagers.

## Verification (definition of done)

Run in Windows Sandbox or a clean VM, never on the owner's machine (RUNBOOK traps 1, 2 and 7):

> Status 2026-12-01: fresh install, app start and uninstall of the real package were verified by the
> owner in Windows Sandbox. Chrome on the host loads the unpacked extension from the install folder
> (`%LocalAppData%\LeanGet.App\current\extension`, seen in Chrome's *Secure Preferences*). Still
> open: the update check in the sandbox `update` phase (0.1.4 Setup vs install) and the browser
> handoff through the installed `current\leanget-host.exe`.
>
> 2026-12-16 (RUNBOOK sections 99, 100): the repository is public, the live feed answers 200 and
> its signature verifies against the pinned key. Recorded sandbox runs on fresh Windows 11
> Enterprise LTSC (elevated `WDAGUtilityAccount`):
>
> - 0.1.12: Setup installs (exit 0), the app starts elevated (DirectComposition retry opens the
>   full view), window `LeanGet`, IPC ping `app_version` 0.1.12; feed, `.sig` and delta URLs
>   answer 200 from inside the sandbox (RUNBOOK section 99).
> - 0.1.13: 0.1.12 Setup installs; the 0.1.13 delta is patched with `Update.exe patch`
>   (reconstructed full package 8,260,047 B `cdbdcba6.`, not byte-identical to the published
>   8,058,422 B `40d5d722.`); a `pending_update.toml` with the measured digest/size is staged;
>   the real 0.1.12 app (`close_behavior = "quit"`) quits via `WM_CLOSE` with exit code 0 and
>   applies the package on exit; `leanget.log` shows `velopack: update 0.1.13 applies after exit`,
>   `velopack: after-update 0.1.13` and the bridge line pointing at
>   `...\current\leanget-host.exe`; `sq.version` is 0.1.13; the installed exe/host hashes equal
>   the full nupkg entries; 0.1.13 starts elevated, window `LeanGet`, ping `app_version` 0.1.13
>   (RUNBOOK section 100).
> - Found and fixed on the way: the elevated-start discovery owner check (0.1.12) and the in-app
>   delta digest record (0.1.13).
>
> Still **not recorded**: the Settings -> Updates -> Check -> Download -> Restart to update clicks
> themselves and the separate restart-to-apply path through the UI. The exit-apply path was
> exercised through the real app; its `pending_update.toml` was written with the record the fixed
> `download()` produces (unit-tested) rather than by clicking Download.

- Fresh install: Start menu entry, app starts, native-host keys point into the install folder, the
  extension loads unpacked from there and hands a download to LeanGet.
- Update from the previous version while LeanGet runs in the tray: update applies, settings kept,
  keys and extension path still valid.
- Uninstall: keys, manifest and `Run` value gone; app folder gone; user data kept unless chosen.
- Binary scan clean for every shipped binary; `SHA256SUMS.txt` matches the uploaded assets.
- `cargo clippy`, `cargo test`, extension tests, plus unit tests for the new register/unregister code.

## Open questions for the owner

- Remove settings and history on uninstall, or keep them (default: keep)?
- ~~Keep publishing the standalone exe once the setup exists?~~ Decided 2026-12-01: no.
- ~~Code signing: worth paying for before the repository is public?~~ Decided 2026-12-01: no.
- ~~Auto-update: only notify, or download and install automatically after confirmation?~~
  Decided 2026-12-01: check on click, download on click, install on restart or quit.
- ~~Pack id (install folder `%LocalAppData%\<id>`): `LeanGet.App` or another name (not
  `LeanGet`)?~~ Decided 2026-11-30: `LeanGet.App`.
- Go-ahead to install the .NET 8 SDK and `vpk` (pinned) and to enable Windows Sandbox (needs admin
  and a reboot)?

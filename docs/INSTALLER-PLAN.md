# Plan: Windows installer with browser integration and auto-update

_Status: planned, not started (2026-11-28). Owner decision: build it later, preferably with
**Velopack**; Inno Setup stays the fallback. Until then releases ship the portable ZIP (recommended)
plus the standalone exe._

> Velopack facts below come from prior knowledge and are **not yet verified** against the current
> Velopack documentation and crate. Step 1 verifies them before anything is built.

## Why

The standalone `leanget-<tag>-win64.exe` has neither `leanget-host.exe` nor the `extension` folder,
so Settings → Browser cannot set up the Chrome / Edge / Brave bridge with it. The portable ZIP works
but must be unpacked by hand, has no Start menu entry or uninstaller, leaves the `HKCU` native-host
keys behind when the folder is deleted, and every update is a manual download (the in-app
"Check for updates" only links to the release page).

## Why Velopack first

| | Inno Setup (`packaging/leanget.iss`) | Velopack |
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

- `leanget.exe` registers the native host on **every launch** when `leanget-host.exe` sits next to it
  (`src/main.rs` → `register_native_host` in `src/io/native_host_reg.rs`): it writes
  `%APPDATA%\LeanGet\leanget-host.json` and the
  `HKCU\Software\{Google\Chrome,Microsoft\Edge,BraveSoftware\Brave-Browser}\NativeMessagingHosts\dev.rolarocka.leanget` keys.
- Autostart: `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`set_autostart`).
- Update check: `src/core/update.rs` (manual, GitHub `releases/latest`, unauthenticated, so it
  returns 404 while the repository is private).
- User data: `%APPDATA%\LeanGet\` (`config.toml`, `state.toml`), or `<exe_dir>\data\` in portable mode.
- Release builds come from `packaging/release-local.ps1` (remapped paths, binary scan); GitHub
  Actions is blocked until next month.

## Steps (Velopack)

1. **Verify the facts** (timeboxed, read-only): current `velopack` crate version and API (startup
   builder, install/uninstall/update hooks and their time limits), `vpk pack` options for Windows
   (pack id, main exe, icon, signing), GitHub Releases as update source, behaviour with a private
   repository, and the licence. Record versions and links in this file.
2. **Spike in Windows Sandbox** (keep or kill): build a minimal LeanGet package with `vpk`, install,
   check the three native-host keys point into `current\`, update 0.1.x → 0.1.x+1, uninstall.
   Kill criteria: hooks cannot do the registry work, updates break the unpacked extension or the
   native host path, or the setup triggers antivirus false positives. Then fall back to Inno Setup.
3. **Startup hook in `main.rs`:** run the Velopack startup handler first, before the single-instance
   IPC claim (`start_early`), so install/update/uninstall invocations never open the UI or the pipe.
4. **Hooks:**
   - after install and after update: `register_native_host` with `current\leanget-host.exe`;
   - before uninstall: remove the three native-host keys, `%APPDATA%\LeanGet\leanget-host.json` and
     the `Run` value (new `unregister_native_host` + `set_autostart(false, ..)` in
     `native_host_reg.rs`, unit-tested behind a registry seam). Keep user data by default.
   - Hooks must stay fast and must not show UI.
5. **Updates in the app:** replace the "Check for updates" link flow with Velopack's update manager
   (check → download → "Restart to update"), opt-in as today, proxy-aware if the API allows it. Keep
   `update.rs` semver tests or move them.
6. **Portable vs installed:** both copies re-register the host on launch and overwrite each other.
   Recommendation: a portable copy skips registration when an installed copy exists; document it.
7. **Packaging:** extend `release-local.ps1`: after the remapped build and binary scan, run
   `vpk pack` (pinned `vpk` version) with the same binaries, the `extension` folder and the legal
   files (including `THIRD_PARTY_LICENSES.txt`); add `Setup.exe`, the Velopack release files and the
   portable ZIP to the assets and to `SHA256SUMS.txt`. Mirror it in `release.yml` (pinned .NET and
   `vpk`).
8. **Release assets and README:** Setup (recommended) → portable ZIP → standalone exe (no browser
   bridge). Decide whether the standalone exe keeps being published.
9. **Signing (later, optional):** unsigned Setup and exe trigger SmartScreen "unknown publisher".
   Options: Azure Trusted Signing, an OV certificate, or SignPath for open source once the
   repository is public. `vpk` can call the signing tool.
10. **Later:** winget manifest; Chrome Web Store / Edge Add-ons listing (then `STORE_PUBLISHED` and the
    external-extension registry offer in `native_host_reg.rs` become live).

## Fallback: Inno Setup

If the spike fails, finish `packaging/leanget.iss` instead:

- take binaries from the `release-local.ps1` target dir (`/DBinDir=...`), never plain `target\release`
  (RUNBOOK trap 4); pass `/DMyAppVersion=` from `Cargo.toml`;
- add `THIRD_PARTY_LICENSES.txt`; never install `portable.flag`;
- add CLI flags `--register-host` / `--unregister` and call them from `[Run]` (`runhidden`) and
  `[UninstallRun]`, so silent installs and uninstalls handle the bridge;
- close a running instance (`CloseApplications=yes`, or a named mutex for `AppMutex`, or `[Code]`);
- install Inno Setup 6 (pinned, hash-checked) on the build machine and in the workflow.

## Verification (definition of done)

Run in Windows Sandbox or a clean VM, never on the owner's machine (RUNBOOK traps 1, 2 and 7):

- Fresh install: Start menu entry, app starts, native-host keys point into the install folder, the
  extension loads unpacked from there and hands a download to LeanGet.
- Update from the previous version while LeanGet runs in the tray: update applies, settings kept,
  keys and extension path still valid.
- Uninstall: keys, manifest and `Run` value gone; app folder gone; user data kept unless chosen.
- Binary scan clean for every shipped binary; `SHA256SUMS.txt` matches the uploaded assets.
- `cargo clippy`, `cargo test`, extension tests, plus unit tests for the new register/unregister code.

## Open questions for the owner

- Remove settings and history on uninstall, or keep them (default: keep)?
- Keep publishing the standalone exe once the setup exists?
- Code signing: worth paying for before the repository is public?
- Auto-update: only notify, or download and install automatically after confirmation?

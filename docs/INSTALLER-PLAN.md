# Plan: Windows installer with browser integration

_Status: planned, not started (2026-11-28). Owner decision: build it later; until then releases ship
the portable ZIP (recommended) plus the standalone exe._

## Why

The standalone `leanget-<tag>-win64.exe` has neither `leanget-host.exe` nor the `extension` folder,
so Settings → Browser cannot set up the Chrome / Edge / Brave bridge with it (the app says so in red).
The portable ZIP works but must be unpacked by hand, has no Start menu entry and no uninstaller, and
leaves the `HKCU` native-host keys behind when the folder is deleted. An installer fixes all of that.

## Starting point (verified in the repository)

- `packaging/leanget.iss` exists (Inno Setup 6): per-user install to
  `{localappdata}\Programs\LeanGet`, `PrivilegesRequired=lowest` (no UAC), installs `leanget.exe`,
  `leanget-host.exe`, `extension\*`, `LICENSE`, `PRIVACY.md`, `THIRD_PARTY_NOTICES.md`, `README.md`,
  Start menu icon, optional desktop icon, "Launch LeanGet" at the end.
- `leanget.exe` registers the native host on **every launch** when `leanget-host.exe` sits next to it
  (`src/main.rs` → `register_native_host`): it writes `%APPDATA%\LeanGet\leanget-host.json` and
  the `HKCU\Software\{Google\Chrome,Microsoft\Edge,BraveSoftware\Brave-Browser}\NativeMessagingHosts\dev.rolarocka.leanget`
  keys (`src/io/native_host_reg.rs`).
- Autostart is `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` (`set_autostart`).
- Inno Setup is **not installed** on the build machine; `winget` is not available either.

## Gaps in the current `.iss`

1. Takes binaries from `..\target\release`, i.e. a build **without** `--remap-path-prefix`. It must
   use the output of `packaging/release-local.ps1` (or the same RUSTFLAGS), otherwise the user name
   leaks into the binaries again (RUNBOOK trap 4).
2. `THIRD_PARTY_LICENSES.txt` is not installed (the ZIP ships it; licenses require it).
3. Uninstall leaves the native-host registration, `%APPDATA%\LeanGet\leanget-host.json` and a
   possible `Run` autostart value behind.
4. No handling of a running instance (files in use during upgrade/uninstall).
5. A silent install (`/VERYSILENT`) skips the post-install launch, so the bridge is not registered
   until the first manual start.
6. `MyAppVersion` is maintained by hand (must equal `Cargo.toml`).

## Steps

1. **Tooling:** install Inno Setup 6 (pinned version, checksum checked) on the build machine; note
   the version in the RUNBOOK. Check whether the GitHub `windows-latest` image ships `iscc`; if not,
   install it in the workflow with a pinned, hash-checked download.
2. **Build inputs:** give `leanget.iss` a `/DBinDir=...` define (default `..\target\release`) and call
   it from `release-local.ps1` with the remapped target dir; pass `/DMyAppVersion=<Cargo.toml version>`
   so the version cannot drift.
3. **Files:** add `THIRD_PARTY_LICENSES.txt`; never install `portable.flag`.
4. **Running instance:** Inno's `AppMutex` needs a named mutex, which LeanGet does not create (its
   single-instance gate is the IPC pipe). Either add a small named mutex to `main.rs`, or rely on
   `CloseApplications=yes` (Restart Manager) and test that it really closes the tray process; fall
   back to closing `leanget.exe` in `[Code]` (`PrepareToInstall` / `InitializeUninstall`) with a
   clear message.
5. **Register on install:** add a CLI flag `leanget.exe --register-host` that only runs
   `register_native_host` and exits (no window); call it from `[Run]` with `runhidden waituntilterminated`
   so silent installs work too.
6. **Clean uninstall:** add `leanget.exe --unregister` (removes the three native-host keys, the
   manifest file and the `Run` value) and call it from `[UninstallRun]`; keep user data
   (`config.toml`, `state.toml`, history) unless the user ticks "remove settings" (`[Code]` page).
7. **Extension:** keep the unpacked-extension flow (Load unpacked from `{app}\extension`); the path is
   stable across upgrades, so a browser "Reload" picks up new versions. Settings → Browser already
   finds the folder next to the exe.
8. **Portable vs installed:** both copies re-register the host on launch and overwrite each other.
   Decide: either the installed copy wins and the portable copy stops registering when an installed
   copy exists, or document "use one of them". Recommendation: portable copies skip registration when
   `HKCU\...\Uninstall\{AppId}_is1` exists.
9. **Release:** `release-local.ps1` adds `LeanGet-v<tag>-win64-setup.exe` to the assets and to
   `SHA256SUMS.txt`, and runs the binary scan on the setup's payload as well; `release.yml` does the same.
   README "Install" section: setup (recommended) → ZIP (portable) → exe (no browser bridge).
10. **Signing (later, optional):** unsigned setup and exe trigger SmartScreen "unknown publisher".
    Options: Azure Trusted Signing, an OV code-signing certificate, or SignPath for open source once
    the repository is public. Decide when the repository goes public.
11. **Later:** winget manifest; Chrome Web Store / Edge Add-ons listing (then `STORE_PUBLISHED` and the
    external-extension registry offer in `native_host_reg.rs` become live).

## Verification (definition of done)

Run in Windows Sandbox or a clean VM, never on the owner's machine (RUNBOOK traps 1 and 2):

- Fresh install (interactive and `/VERYSILENT`): Start menu entry, app starts, the three native-host
  keys point to `{app}`'s manifest, extension loads unpacked from `{app}\extension` and hands a
  download to LeanGet.
- Upgrade over a running instance: no "file in use" failure, settings kept, keys still valid.
- Uninstall: keys, manifest and `Run` value gone; `{app}` gone; user data kept unless chosen.
- Binary scan clean for the setup payload; `SHA256SUMS.txt` matches the uploaded assets.
- Unit tests for the new CLI flags (`--register-host`, `--unregister`) against a temp registry path
  or behind a seam, plus `cargo clippy` / `cargo test` / extension tests as usual.

## Open questions for the owner

- Remove settings and history on uninstall by default, or keep them?
- Keep publishing the standalone exe once the setup exists?
- Code signing: worth paying for before the repository is public?

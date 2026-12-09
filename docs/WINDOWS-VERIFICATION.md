# Windows-only verification checklist: update, tray, IPC/DACL

Status: **PARTIALLY VERIFIED on Windows 11 (2026-12-09, commit `9f0549a`).** Sections 4-6 have
observed evidence below and in `docs/RUNBOOK.md` section 28. Sections 0-3 (feed, installer, update)
still need owner decisions, and the GUI-visual items stay UNVERIFIED. Tick an item only with the
observed evidence named next to it.

Use a **Windows Sandbox** (or a disposable VM) with a fresh profile. An installed copy writes to
`%APPDATA%\LeanGet\`; the portable copy writes to `<exe>\data\`. Never run these steps against the
owner's real profile except the final, explicitly requested smoke.

## 0. Preconditions and provenance

- [ ] Build provenance is clear: `git rev-parse HEAD` equals the `# source-commit:` line in
      `SHA256SUMS.txt`, and the tag equals the `Cargo.toml` version (release workflow gate,
      AIO P2-2). Evidence: both lines copied into the run notes.
- [ ] The release assets were never replaced in place: the CI run says "publishing its first and
      only assets", or the release is a fresh version. If assets were replaced, stop - the digest
      provenance claim is broken (P2-2).
- [ ] Update end-to-end needs a **published, non-draft, non-prerelease** release in a public
      repository (the client fetches `releases/latest/download/releases.win.json`; a private repo
      answers 404 by design, a draft is never "latest"). Until the owner makes the repository
      public, use a throwaway test build whose `FEED_BASE`/pinned key point at a local test feed -
      never publish that build.
- [ ] The feed passes `pwsh -File packaging\verify-release-feed.ps1 -AssetsDir <assets>` and was
      signed with the production key (`releases.win.json.sig`, 128 hex chars).

## 1. Install (Velopack)

- [ ] Run `LeanGet.App-win-Setup.exe` (per-user, no elevation). About shows the expected version.
- [ ] `%APPDATA%\LeanGet\leanget.log` contains `velopack: after-install <version>`.
- [ ] `%LOCALAPPDATA%\LeanGet.App\` exists with the app manifest (`sq.version`); Settings shows
      the installed-copy update card (not the portable notice).
- [ ] The browser bridge is registered: `HKCU\Software\Google\Chrome\NativeMessagingHosts\dev.rolarocka.leanget`
      (and Edge/Brave if set up) points at `%APPDATA%\LeanGet\leanget-host.json`, which points at
      the installed `leanget-host.exe`.

## 2. Update check and download

- [ ] Settings -> Updates -> **Check** with the current version: no update offered, no error.
- [ ] Publish (or point at) a **newer** version, check again: the new version and Download button
      appear.
- [ ] Click **Download**: progress reaches 100 %; the UI offers **Restart to update**.
- [ ] `%LOCALAPPDATA%\LeanGet.App\packages\<FileName>.nupkg` exists.
- [ ] `%APPDATA%\LeanGet\pending_update.toml` exists and its `version`, `file_name`, `sha256`
      and `size` equal the matching asset in the signed `releases.win.json`. Evidence: paste both
      records into the run notes.
- [ ] If the feed asset carries no SHA-256 (should not happen; the release gate rejects it),
      `pending_update.toml` is absent and `leanget.log` says the pre-apply re-check is skipped.

## 3. Apply path (the P1-1/P3-10 coverage that unit tests cannot give)

- [ ] **Tamper rejection:** replace the staged `.nupkg` with different bytes (same file name),
      click **Restart to update**. Expect an error containing `failed its integrity check`,
      LeanGet stays open, nothing is applied. Restore the original package.
- [ ] **Missing package:** delete the staged `.nupkg`, click **Restart to update**. Expect
      `could not read downloaded update package`, LeanGet stays open.
- [ ] **Restart to apply (happy path):** with the authentic package staged, click **Restart to
      update**. LeanGet exits, the updater installs, a new process starts at the new version.
      `leanget.log` contains `velopack: after-update <new-version>`; Settings -> About shows the
      new version. Evidence: log line + About version.
- [ ] **Apply on exit:** stage an update again and quit normally from the tray. The update is
      applied without restarting; the next manual launch shows the new version and
      `velopack: after-update <new-version>` was written.
- [ ] No package files accumulate unbounded in `%LOCALAPPDATA%\LeanGet.App\packages\` after a
      successful apply (a stale older `.nupkg` may remain by Velopack design; note what is left).
- [ ] The browser bridge survives the update: the `HKCU` key still points at the manifest, the
      manifest at the installed `leanget-host.exe`, and a browser download is handed off.

## 4. Tray lifecycle and zero-window tray mode

- [ ] Close button -> tray (or the configured behavior): no window remains in Task View; the tray
      icon is visible; `leanget.log` has `tray mode: waiting for a mode change`.
      **Partial PASS 2026-12-09:** `WM_CLOSE` on the Full window left `MainWindowHandle = 0`, process
      alive, log `gpui loop returned (full), mode=Tray` + `tray mode: waiting for a mode change`.
      Task View and the shell icon were not visually inspected.
- [ ] Minimize-to-tray (if enabled): same result.
- [ ] Tray menu **Show LeanGet** restores the full window; **Mini view** opens the compact bar;
      **Quit** records the bounded state-writer shutdown in the log and exits 0.
      **Partial PASS 2026-12-09:** a synthetic tray-icon left-click restored the Full window
      (`MainWindowHandle != 0`, log `full view open`); `WM_CLOSE` on the tray message window exited 0
      with `quit requested` + `exit`. The popup menu itself and Mini View were not opened.
- [ ] Double-click the tray icon restores the window; hovering shows the tooltip; a finished
      download raises the balloon; the taskbar shows progress/flash like a normal app.
- [ ] GPU memory in Task Manager after entering tray mode is clearly lower than with a window open
      (the "0 VRAM" wording is still unmeasured; record the observed numbers, do not force the
      claim).
- [x] `--tray` smoke still logs `tray mode: waiting` and exits 0 (release gate).
      PASS 2026-12-09: portable copy, exit 0, log `tray mode: waiting for a mode change` + `tray mode:
      quit requested`.

## 5. IPC pipe DACL and identity

The pipe name is `%APPDATA%\LeanGet\ipc-pipe` (32 hex GUID) -> `\\.\pipe\LeanGet.IPC.<guid>`.
The server DACL is `D:P(A;;GA;;;<current-user-sid>)(A;;GA;;;SY)(A;;GA;;;BA)`.

- [x] The discovery file is readable only by the current user: `icacls "%APPDATA%\LeanGet\ipc-pipe"`
      lists exactly the current user (plus inherited SYSTEM/Administrators if applicable, note what
      Windows prints).
      PASS 2026-12-09 with an isolated `LOCALAPPDATA`: inherited SYSTEM, Administrators and the
      current user, all full control; no other identity.
- [x] Pipe ACL (needs Sysinternals `accesschk.exe` or an elevated PowerShell that can read the
      pipe): `accesschk.exe -o "\\.\pipe\LeanGet.IPC.<guid>"` grants access to the current user,
      SYSTEM and Administrators only. A second local standard user gets no read/write access.
      PASS 2026-12-09 for the first clause via `Get-Acl` on the live pipe (same three identities);
      `accesschk.exe` is not installed here. A second local user was not available.
- [ ] Start a browser download while LeanGet is closed: `leanget-host.exe` auto-launches
      `leanget.exe` and the download appears; the host's SID + image-path check passes (no error in
      `leanget.log`).
- [ ] Point a fake host/binary at the pipe from another user account: connection is refused (the
      DACL and the server image-path check). Evidence: the refusal, not the exploit.
- [ ] Delete `leanget.exe` while it runs? Not required; note only if the run exposes a new trap.

## 6. Startup artifact sweep (Wave 1, re-check on Windows)

- [x] In the configured download folder, create `<name>.leanget.claim` and
      `<name>.tmp.1234.1`, set both timestamps older than one hour, start the single-instance
      primary: both are removed.
      PASS 2026-12-09 with an isolated portable copy and a two-hour-old modification time.
- [x] Create fresh versions of the same names and restart: both survive (recent files and ordinary
      user files are never touched).
      PASS 2026-12-09: fresh versions survived, as did a stale `keep.tmp.abcd.1` (non-numeric).
- [ ] Confirm a crash-left `.leanget.claim` from a real finalization crash is removed (see P3-4).

## 7. Record the result

- [ ] Copy the relevant (redacted) `leanget.log` lines, the `SHA256SUMS.txt` provenance header and
      the observed versions into `docs/RUNBOOK.md` section 27 or the current handoff.
- [x] Mark each item PASS/FAIL with the build commit and date. Anything not run stays UNVERIFIED;
      do not infer a PASS from a unit test or from this Linux build.
      Recorded 2026-12-09 for commit `9f0549a` in `docs/RUNBOOK.md` section 28 and below. The
      redacted log lines and observed versions are in section 8; the `SHA256SUMS.txt` provenance
      header was not available (no release assets in this run).

## 8. Run notes - Windows 11 host, 2026-12-09, commit `9f0549a`

- **Isolation:** all non-smoke runs used a portable copy with `portable.flag` and `LOCALAPPDATA`,
  `APPDATA` and `USERPROFILE` redirected to a throwaway folder under `%TEMP%\opencode\`; the
  `download_dir` in that copy's `config.toml` pointed at a second throwaway folder. The installed
  copy, the real profile, HKCU registration, tags and releases were not touched. The GUI-less sweep
  and IPC runs ended with a forced stop after the observation; the tray walk used the app's own
  Quit path and exited 0.
- **Repo gates:** `cargo clippy --all-targets -- -D warnings` exit 0 (0 own warnings; one cargo
  future-incompat note for `proc-macro-error2 v2.0.1`), `cargo test` 399/4/10/1/9/0 tests across
  lib/main/host/`crash_resume`/`remote_zip_ranges`/doc-tests with 0 failures, five
  `node extension/*.test.js` suites exit 0, trailing-whitespace scan clean, `git diff --check`
  clean, `cargo build --release` exit 0.
- **Smokes:** portable Full and Tray each exited 0; `leanget.log` showed `full view open`,
  `tray mode: waiting for a mode change`, `tray mode: quit requested`.
- **Sweep:** seeded `<old>.leanget.claim` and `<old>.tmp.1234.1` with a two-hour-old modification
  time were gone after a non-smoke primary started; fresh `*.leanget.claim` / `*.tmp.<pid>.<seq>`
  and a stale `keep.tmp.abcd.1` remained.
- **IPC:** the published discovery file and the live pipe each granted access only to the current
  user, SYSTEM and Administrators (inherited). A direct newline-framed `{"cmd":"ping","v":1}` and a
  Native Messaging round trip through `leanget-host.exe` (4-byte LE framed stdin/stdout) both
  returned `{"ok":true,"error":null,"protocol":1,"app_version":"0.1.7"}`.
- **Tray:** `WM_CLOSE` on the Full window -> `MainWindowHandle = 0` and `tray mode: waiting for a
  mode change`; synthetic tray-icon left-click -> Full window again (`full view open`); `WM_CLOSE`
  on the hidden tray message window -> `quit requested` + `exit`, process exit 0.
- **Still UNVERIFIED:** release provenance and signed feed, install, update check/download/apply,
  auto-launch from a closed app, cross-user pipe refusal, tray popup-menu visuals, Mini View from
  the tray, tooltip/balloon/taskbar visuals, a real crash-left claim and the M2 GPU-memory number.

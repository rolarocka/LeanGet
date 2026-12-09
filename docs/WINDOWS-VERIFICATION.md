# Windows-only verification checklist: update, tray, IPC/DACL

Status: **UNVERIFIED.** Every item below needs a real Windows 11 host (or Windows Sandbox); the
2026-12-09 Wave 2 session ran on Linux/aarch64 and could only build the tests. Tick an item only
with the observed evidence named next to it, and record the run in `docs/RUNBOOK.md`.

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
- [ ] Minimize-to-tray (if enabled): same result.
- [ ] Tray menu **Show LeanGet** restores the full window; **Mini view** opens the compact bar;
      **Quit** records the bounded state-writer shutdown in the log and exits 0.
- [ ] Double-click the tray icon restores the window; hovering shows the tooltip; a finished
      download raises the balloon; the taskbar shows progress/flash like a normal app.
- [ ] GPU memory in Task Manager after entering tray mode is clearly lower than with a window open
      (the "0 VRAM" wording is still unmeasured; record the observed numbers, do not force the
      claim).
- [ ] `--tray` smoke still logs `tray mode: waiting` and exits 0 (release gate).

## 5. IPC pipe DACL and identity

The pipe name is `%APPDATA%\LeanGet\ipc-pipe` (32 hex GUID) -> `\\.\pipe\LeanGet.IPC.<guid>`.
The server DACL is `D:P(A;;GA;;;<current-user-sid>)(A;;GA;;;SY)(A;;GA;;;BA)`.

- [ ] The discovery file is readable only by the current user: `icacls "%APPDATA%\LeanGet\ipc-pipe"`
      lists exactly the current user (plus inherited SYSTEM/Administrators if applicable, note what
      Windows prints).
- [ ] Pipe ACL (needs Sysinternals `accesschk.exe` or an elevated PowerShell that can read the
      pipe): `accesschk.exe -o "\\.\pipe\LeanGet.IPC.<guid>"` grants access to the current user,
      SYSTEM and Administrators only. A second local standard user gets no read/write access.
- [ ] Start a browser download while LeanGet is closed: `leanget-host.exe` auto-launches
      `leanget.exe` and the download appears; the host's SID + image-path check passes (no error in
      `leanget.log`).
- [ ] Point a fake host/binary at the pipe from another user account: connection is refused (the
      DACL and the server image-path check). Evidence: the refusal, not the exploit.
- [ ] Delete `leanget.exe` while it runs? Not required; note only if the run exposes a new trap.

## 6. Startup artifact sweep (Wave 1, re-check on Windows)

- [ ] In the configured download folder, create `<name>.leanget.claim` and
      `<name>.tmp.1234.1`, set both timestamps older than one hour, start the single-instance
      primary: both are removed.
- [ ] Create fresh versions of the same names and restart: both survive (recent files and ordinary
      user files are never touched).
- [ ] Confirm a crash-left `.leanget.claim` from a real finalization crash is removed (see P3-4).

## 7. Record the result

- [ ] Copy the relevant (redacted) `leanget.log` lines, the `SHA256SUMS.txt` provenance header and
      the observed versions into `docs/RUNBOOK.md` section 27 or the current handoff.
- [ ] Mark each item PASS/FAIL with the build commit and date. Anything not run stays UNVERIFIED;
      do not infer a PASS from a unit test or from this Linux build.

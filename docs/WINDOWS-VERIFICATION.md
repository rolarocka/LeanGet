# Windows-only verification checklist: update, tray, IPC/DACL

Status: **PARTIALLY VERIFIED on Windows 11 (updated 2027-01-02; covers `9f0549a` host checks, `v0.1.12`/`v0.1.13` Windows Sandbox runs, `v0.1.14` release provenance, `87a96cf` CI/smoke gates, `v1.2.1` PC gates in section 13, and automated hardening coverage on `fix/hardening-review-findings` in section 14; `v1.2.2` published at `8b0da47`).**
Sections 0, 1 (most), 3 (apply-on-exit), 5 (ACL/DACL) and 6 (seeded sweep) have observed evidence
below and in `docs/history/2026.md` (sections 28, 99, 100, 102). The Settings -> Updates click path
(section 2, newer-version check -> Download -> Restart-to-update offer) is owner-confirmed
2026-12-23 (`docs/RUNBOOK.md` section 1) and is ticked in section 2 below. Tamper/missing/
restart-to-apply UI checks (section 3), GUI-visual tray items (section 4), closed-app auto-launch /
second-user IPC refusal (section 5), and a real finalization-crash sweep (section 6) remain
**UNVERIFIED**. Tick an item only with the observed evidence named next to it.

Use a **Windows Sandbox** (or a disposable VM) with a fresh profile. An installed copy writes to
`%APPDATA%\LeanGet\`; the portable copy writes to `<exe>\data\`. Never run these steps against the
owner's real profile except the final, explicitly requested smoke.

## 0. Preconditions and provenance

- [x] Build provenance is clear: `git rev-parse HEAD` equals the `# source-commit:` line in
      `SHA256SUMS.txt`, and the tag equals the `Cargo.toml` version (release workflow gate,
      AIO P2-2).
      PASS 2026-12-18 (`v0.1.14`, annotated tag `v0.1.14` -> `c5bbb08`, GitHub Actions run
      `50190838425`, `docs/history/2026.md` section 102).
- [x] The release assets were never replaced in place: the CI run says "publishing its first and
      only assets", or the release is a fresh version. If assets were replaced, stop - the digest
      provenance claim is broken (P2-2).
      PASS 2026-12-18 (`v0.1.14` run `50190838425` published first and only assets; immutability
      refusal also verified on `v0.1.11`–`v0.1.13` runs `49671465669`, `49744327808`, `49749455082`).
- [x] Update end-to-end needs a **published, non-draft, non-prerelease** release in a public
      repository (the client fetches `releases/latest/download/releases.win.json`; a private repo
      answers 404 by design, a draft is never "latest").
      PASS 2026-12-18 (repository public; `v0.1.14` is published as *Latest*; anonymous feed
      answers 302 and `api.github.com/repos/rolarocka/LeanGet/releases/latest` answers 200;
      `docs/history/2026.md` section 102).
- [x] The feed passes `pwsh -File packaging\verify-release-feed.ps1 -AssetsDir <assets>` and was
      signed with the production key (`releases.win.json.sig`, 128 hex chars).
      PASS 2026-12-18 (`v0.1.14` run `50190838425`; signature also re-verified against the pinned
      public key on `v0.1.12`/`v0.1.13`, sections 99–100).

## 1. Install (Velopack)

- [ ] Run `LeanGet.App-win-Setup.exe` (per-user, no elevation). About shows the expected version.
      **Partial PASS 2026-12-16:** Windows Sandbox (`WDAGUtilityAccount`, elevated) ran `0.1.12`
      and `0.1.13` Setup (`--silent`, exit 0), `sq.version` matched, the app started via the
      DirectComposition fallback (`full view open`), and IPC ping returned `app_version`
      (`0.1.12`/`0.1.13`; sections 99–100). Non-elevated install and visual inspection of Settings ->
      About remain UNVERIFIED.
- [x] `%APPDATA%\LeanGet\leanget.log` contains `velopack: after-install <version>`.
      PASS (host Setup install `0.1.4` logged `velopack: after-install 0.1.4`, `docs/RUNBOOK.md`
      trap 8; Sandbox delta applies logged `velopack: after-update 0.1.12` / `0.1.13`, sections
      99–100).
- [ ] `%LOCALAPPDATA%\LeanGet.App\` exists with the app manifest (`sq.version`); Settings shows
      the installed-copy update card (not the portable notice).
      **Partial PASS 2026-12-16:** `%LOCALAPPDATA%\LeanGet.App\` and `sq.version` verified in
      Windows Sandbox for `0.1.12` and `0.1.13` (sections 99–100). The Settings installed-copy
      update card was not visually inspected.
- [x] The browser bridge is registered: `HKCU\Software\Google\Chrome\NativeMessagingHosts\dev.rolarocka.leanget`
      (and Edge/Brave if set up) points at `%APPDATA%\LeanGet\leanget-host.json`, which points at
      the installed `leanget-host.exe`.
      PASS (verified in host registry + manifest in `docs/RUNBOOK.md` trap 8, and `velopack: bridge
      -> ...\current\leanget-host.exe` logged after Sandbox updates `0.1.12`/`0.1.13`, sections
      99–100).

## 2. Update check and download

- [ ] Settings -> Updates -> **Check** with the current version: no update offered, no error.
- [x] Publish (or point at) a **newer** version, check again: the new version and Download button
      appear.
      PASS 2026-12-23 (owner-confirmed 0.5.2 -> 0.5.3 delta update via the Settings -> Updates click path; `docs/RUNBOOK.md` section 1).
- [x] Click **Download**: progress reaches 100 %; the UI offers **Restart to update**.
      PASS 2026-12-23 (owner-confirmed in-app delta update 0.5.2 -> 0.5.3 reached the Restart-to-update offer; `docs/RUNBOOK.md` section 1).
- [ ] `%LOCALAPPDATA%\LeanGet.App\packages\<FileName>.nupkg` exists.
- [ ] `%APPDATA%\LeanGet\pending_update.toml` exists and its `version`, `file_name`, `sha256`
      and `size` match the staged package (feed full-asset digest on a full download, or the
      measured SHA-256/size of the delta-reconstructed package since `0.1.13`, section 100).
      Evidence: paste both records into the run notes.
- [ ] If the feed asset carries no SHA-256 (should not happen; the release gate rejects it),
      download is refused before staging and `pending_update.toml` is absent.

## 3. Apply path (the P1-1/P3-10 coverage that unit tests cannot give)

- [ ] **Tamper rejection:** replace the staged `.nupkg` with different bytes (same file name),
      click **Restart to update**. Expect an error containing `failed its integrity check`,
      LeanGet stays open, nothing is applied (unit-tested in `app_update.rs`; live click path
      UNVERIFIED). Restore the original package.
- [ ] **Missing package:** delete the staged `.nupkg`, click **Restart to update**. Expect
      `could not read downloaded update package`, LeanGet stays open (unit-tested; live click path
      UNVERIFIED).
- [ ] **Restart to apply (happy path):** with the authentic package staged, click **Restart to
      update**. LeanGet exits, the updater installs, a new process starts at the new version.
      `leanget.log` contains `velopack: after-update <new-version>`; Settings -> About shows the
      new version. Evidence: log line + About version.
- [x] **Apply on exit:** stage an update and quit normally. The update is applied without
      restarting; the next launch shows the new version and `velopack: after-update <new-version>`
      was written.
      PASS 2026-12-16 in Windows Sandbox (`0.1.12` -> `0.1.13` delta patched via `Update.exe patch`,
      `pending_update.toml` written with measured SHA-256/size, `WM_CLOSE` triggered `velopack:
      update 0.1.13 applies after exit`, `velopack: after-update 0.1.13`, `sq.version` = `0.1.13`,
      installed `leanget.exe`/`leanget-host.exe` matched full nupkg hashes, IPC ping answered
      `0.1.13`; `docs/history/2026.md` section 100).
- [ ] No package files accumulate unbounded in `%LOCALAPPDATA%\LeanGet.App\packages\` after a
      successful apply (a stale older `.nupkg` may remain by Velopack design; note what is left).
- [ ] The browser bridge survives the update: the `HKCU` key still points at the manifest, the
      manifest at the installed `leanget-host.exe`, and a browser download is handed off.
      **Partial PASS 2026-12-16:** Sandbox `0.1.12`/`0.1.13` logged `velopack: bridge ->
      ...\current\leanget-host.exe` (sections 99–100); a live browser download hand-off right after
      update remains UNVERIFIED.

## 4. Tray lifecycle and windowless tray mode

- [ ] Close button -> tray (when `close_behavior = "tray"` is enabled; fresh installs default to
      `quit` since `0.1.14`): no window remains in Task View; the tray icon is visible;
      `leanget.log` has `tray mode: waiting for a mode change`.
      **Partial PASS 2026-12-09:** `WM_CLOSE` on the Full window left `MainWindowHandle = 0`,
      process alive, log `tray mode: waiting for a mode change`. Task View and the shell icon were
      not visually inspected.
- [ ] Minimize-to-tray (if enabled): same result.
- [ ] Tray menu **Show LeanGet** restores the full window; **Mini view** opens the compact bar;
      **Quit** records the bounded state-writer shutdown in the log and exits 0.
      **Partial PASS 2026-12-09:** a synthetic tray-icon left-click restored the Full window
      (`MainWindowHandle != 0`, log `full view open`); `WM_CLOSE` on the tray message window exited
      0 with `quit requested` + `exit`. The popup menu itself and Mini View were not opened.
- [ ] Double-click the tray icon restores the window; hovering shows the tooltip; a finished
      download raises the balloon; the taskbar shows progress/flash like a normal app.
- [ ] Record GPU memory in Task Manager after entering tray mode (note: single-application tray
      mode since `0.1.11` keeps the GPUI/DirectX platform resident to avoid the reopen leak, so
      there is no "0 VRAM" claim; observe that memory plateaus across reopen cycles).
- [x] `--tray` smoke still logs `tray mode: waiting` and exits 0 (release gate).
      PASS 2026-12-09 (`9f0549a`) and re-verified 2026-12-19 (`424043c`): portable copy, exit 0,
      log `tray mode: waiting for a mode change` + `gpui loop returned, mode=Quit` + `exit`.

## 5. IPC pipe DACL and identity

The pipe discovery file is `%LOCALAPPDATA%\LeanGet\ipc-pipe` (32 hex GUID) ->
`\\.\pipe\LeanGet.IPC.<guid>`.
The server DACL is `D:P(A;;GA;;;<current-user-sid>)(A;;GA;;;SY)(A;;GA;;;BA)`.
Elevated tokens own new files as `BUILTIN\Administrators` (token owner SID), which the owner check
accepts alongside the token user SID since `0.1.12` (`docs/history/2026.md` section 99).

- [x] The discovery file is readable only by the current user:
      `icacls "%LOCALAPPDATA%\LeanGet\ipc-pipe"` lists only the current user, SYSTEM and
      Administrators (no other identity).
      PASS 2026-12-09 with an isolated `LOCALAPPDATA` (`9f0549a`), and elevated owner handling
      verified 2026-12-16 in Windows Sandbox (`0.1.12`/`0.1.13`, section 99) and CI runners.
- [x] Pipe ACL (needs Sysinternals `accesschk.exe` or an elevated PowerShell that can read the
      pipe): `accesschk.exe -o "\\.\pipe\LeanGet.IPC.<guid>"` grants access to the current user,
      SYSTEM and Administrators only. A second local standard user gets no read/write access.
      PASS 2026-12-09 for the ACL clause via `Get-Acl` on the live pipe (same three identities);
      second-local-user refusal remains UNVERIFIED.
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

- [x] Copy the relevant (redacted) `leanget.log` lines, the `SHA256SUMS.txt` provenance header and
      the observed versions into the runbook / history log.
      Recorded in `docs/history/2026.md` sections 28 (`9f0549a`), 99 (`0.1.12`), 100 (`0.1.13`),
      and 102 (`0.1.14`, `SHA256SUMS.txt` provenance + Actions run `50190838425`).
- [x] Mark each item PASS/FAIL with the build commit and date. Anything not run stays UNVERIFIED;
      do not infer a PASS from a unit test or from a non-Windows build.

## 8. Run notes - Windows 11 host, 2026-12-09, commit `9f0549a`

- **Isolation:** all non-smoke runs used a portable copy with `portable.flag` and `LOCALAPPDATA`,
  `APPDATA` and `USERPROFILE` redirected to a throwaway folder under `%TEMP%`; the
  `download_dir` in that copy's `config.toml` pointed at a second throwaway folder. The installed
  copy, the real profile, HKCU registration, tags and releases were not touched. The GUI-less sweep
  and IPC runs ended with a forced stop after the observation; the tray walk used the app's own
  Quit path and exited 0.
- **Repo gates:** `cargo clippy --all-targets -- -D warnings` exit 0, `cargo test` 399/4/10/1/9/0
  tests across lib/main/host/`crash_resume`/`remote_zip_ranges`/doc-tests with 0 failures, five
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

## 9. Run notes - Sandbox, releases `v0.1.12`–`v0.1.14`, and post-release gates (2026-12-16 to 2026-12-19)

- **Windows Sandbox (`v0.1.12`/`v0.1.13`, 2026-12-16, `docs/history/2026.md` §§99–100):** fresh
  Windows 11 Enterprise LTSC (`WDAGUtilityAccount`, elevated). Verified silent Setup install,
  `sq.version`, DirectComposition fallback (`0x8007000E` -> `full view open`), IPC ping, anonymous
  feed + delta HTTP 200 reachability, `Update.exe patch` delta reconstruction (`0.1.12` -> `0.1.13`),
  `apply_pending_on_exit` via `WM_CLOSE` (`velopack: update 0.1.13 applies after exit` ->
  `velopack: after-update 0.1.13` -> `velopack: bridge -> ...\current\leanget-host.exe`), and
  relaunch at `0.1.13` answering IPC ping.
- **Release `v0.1.14` (2026-12-18, `c5bbb08`, Actions run `50190838425`, §102):** public repo,
  first-and-only assets published with `SHA256SUMS.txt` source-commit provenance and Ed25519
  `releases.win.json.sig`; anonymous feed (302) and latest-release API (200) verified; Winget
  `rolarocka.LeanGet` `0.1.14` submitted (`microsoft/winget-pkgs` PR #510225, automated validation
  passed, awaiting moderator review).
- **Post-release gates (2026-12-19, `424043c` / `87a96cf`):** local `scripts/verify.ps1` 13/13 PASS,
  portable `--tray` smoke exit 0 (`tray mode: waiting for a mode change`), CRT-static check clean
  (`leanget.exe` + `leanget-host.exe`), `cargo audit` 0 vulnerabilities / 0 yanked, GitHub Actions
  `CI` run `50469595721` PASS (3m 37s, 0 annotations).
- **Still UNVERIFIED:** non-elevated Setup install & Settings -> About/Updates visual cards,
  live tamper /
  missing-package / `packages\` accumulation checks, live browser download hand-off after update
  and from a closed app (auto-launch), second-local-user pipe refusal, tray popup-menu / Mini View /
  tooltip / balloon / taskbar visuals, Task Manager GPU memory in tray mode, and a real
  finalization-crash `.leanget.claim` sweep.

## 10. Run notes - merged-tree PC gates, integration branch (2026-12-27)

- **Merge:** `origin/main` (0.5.4, `1014142`) merged into `rolarocka/leanget-integration-r10`; local merge commit `6c28ef6` on the owner Windows PC (Windows 11 IoT Enterprise LTSC, i7-12650H). No push, no merge to `main`, no tag (owner-gated).
- **Gates:** `.\scripts\verify.ps1` PASS 19/19 (fmt, clippy -D warnings, cargo test 728 lib + integration suites, 11 Node suites, whitespace, public-hygiene, release build, smoke, crt-static) in 199.9s on the merged tree. The ci.yml Node pin (9 extension + 2 packaging) matches verify.ps1, and the release.yml hero/lock asserts pass locally (Cargo.toml 0.5.4, CHANGELOG `## [0.5.4]`, website `heroMeta` v0.5.4, Velopack pin 1.2.161 in Cargo.toml/release.yml/release-local.ps1). CI/release `workflow_dispatch` dry-runs remain BLOCKED awaiting push approval.
- **Ignored harnesses (release, this machine):** hash/extract 4x256KiB 219us/3.00ms, 16x1MiB 307us/12.96ms; publish snapshot 100 rows 2.2us, 5000 rows 52.0us, 10000 rows 120.9us; state load 10k plaintext 163ms, sealed-distinct (DPAPI per blob) 1.304s, construct 13.0ms; batch intake single-add empty 51us/add, 10000-paused single-add 2.77ms/add; state persist 1000 rows avg 19.2ms; attempt-header setup x100k legacy 242ms / factored 165ms / cached 350us; row-index 5k clone 9.9us.
- **Live/visual items:** no new live ticks from this run except the section-2 click-path ticks above (owner-confirmed 2026-12-23). Remaining manual section-4 checks (elevated DACL, live junction plants, tray spoof/rapid clicks, FUS two-session, Velopack delta fixture) and the unchecked items above stay UNVERIFIED until observed in an isolated Sandbox/VM or redirected-profile portable copy.

## 11. Run notes - live-check readiness, no live ticks (2026-12-27)

- **Sandbox availability:** `C:\Windows\System32\WindowsSandbox.exe` exists on this PC; querying the DisposableClientVM feature state requires elevation, and this session is the real `Admin` profile (Console), not `WDAGUtilityAccount`. The isolated portable-copy live checks attempted earlier this day (`pc-check.ps1`) were aborted by a server restart with no usable observations (0 matching processes verified afterwards).
- **Guard script:** `scripts/pc-live-check.ps1` (disposable-context refusal + section-4 checklist with evidence file) was run here only to verify the guard: it exits 9 with REFUSED on the real profile and writes nothing. Inside Sandbox it plants a junction probe in scratch space and records operator-attested items as ATTESTED lines, never script-fabricated PASS.
- **Still UNVERIFIED (no new ticks):** every unchecked item above, including section 4 (elevated DACL/wrong-template refusal, live junction plants, tray spoof/rapid clicks, Mini View), the FUS two-session check, and the Velopack delta fixture (tamper quarantine, nuspec mismatch rejection, clean delta apply). Run `scripts/pc-live-check.ps1` inside Windows Sandbox or a disposable VM and tick only from its recorded evidence.

## 12. Browser profile matrix - manual operator checklist (added 2026-12-31, UNVERIFIED)

Headless CI smoke tests (`extension/browser-e2e.js`, Chrome for Testing + Edge) and the Node
suites do not verify interactive installation in a real user profile, Brave, permission
revocation, or cookie scope. Run this per browser (Chrome, Edge, Brave) in a fresh profile,
preferably in Windows Sandbox/VM. Test files: one download above and one below the 1 MB
threshold from a local HTTP server with header logging, so Cookie/Referer are visible in the
server log. Record browser + version, extension version, app version, and PASS/FAIL per step
with a `leanget.log` excerpt; never carry a PASS over from unit tests.

- [ ] **Install:** LeanGet Settings -> Browser -> "Set up in ..." -> Developer Mode on, load
      `extension/` unpacked. Expect the pinned extension ID, popup shows the connected app
      version (ping), no error on the extensions page. Restart the browser: extension still
      active, popup ping still OK.
- [ ] **Intercept:** click a >1 MB download: it appears in LeanGet, the browser download
      disappears, the badge counts up. <1 MB stays in the browser. Popup "Enabled" off and
      per-site pause each keep the download in the browser, with the deny reason in the popup.
- [ ] **Alt+Click (post-fix):** Alt+click a >1 MB same-origin link: the browser downloads it,
      nothing arrives in LeanGet. Immediately click the same URL normally: LeanGet takes it
      (one-shot consume). Alt+click, wait >3 s, click normally: LeanGet takes it (expiry).
      Repeat cross-origin, on a `Referrer-Policy: no-referrer` page, and after >30 s browser
      idle (service worker asleep).
- [ ] **Context menu / Batch Grabber:** "Download with LeanGet" on a small link arrives in
      LeanGet; Grab Links selection arrives completely with the correct count.
- [ ] **Native Messaging:** quit LeanGet completely, trigger a download: the app auto-launches
      and the download appears. In Sandbox, rename the host manifest: the browser download is
      not lost (it continues), badge shows ERR; restore the manifest and repeat successfully.
- [ ] **Cookies/Referrer:** set Secure + SameSite=Strict cookies on the test server. Same-site
      download: server log shows Cookie + Referer. Cross-site linked file: Strict cookie
      absent. HTTPS->HTTP downgrade: Secure cookie absent. Incognito window (extension allowed
      there) with its own cookie: only the incognito cookie is sent, never the normal one.
- [ ] **Permission revocation:** set site access to "On click" / revoke it for the test host,
      reload: the >1 MB download stays in the browser, nothing hangs paused; note popup site
      row behavior. Re-allow: intercept works again. Disable/enable the extension: no orphaned
      paused downloads remain.

## 13. Run notes - `v1.2.1` PC gates (2027-01-01, redacted)

Recorded against published `v1.2.1` (tag `v1.2.1` -> `926ef94`, `main` at `fd4334c`). No tags,
releases, or CI runs were triggered.

- **Gate #1 (`1.2.0` -> `1.2.1` update, happy path) - PASS:**
  - `sq.version` is `1.2.1`; `leanget.log` recorded `velopack: after-update 1.2.1` and
    `velopack: bridge -> %LOCALAPPDATA%\LeanGet.App\current\leanget-host.exe`.
  - All three `HKCU\...\NativeMessagingHosts\dev.rolarocka.leanget` keys (Chrome, Edge, Brave)
    and `%APPDATA%\LeanGet\leanget-host.json` remain pointed at the installed
    `leanget-host.exe`; live Native Messaging `ping` returned `{"ok":true,"error":null,"protocol":1,"app_version":"1.2.1"}`.
  - Programmatic 64-character SHA-256 comparison matched both installed binaries against the
    published `v1.2.1` portable release (`leanget.exe` and `leanget-host.exe` both `MATCH=True`).
  - `packages\` holds only `LeanGet.App-1.2.1-full.nupkg` (plus Velopack metadata); no unbounded
    accumulation.
  - Notes / **UNVERIFIED:** delta vs. full fallback was not distinguishable from the logs;
    `pending_update.toml` remaining on `1.2.1` after a successful apply is expected current
    behavior (`src/core/app_update.rs` removes/quarantines it only on failure, mismatch, or
    corruption). Missing-package and tamper-rejection checks remain **UNVERIFIED** (Windows
    Sandbox).
- **Gate #2 - Chrome (`159.0.8154.113`, extension `1.2.1`, app `1.2.1`) - PASS (with manual items noted):**
  - *Log/file/registry-evidenced:* pinned extension ID `dkkgnfiiopeaacamdenhhjpgglpgohfc` active
    solely from `%LOCALAPPDATA%\LeanGet.App\current\extension` (duplicate unpacked repo copy
    disabled); >1 MB / <1 MB intercept, Batch Grabber outputs, and NTFS `:Zone.Identifier`
    (`ZoneId=3`) verified; auto-launch after full exit (`exit` -> `start v1.2.1` -> `tray mode`);
    `SameSite=Strict` cookie scoped to `[A]` `127.0.0.1` and omitted on `[B]` `localhost`;
    `/no-referrer` download request recorded `Referer=(none)`; incognito requests on `[A]`
    recorded `Cookie=(none)` (no cookie leak).
  - *Manually confirmed by operator:* `Alt+Click` sub-cases (one-shot consume, >3 s expiry,
    cross-origin, `no-referrer`, >30 s service-worker idle), context menu ("Download with
    LeanGet"), and permission revocation ("On click" + re-allow, disable/enable).
- **Gate #2 - still UNVERIFIED:** Edge (`159.0.4402.78`, deferred), Brave (not installed),
  host-manifest rename (Windows Sandbox only), and `HTTPS->HTTP` downgrade with a `Secure` cookie
  (local test server was HTTP-only).
- **Gate #3 (isolated portable `v1.2.1`, temp `download_dir`) - partial PASS:**
  - Locked target file (`0` B) -> **PASS**: deduplicated to `locked-test (1).bin` with exact
    SHA-256; locked `.leanget.meta` (`os error 32`) was cleanly logged and retained.
  - Separate `.part` lock sub-case, disk-full (NTFS), and exFAT MOTW (VHDX) remain **UNVERIFIED**.

## 14. Automated hardening coverage (`fix/hardening-review-findings`, 2027-01-02)

Deterministic unit/integration tests added on `fix/hardening-review-findings` (base `v1.2.2` `8b0da47`)
cover the following failure paths inside `cargo test`; they do **not** replace the manual
PC/Windows Sandbox gates checked above:

- **Fault injection (`16661a3`, `#[cfg(test)]` `FileObjectIdentity`-scoped seams):**
  short writes, `WriteZero`, `ERROR_DISK_FULL` (`112`) on multi-segment ranged and single-stream
  writes, periodic and final `sync_data` failures, and `ERROR_DISK_FULL` final-rename failure
  (claim-marker cleanup, `.part`/`.meta` retained, no target published).
- **Windows NTFS/reparse/lock race tests (`9f22177`):**
  dir-symlink swap before `finalize_on_disk`, mid-ranged directory swap (no `.leanget.meta` written
  into replacement directory), symlinked `.part` refusal, exclusively locked `.part`
  (`share_mode(0)`) without abort, and Remote-ZIP reparse-point root and subdirectory refusal on
  Windows.
- **Deterministic parser fuzzing (Slice 4, `LEANGET_FUZZ_ITERS`):**
  mutated corpora for `Content-Range`, `ETag`/validators, `Retry-After`, `PartMeta` JSON loader
  and segment partitions, ZIP64 extra-field central-directory entries, and `decompress_entry`
  (`stored`/`deflate`).
- **Still UNVERIFIED (manual PC / Windows Sandbox):**
  Edge and Brave interactive profiles, second-user Named Pipe refusal, host-manifest rename,
  `HTTPS->HTTP` `Secure`-cookie downgrade, Velopack tamper/missing-package rollback, real NTFS
  volume-full testing, exFAT VHDX MOTW, and live DNS-rebinding on the exact release commit.

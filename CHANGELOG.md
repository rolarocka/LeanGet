# Changelog

All notable changes to **LeanGet** are documented in this file.

## [Unreleased]

### Changed
- **Release provenance and asset immutability (AIO P2-2, CI preparation, `.github/workflows/release.yml`):** the release job refuses to run for a tag whose release already has assets, fails when the checked-out commit is not the tag commit, writes `# LeanGet <tag>` / `# source-commit:` / `# workflow-run:` lines into `SHA256SUMS.txt` (GNU `sha256sum -c` ignores them), re-hashes every published file and writes `RELEASE-NOTES.md` provenance. No tag or release was created; the next version remains an owner decision.
- **Apply-path test harness (AIO P3-10, `src/core/app_update.rs`):** `verify_staged_package_with_record` is the production digest rule with the staged path and LeanGet `pending_update.toml` record injected; tests pin digestless pending asset, missing package, matching record, swapped package and stale/empty record. The final Velopack `wait_exit_then_apply_updates` call still needs a Windows Sandbox run.
- **Persister dedup (Wave 1, `src/io/persist.rs`, `src/core/state_persist.rs`):** the config and state persisters share one debounced writer thread; the facade API and the state-only bounded shutdown wait are unchanged.
- **Canonical `Content-Range` parser (Wave 3, `src/core/http.rs`, `src/core/remote_zip.rs`):** one parser for `bytes <start>-<end>/<total|*>`, Remote ZIP delegates to it, and the legacy wrappers keep their lax fallbacks for the `416` and malformed-total forms.
- **Blocking I/O offloaded (Wave 2, `src/core/engine.rs`):** post-processing `is_file()` probes run outside the state lock (the row is re-validated before start), and orphan-`.meta` plus `cancel_remove` deletes run on the blocking pool, fire-and-forget. See `HANDOFF-2026-12-07.md` for the deliberately accepted re-add race.

### Fixed
- **Ranged resume-meta snapshot blocks the runtime (AIO P2-1, `src/core/part_file.rs`, `src/core/ranged.rs`):** the 5 s segment-counter snapshot waits for a positional write's segment lock on the blocking pool instead of a Tokio worker, so a slow/network volume can no longer stall the other download's body reads on the 2-worker runtime. Ordering is unchanged: snapshot, then data sync, then `.meta` write. A regression test holds both locks and proves the runtime still services another task.
- **Duplicate detection / clipboard hash URL handling (AIO P3-7, `src/core/http.rs`, `src/core/engine.rs`, `src/ui/main_view.rs`):** one canonicalization (no `#fragment`, no userinfo, parser-normalized scheme/host/default port/empty path) is used by ingestion, duplicate lookup, the clipboard chip filter and the state-load scrub, so the same resource no longer creates `file (1).zip` duplicates; a clipboard SHA-256 binds to a single pasted URL only instead of showing false mismatches on every URL of a multi-URL paste.
- **Native-host timeout budget (AIO P3-1, `src/bin/leanget_host.rs`, `extension/background.js`):** the extension waits 30 s, above the host's whole worst case (3 s probe + 8 s discovery + 15 s pipe exchange = 26 s), so a cold start reports its own error instead of a popup timeout that resumes Chrome and produces two downloads. `extension/timeout.test.js` and a host unit test pin both sides of the budget.
- **Deferred post-processing on a missing file (AIO P3-2, `src/core/engine.rs`):** a pending verification/extraction is kept while its row exists when the target file is not available (unmounted network/removable folder) instead of being dropped by the next persist; it is retried at a later start and only discarded with the row.
- **Single quit deadline (AIO P3-3, `src/io/persist.rs`):** the state writer's bounded shutdown uses one deadline for the ack wait and the join loop and logs the real elapsed time, so a wedged fsync can no longer take twice the documented 30 s.
- **Stale download artifacts (AIO P3-4, `src/core/task.rs`, `src/core/engine.rs`, `src/main.rs`):** removing a row also deletes a leftover `<name>.leanget.claim`, and the single-instance primary sweeps crash-left claim markers and `<name>.tmp.<pid>.<seq>` Remote-ZIP files older than an hour from the download folder at startup (recent files and ordinary user files are never touched).
- **Worker/persistence diagnostics (AIO P3-5, `src/core/task.rs`, `src/core/part_file.rs`, `src/core/state_persist.rs`, `src/io/persist.rs`):** task panics, failed resume-meta writes, auto-extract/recycle failures, and failed config/state saves go to the durable redacted `leanget.log` instead of a console the release build does not have.
- **Hash verification failure state (AIO P3-6, `src/core/task.rs`, `src/core/model.rs`, `src/ui/main_view.rs`):** a requested SHA-256 check that cannot read the file records a redacted `sha256_error`, logs it, and shows `Hash failed` with the reason as a tooltip instead of the neutral `SHA256` chip.
- **Startup config read retry (AIO P3-9, `src/config.rs`):** a locked `config.toml`/`state.toml` gets one 500 ms retry (was 10 x 500 ms) and a log line, so an AV/indexer hold no longer stalls startup before the UI exists.
- **Remote ZIP idle timeout (LG-003):** body reads use a per-chunk idle timeout like the download engine; a slow-but-progressing transfer no longer fails at an arbitrary total budget (a true stall still times out).
- **Task panic guard (LG-007):** `run_download_task` carries an RAII guard — a panicking task frees its active slot and marks the row `Failed("internal error")` instead of leaking both (unwind path; release `panic="abort"` still ends the process, where no slot can leak anywhere).
- **Startup/UI performance (LG-008):** the full window no longer rescans every row or repaints on every 20 Hz snapshot: membership scans run only on id-set changes, completions come from the stats counter, unchanged/inactive snapshots skip `notify`, and render reads a cached `Arc<Config>` instead of cloning the config per frame.
- **Tray/VRAM claim (LG-009):** public wording now says only that tray mode destroys the GPUI windows/DX device (the byte-level "Zero-VRAM" claim stays unmeasured until the M2 run); the release smoke gains a portable `--tray` run that must log `tray mode: waiting` and exit 0.
- **MiniView keyboard (LG-010):** every Mini button (and the pill/bar roots) is a tab stop with a focus ring and Enter/Space activation; opacity adjusts with ↑/↓, Escape hides to tray.
- **MiniView pill focus (LG-006 follow-up):** after auto-collapse the stale bar handle no longer blocks keyboard focus; the pill gets the focus ring, Enter/Space expands it and Escape hides to tray, and expanding re-seeds focus on the bar root.
- **Post-processing visibility + cancel (LG-011):** Finalizing rows name the running step (`Hashing…`/`Extracting…` + elapsed), can be cancelled via the row toggle (hashing/extraction abort cooperatively, the file stays completed), and schedule-waiting rows read `Scheduled · starts HH:00`.
- **URL userinfo (LG-019):** `user:pass@` credentials are extracted at ingestion into a memory-only `Authorization: Basic` header (original origin only) and stripped from the stored URL/referrer and from pre-existing state files at load — neither the credentials nor their base64 form reach `state.toml`/`.meta`.
- **Pipe server identity (LG-021):** IPC clients now also verify that the serving process image is LeanGet itself before sending any bytes (same-user squatters get nothing), GUID generation fails closed instead of falling back to predictable clock-based names, and only 32-hex GUID pipe names are accepted from the discovery file.
- **Mark-of-the-Web failures (LG-022):** marking returns a `Result`; finalization retries once and persistent failures are logged (best-effort only where ADS cannot exist, e.g. FAT32) instead of being swallowed.
- **Win32 wrapper failures (LG-024, LG-026):** COM STA initialization propagates errors instead of letting callers proceed on a failed apartment; shell-action thread spawn failures are logged; tray start/join waits are bounded with detach-on-wedge instead of hanging forever.
- **State writer quit-wait (LG-025):** quit bounded-waits (30 s) for the state persister while still holding the IPC pipe, so a wedged worker cannot rename an older snapshot over a successor's state.
- **Extraction exclusive create (LG-027):** extracted files and Remote-ZIP temp files are created with `create_new`; a pre-planted target/symlink fails closed instead of being truncated or followed.
- **Update integrity (LG-004):** Velopack 1.2.161's digest verification was confirmed from source and documented as the single trust anchor in `PRIVACY.md`; LeanGet re-verifies the staged package's SHA-256 immediately before applying it and refuses on mismatch or a digest-less feed entry.
- **Inno fallback uninstall (LG-032):** new `--unregister-native-host` CLI hook wired into `[UninstallRun]`, so fallback uninstalls no longer leave the browser bridge registered.
- **Single-instance startup (`src/main.rs`, `src/io/ipc.rs`):** a second launch no longer mistakes a still-starting primary for a crashed one. A published pipe claim is only unpublished once it is several seconds old and unchanged; until then the new process waits for the pipe or fails closed, so two primaries can no longer share `state.toml`.
- **Resume safety (`src/core/task.rs`, `src/core/http.rs`, `src/core/model.rs`):** an existing `.part`/`.meta` is only resumed when an actual `If-Range` validator can be sent — a Last-Modified-only match from the same second no longer risks splicing a replaced file into the old offsets — and only when the recorded segments still tile the file size without gaps, overlaps, or over-claimed bytes.
- **Secret redaction (`src/core/log_redact.rs`, `src/io/diag.rs`):** signed-URL masking now also covers `auth_token`, `api_key`, `session_id`, and `jwt` parameters in their hyphen/underscore/case variants, and the diagnostic log redacts centrally so `leanget.log` stays one redacted line per entry.
- **HTTP parsing edges (`src/core/remote_zip.rs`, `src/core/http.rs`, `src/core/filename.rs`):** Remote ZIP accepts case-insensitive `Content-Range` units and `*` totals, finds the End-of-Central-Directory by its exact end (a signature inside the ZIP comment no longer breaks inspection), honors the HTTP-date form of `Retry-After`, and decodes RFC 5987 `filename*` in its declared ISO-8859-1/Windows-1252 charset instead of always lossy UTF-8.
- **Live settings (`src/core/ranged.rs`, `src/core/engine.rs`):** changing the proxy now also governs segments of already-running ranged downloads that have not started yet, and invalid header values (CRLF/control characters in user-agent, referrer, or cookies) are dropped at ingestion instead of reaching the HTTP client builder. Pause/cancel/restart signals use `send_replace` throughout, as `AGENTS.md` mandates.
- **Browser extension (`extension/background.js`, `extension/content.js`, `extension/sender.js`):** `Secure` cookies are no longer forwarded over plaintext `http://`, a page script's synthetic Alt+Click no longer opens the browser bypass (only a trusted click from our own content script does), and `collect_links` only answers our own extension.
- **Clear completed (`src/ui/main_view.rs`):** clearing the completed list now takes an explicit second click ("Confirm clear", disarming after a timeout), matching row delete.
- **Docs (`README.md`, `site/index.html`, `docs/RUNBOOK.md`):** the README smoke snippet now copies the exe into a portable folder before running it (the `target\` exe would rewrite the real profile), the README/install page say the releases are currently private, and the everyday checklists include `eligibility.test.js`.
- **Release-page URL pinning (LG-039):** a feed-supplied `html_url` is only offered when it points at `github.com/rolarocka/LeanGet/releases/...`; anything else is replaced by the canonical latest-release page, so a forged feed cannot redirect the user to a phishing page.
- **Release feed integrity (LG-034):** `packaging/verify-release-feed.ps1` asserts feed↔files agreement (every present asset's size + SHA-256, full package present) in both release paths before checksumming/upload; `workflow_dispatch` runs now state loudly in log + job summary that they publish nothing.
- **License generator (LG-037):** crates without a bundled license file whose SPDX does not offer MIT (e.g. Apache-only) are listed separately, warned about loudly on stderr, and fail the generator under `LEANGET_LICENSES_STRICT=1` instead of silently inheriting MIT text; `THIRD_PARTY_LICENSES.txt` regenerated.
- **Docs honesty (LG-035, LG-038):** site license wording corrected to GPL-3.0-only; icon provenance for `leanget.ico`/`extension/icons/*` recorded as undocumented in the notices; PRIVACY tabs/log inventory corrected (incognito classification, Velopack/window log notes) and manifest-key custody added to the store listing plan.
- **Dependency audit (Wave 3):** `cargo audit` runs as the `audit-dependencies` CI job (RustSec advisories over `Cargo.lock`).
- **DPAPI referrer sealing (Wave 3):** persisted referrers in `state.toml` are sealed with Windows DPAPI (`dpapi1:` ciphertext for the current user) and unsealed at load; pre-sealing state files migrate on the next save, and values sealed for another user/machine are dropped with a log line. Download URLs (signed query parameters) remain plaintext as documented in `PRIVACY.md` section 5.
- **`zip` 9 dependency upgrade:** direct `zip` dependency raised from 2.6.1 to 9.9.0, clearing its six `extract()` advisories for our copy; archive extraction now feeds the raw entry name into LeanGet's own `safe_archive_target` validation instead of `enclosed_name()` (whose zip-9 sanitization silently dropped device-name/ADS entries). The transitive `zip 8.6.0` via pinned Velopack remains covered by documented `.cargo/audit.toml` ignores.
- **Finalizing post-processing survives quit/pause (external review LG-001/LG-005):** `pause_all()` (quit, tray, Mini) no longer aborts a running SHA-256 check or auto-extract — `Pause` is ignored by post-processing. The Finalizing row cancel is actually rendered now and calls the new `engine.cancel_post_processing(id)` (`StopReason::CancelPostProcessing`) instead of reusing `Pause`.
- **MiniView keyboard (external review LG-006):** the mini session binds Tab/Shift+Tab for its `LeanGetMini` context, both roots handle FocusNext/FocusPrev, and focus is seeded on open and when switching between pill and bar — Tab, arrow keys (opacity) and Escape work without a prior mouse click.
- **Update feed trust (external review LG-002/LG-004/LG-007):** `releases.win.json` is trusted only with a valid Ed25519 signature (`releases.win.json.sig`, public key pinned in `app_update.rs`; signed by `packaging/sign-release-feed.js` in both release paths — CI secret `LEANGET_FEED_SIGNING_KEY`); package downloads use version-specific release URLs so multi-hop deltas resolve; the `audit-dependencies` CI job now blocks `build-windows`.
- **Redaction & proxy sealing (external review LG-009):** Remote-ZIP and update-check/download errors are redacted before reaching the UI, and a proxy URL carrying userinfo is DPAPI-sealed in `config.toml` instead of stored in plaintext.
- **Extraction & IPC hardening (external review LG-008/LG-010):** Remote-ZIP entries claim their final name atomically at publish (`create_new` placeholder) instead of exists-then-rename, so a file created during streaming is never overwritten; the pipe-server identity check requires exactly the expected executable path (own `current_exe()` / the sibling `leanget.exe`), with the `leanget-*.exe` harness allowance only under `cfg(test)`.
- **DPAPI & startup edges (external review LG-012/LG-014):** empty/null DPAPI results no longer reach `slice::from_raw_parts` and lengths go through `u32::try_from`; single-instance claiming gets a third attempt after stale-discovery cleanup.
- **UI tooltips & menu labels (external review LG-013):** the dismiss/delete icon buttons carry `text_tooltip`s, and the row context menu labels the destructive entry "Cancel & delete partial" for unfinished rows and offers "Cancel post-processing" for Finalizing rows.
- **Docs & notices sync (external review LG-003/LG-011/LG-015):** anonymized the local user paths in the handoff/runbook and dropped the go-live-check RUNBOOK exclusion; PRIVACY (referrer/proxy sealing, incognito persistence, redaction list, signed update feed), third-party notices and GO-LIVE aligned with the code; `THIRD_PARTY_LICENSES.txt` regenerated in strict mode (Apache text now covers the text-less Apache-only crates); README documents the MV3 cold-wake pause boundary.

## [0.1.7] - 2026-12-06

### Fixed
- **Mini-View (`src/ui/mini_view.rs`):**
  - The compact bar's minimum height grows from 64 to 76 px, so the aggregate progress bar and the resize grip are no longer clipped at the default height.
  - The paused state shows how many downloads are paused instead of a contradictory *Ready* line, and the detail list no longer stops at ten rows while still scrolling.
  - Expanding from the auto-collapsed pill clamps against the monitor work area including the invisible DWM border, so a pill parked in the bottom-right corner no longer expands half off-screen or under the taskbar.
  - The Dynamic Pill now collapses again after the pointer has been over the window: GPUI only reports element hover on mouse moves, so the old flag kept the pill expanded after the cursor left.
  - Dragging the window can no longer leave it off-screen: each drag step clamps to the work area of the monitor under the cursor, so it stays reachable and still follows across monitors.
  - The Mini-View no longer has a native resize frame: dragging the window border could shrink it below the compact bar's 280x76 layout and clip the title, buttons and opacity label. The in-app grip still resizes (clamped), and the Dynamic Pill still collapses to its 168x34 form.

## [0.1.6] - 2026-12-06

### Added
- **Appearance presets (`src/ui/settings_view/widgets.rs`):** *Tungsten* (warm dark, orange accent), *Blueprint* (cool light, indigo accent) and *Monochrome* (near-white, black accent, strong contrast) join the gallery, which now runs dark → light → high contrast. A new test checks every preset against the same WCAG AA contrast floors as the built-in palettes.

### Changed
- **First-run theme (`src/config.rs`):** a fresh profile starts on *Graphite* (`#0E1014`, cool tonal surfaces) instead of the flat `#151515` *Carbon*, which is the set of surface steps the rest of the app's tokens are designed against.
- **Preset label (`src/ui/settings_view/widgets.rs`):** the dark high-contrast preset is titled *High Contrast* instead of *High-Contrast Amber*, so its tile label stays on one line.

### Fixed
- **In-app update (`src/core/app_update.rs`, `src/core/engine.rs`, `src/ui/settings_view.rs`):** a package that was already downloaded is offered for restart even when the proxy settings are invalid or the machine is offline, an install whose update metadata cannot be read is reported instead of silently falling back to the release page, and a 401/403/404 from the release host now says that release assets must be public. The Velopack apply flags (silent/restart) go through one test-pinned mapping, so *Restart to update* and *apply on quit* cannot be transposed.
- **Update feed (`docs/RUNBOOK.md`, `docs/INSTALLER-PLAN.md`):** documented that GitHub answers 404 anonymously while the repository is private, which blocks live in-app updates until it is public.

## [0.1.5] - 2026-12-03

### Changed
- **Remote ZIP inspection (`src/core/remote_zip.rs`):** entry payloads are streamed through a bounded pipeline into a temporary file instead of being buffered whole, so a large entry no longer holds its full size in memory; `Content-Range` is validated, and cancellation removes the temporary file.
- **Installer contents (`packaging/leanget.iss`):** Setup now ships `THIRD_PARTY_LICENSES.txt` and leaves the extension's `*.test.js` files out of the installation folder.

### Fixed
- **Tray icon recovery (`src/io/win32_tray.rs`):** the retry timer stays armed while the icon is missing, so the 1 Hz speed updates no longer reset the countdown and a tray icon lost to an Explorer restart comes back promptly.
- **Archive extraction (`src/core/archive.rs`):** publishing the finished staging folder uses the transient-lock retry rename, so Defender or the indexer briefly holding a fresh file no longer fails the extraction.
- **Stalled ranged downloads (`src/core/ranged.rs`):** segments still waiting for response headers wake up when a sibling segment restarts instead of waiting out their timeout.
- **State persistence (`src/core/state_persist.rs`, `src/io/persist.rs`):** a flush during the debounce window writes once instead of twice, an acknowledged shutdown flush is not repeated, and a wedged fsync can no longer hang process exit past the flush timeout.
- **Updater (`src/core/app_update.rs`, `src/core/update.rs`, `src/ui/settings_view.rs`):** release metadata and update packages are read with hard size caps, and **Restart to update** prepares the updater off the UI thread so the window no longer freezes; a `--smoke-exit-ms` run never applies a pending update.
- **Update URL (`src/core/engine.rs`):** a failed resume-metadata rewrite now marks the row paused and reports the error instead of continuing with stale metadata.
- **Redirects (`src/core/http.rs`):** only `http`/`https` redirects are followed, the redirect limit is enforced, and a `304 Not Modified` is returned as the final response rather than followed.
- **Text input and list rendering (`src/ui/text_input.rs`, `src/ui/main_view.rs`):** the selection highlight and cursor are clipped to the input bounds, and the 20 Hz list repaint no longer formats per-row focus-handle IDs for buttons the row does not show.
- **Extension interception (`extension/eligibility.js`, `extension/background.js`):** Chrome downloads are paused only after the eligibility decision, so a download LeanGet ignores (disabled site, known-small file, `Alt+Click` bypass) is no longer paused and resumed — which broke non-resumable, single-use-token transfers.
- **Popup errors (`extension/popup.js`):** a failed host ping and a failed Batch Grabber send now show a message instead of failing silently.
- **Power actions and exit (`src/main.rs`):** failures during sleep/shutdown and final config/state saves are logged (redacted) and shown as a tray balloon instead of only going to stderr.

### Security
- **IPC and native host framing (`src/io/ipc.rs`, `src/bin/leanget_host.rs`):** a native message containing a raw line break is rejected, and pipe requests and responses are capped at the documented maximum in both directions instead of being silently truncated.
- **Update feed bounds (`src/core/update.rs`, `src/core/app_update.rs`):** the release JSON is capped at 1 MiB and the downloaded package at 128 MiB, including a declared-length check before download.
- **Native-host manifest target (`src/io/native_host_reg.rs`):** the registered host path is validated, including verbatim UNC prefixes, before it is written to the browser manifest.

### Tests
- Added coverage for tray retry arming, deferred flush/shutdown, redirect scheme and limit handling, `304` passthrough, IPC size caps, native-host line breaks and UNC manifest targets, remote-ZIP CRC/cancellation, row-control visibility, and the extension eligibility decision (`node extension/eligibility.test.js`).

## [0.1.4] - 2026-12-02

### Added
- **Finalizing state (`src/core/task.rs`):** a finished download shows *Finalizing…* while its SHA-256 check and auto-extract run. It still counts as active, so sleep stays blocked, *After: Sleep / Shut down / Open folder* waits, and *Clear completed* leaves the row alone.
- **Interrupted post-processing is finished at the next start:** a quit waits up to 2 s for running hashing or extraction; after a longer or crashed run LeanGet repeats it at the next start; after two attempts that did not end in an orderly quit it gives up and logs that. An interrupted extraction leaves only a `.leanget-extracting` staging folder, which the next start discards.
- **In-app updates for installed copies (`src/core/app_update.rs`):** Settings → About checks the Velopack feed of the newest GitHub release, downloads the (delta) package with progress and offers **Restart to update**; otherwise the downloaded update installs when LeanGet quits. Requests use LeanGet's own HTTP client (proxy from Settings, bundled TLS roots, timeouts) and only run when you click. The portable ZIP keeps the link to the release page.
- **Protocol version between extension and app (`src/io/ipc.rs`, `extension/protocol.js`):** messages carry a protocol number and replies the app version. The popup shows *Connected · <version>* and warns when LeanGet is older than the extension; a request from a newer extension is refused with "Update LeanGet" instead of being misread.

- **Velopack installer and update feed (`src/io/velopack_hooks.rs`, `packaging/release-local.ps1`, `.github/workflows/release.yml`):** `leanget.exe` runs Velopack's `--veloapp-*` startup hooks before the IPC claim, registers the browser bridge against `%LOCALAPPDATA%\LeanGet.App\current\leanget-host.exe` after install and update, and removes the bridge keys, manifest and Run entry before uninstall. Each hook writes a `velopack:` line to `leanget.log`, so a real update can be verified from the log. Releases now also ship `LeanGet.App-win-Setup.exe`, the full `.nupkg`, `releases.win.json`, `assets.win.json` and `RELEASES`; `vpk` is pinned to 1.2.161. Updates are applied only after the user confirms.
- **Diagnostics log (`src/io/diag.rs`):** every start, window mode change, exit and panic (thread, file:line, message) is appended to `%APPDATA%\LeanGet\leanget.log` (Portable Mode: `<exe>\data\`), rotated at 256 KiB, and never uploaded. A panic before the first window or a failed `open_window` also shows a message box, because the release build has no console.

### Changed
- **Store-ready browser bridge (`src/io/native_host_reg.rs`):** the native host manifest allows a list of extension IDs (pinned, Chrome Web Store and Edge Add-ons once listed, and the configured one); the browser offer uses each store's own ID and update URL. Listing guide: `docs/STORE-LISTING.md`.
- **Resume metadata** is flushed to disk every 5 seconds instead of every second; pause, abort and completion still flush immediately. File reservation, the final rename and state writes no longer run on the network threads, and *Update URL* no longer writes on the UI thread.
- **Idle wakeups:** the minimize and clipboard watchers poll less often while LeanGet is not the active window.
- **Releases** no longer include the standalone exe (it could not set up the browser bridge) and build delta update packages from the previous release.

- **Website (`site/`):** dark single-page site for Cloudflare Pages with a strict Content-Security-Policy, no trackers and no third-party requests; see `docs/RUNBOOK.md` section 17 for the Pages settings.
- **Native-host registration is opt-in (`src/main.rs`, `packaging/leanget.iss`):** a normal launch no longer rewrites the HKCU registration, so a moved or portable test copy cannot repoint the user's browser bridge. The Inno Setup installer passes `--register-native-host` (registers and exits), and **Settings → Browser** still registers on demand.

### Fixed
- **Quit during archive extraction:** extraction writes into a `<destination>.leanget-extracting`
  staging folder and renames it only when every entry is written, so quitting or crashing in the
  middle no longer leaves a half-filled folder beside the archive; the next start discards the
  staging folder and extracts cleanly.
- **Removing a row while it is finalizing** no longer makes the engine look idle: the sleep
  inhibitor, the completion balloon and a queued sleep/shutdown wait for the hashing and
  extraction to finish.
- **Inspect ZIP on GitHub release assets:** their storage refuses suffix range requests; LeanGet now learns the size first and asks for the end of the archive explicitly.
- **Remote ZIP integrity:** extracted entries are checked against their CRC-32, and an archive that changed on the server since *Inspect ZIP…* is reported instead of read at stale offsets. If a later entry fails, the message says how many files were already extracted and where.
- **Downloads without range support** now reject an HTML login or confirmation page, keep the Cloudflare hint and honour `429`/`503` like ranged downloads.
- **Mark of the Web** is written before the finished file appears under its name.
- **DirectComposition fallback** also covers a start straight into the mini bar; a failed start of the engine or config writer is logged and shown instead of exiting silently.
- **Batch Grabber:** after a partial failure the popup reports how many links were queued and keeps only the rest selected.
- **Smaller fixes:** *Update URL* is no longer offered on running or queued rows, out-of-range HTTP dates are ignored, and a missing shutdown privilege is reported.
- **Website:** the page is fully visible without JavaScript; the speed limiter is no longer described as lock-free.
- **Velopack install/update hook (`src/io/velopack_hooks.rs`):** an update no longer resets a custom extension ID from Settings → Browser to the default; the hook reads it from `config.toml` without changing the file.
- **Silent exit when the main window cannot be created (`src/main.rs`):** `open_window` failures (DirectX, DirectComposition, swap chain) were only `.is_err()`-checked and quit without a trace. They are now logged, retried once with `GPUI_DISABLE_DIRECT_COMPOSITION=1` for Windows Sandbox, RDP and VDI, and otherwise shown in one dialog after GPUI has unwound; the process then exits with code 1 (a smoke run fails without showing the dialog). A retry that succeeds is not reported as a fatal error.
- **Extraction collisions (`src/core/archive.rs`):** two entries whose sanitized names collide (`CON` / `_CON`, `a:b` / `a_b`) now land under distinct `name (n).ext` targets instead of the second overwriting the first; supported archive extensions are stripped case-insensitively (`.ZIP`, `.Tar.Gz`).
- **Deduplication (`src/core/filename.rs`):** re-deduplicating an existing `name (1).ext` continues with `name (2).ext` instead of nesting `name (1) (1).ext`.

### Security
- **Remote ZIP response bounds (`src/core/remote_zip.rs`):** a ranged fetch now rejects a `Content-Length` larger than the requested span before reading, and a streamed body without `Content-Length` is hard-capped. A lying or chunked server can no longer make the inspector buffer an unbounded response.
- **`Zone.Identifier` line injection (`src/io/atomic_fs.rs`):** CR/LF/NUL are stripped from the referrer and host values, so a crafted page URL cannot forge extra Mark-of-the-Web lines such as `ZoneId=0` or `HostUrl=…`.
- **Log redaction (`src/core/log_redact.rs`):** URL userinfo (`https://user:pass@host/`) is masked and C0/C1 control characters are removed, so credentials and forged log lines cannot reach stderr, persisted failure text or the Mark-of-the-Web metadata.

### Documentation
- **Docs freshness pass (2026-12-02):** README corrected for the installer's uninstall scope and for the referrer/user-agent data kept in `state.toml` (cookies remain memory-only); privacy policy now names the system proxy environment variables, the queue/meta fields, the `area` link scan and the full redaction parameter list; `THIRD_PARTY_NOTICES.md` re-verified against `Cargo.lock` (639 packages, 473 in the Windows build) with `THIRD_PARTY_LICENSES.txt` unchanged.
- **Third-party licenses:** `THIRD_PARTY_LICENSES.txt` regenerated from the current `Cargo.lock` (473 crates in the Windows build, previously 452); it now includes `velopack` and its dependencies. `packaging/gen-third-party-licenses.js` lists crates without a bundled license file with their package authors as copyright holders and appends the MIT license text. `THIRD_PARTY_NOTICES.md` adds `velopack`, the Velopack installer runtime, and corrects the MPL-2.0 note (those crates are not compiled into the Windows binaries).
- **Privacy policy:** documents the installer (install folder, what uninstall removes), the exact update-check request, and that links in Settings open in the default browser.
- **README:** Rust and performance design up front, installer vs. portable ZIP, current file locations.

### Prepared (not user-visible)
- **Ko-fi support link (`src/ui/settings_view/cards/updates.rs`):** the optional *Support on Ko-fi* chip and its note are implemented behind `KOFI_ENABLED` and stay hidden (`KOFI_ENABLED = false`) for the current release. Flipping the constant to `true` restores them; the app sends nothing and the link opens `https://ko-fi.com/rraivibe` in the default browser.

## [0.1.3] - 2026-11-29

### Fixed
- **App did not start on a clean Windows (`.cargo/config.toml`, `packaging/release-local.ps1`, `.github/workflows/release.yml`):** `leanget.exe` and `leanget-host.exe` (0.1.0–0.1.2) imported `VCRUNTIME140.dll`, so on a PC without the Visual C++ Redistributable they failed with "VCRUNTIME140.dll was not found" (found in Windows Sandbox). Both are now linked with the static C runtime (`-C target-feature=+crt-static`), and the release script and workflow fail when a built exe still imports `VCRUNTIME140.dll`, `VCRUNTIME140_1.dll` or `MSVCP140.dll`.

### Added
- **Velopack installer spike (`packaging/velopack-spike/`, `docs/INSTALLER-PLAN.md`):** throwaway crate plus Sandbox scripts that proved install, native-host registration, update and uninstall with Velopack 1.2.161; not part of the shipped app.

### Changed
- **Docs archive:** the four historical snapshots in the repository root (`HANDOFF.md`, `HANDOFF-2026-11-27-EVENING.md`, `BUGFIX-HANDOFF.md`, `PLAN.md`) moved to `docs/archive/2026-11/` with `git mv`; links in `INDEX.md` and the moved files rewritten; `.ignore` hides the archive from searches. `docs/RUNBOOK.md` points to the latest handoff and records the archive rule.

## [0.1.2] - 2026-11-28

### Fixed
- **Crash when choosing the download folder (`src/ui/settings_view.rs`):** *Browse* ran the modal Windows folder dialog inside the GPUI click handler; its message loop re-entered GPUI while the app state was borrowed and the process aborted at once (present since the first version). The dialog now runs on its own thread; a second click while it is open is ignored, and failures are shown under the Download Folder card. Verified live: the 0.1.1 build closes on *Browse*, the fixed build opens the dialog, applies the chosen folder and survives *Cancel*.

## [0.1.1] - 2026-11-28

Security release from a full review of the app, extension and release pipeline (details: `docs/RUNBOOK.md` section 11).

### Security
- **Mark of the Web on extracted files (`src/core/archive.rs`, `src/core/remote_zip.rs`, `src/core/task.rs`, `src/core/engine.rs`):** auto-extract and the Remote ZIP picker now write the archive's `Zone.Identifier` onto every extracted file (when the Mark-of-the-Web option is on). Before, an `.exe`, script or Office file from a downloaded archive opened without the SmartScreen / Protected View warning, and *Recycle archive after extract* removed the only marked copy.
- **No overwriting on extraction:** auto-extract writes into `<archive> (1)`, `<archive> (2)` … when the folder already exists, and the Remote ZIP picker writes `name (1).ext` instead of replacing an existing file.
- **Referrer on redirects (`src/core/http.rs`):** reqwest no longer adds `Referer: <previous hop URL>` on redirects (`.referer(false)`), and the probe requests, which may be redirected, send the page referrer origin-only. A signed download URL or a page URL with tokens no longer reaches the redirect target. The regression test now checks every request at the target, including the probe `HEAD`.
- **Filename spoofing (`src/core/filename.rs`):** Unicode bidirectional controls (U+202A–U+202E, U+2066–U+2069, U+200E/F, U+061C) are replaced with `_`, so `invoice<U+202E>fdp.exe` can no longer display as `invoiceexe.pdf`.
- **Extension message sender check (`extension/background.js`, new `extension/sender.js` + `sender.test.js`):** cookie collection and `add_batch` / `ping` are accepted only from extension pages (the popup). A content script inside a web page can only send the `Alt+Click` bypass signal.
- **DLL planting (`build.rs`):** both executables are linked with `/DEPENDENTLOADFLAG:0x800`, so their imports (`dwmapi`, `dxgi`, `d3d11`, `dcomp`, `VCRUNTIME140`, …) load from System32 only, never from the folder the exe sits in (usually Downloads). Verified with planted fake DLLs next to the exe.
- **Release workflow (`.github/workflows/release.yml`, `packaging/release-local.ps1`):** third-party actions pinned to commit SHAs, `--locked` builds, extension tests in the gate, and a check that the tag equals the `Cargo.toml` version.

### Added
- **`docs/RUNBOOK.md`:** current status, release process, personal-data audit, extension setup facts, screenshot method, known traps and open items, written for handing the work to other agents.
- **`packaging/release-local.ps1`:** local release build (home directory remapped out of the binaries), scan of both executables for the user profile path and computer name, ZIP + standalone exe + `SHA256SUMS.txt`, smoke test. Used while GitHub Actions is unavailable.

### Changed
- Historical handoff and plan documents are marked as such; `AGENTS.md` and `INDEX.md` point to the runbook.

## [0.1.0] - 2026-11-28

### Added
- **Row Right-Click Context Menu (`MainView`):** Status-aware context menu on download cards (`Open file`, `Reveal in Explorer`, `Verify/Copy SHA-256`, `Pause/Resume`, `Start now`, `Update URL`, `Copy URL`, `Remove`) with viewport clamping and `Esc` / backdrop dismissal.
- **Browser Extension Onboarding & Auto-Registration:**
  - Pinned RSA-2048 public `"key"` in `extension/manifest.json` yielding a stable Chromium extension ID (`dkkgnfiiopeaacamdenhhjpgglpgohfc`).
  - Automatic HKCU Native Messaging host registration on application launch (`src/main.rs`) and default ID fallback in `Config::normalize`.
  - Per-browser status (`Chrome / Edge / Brave`) and **Add to Chrome / Edge / Brave** onboarding buttons in Settings (`STORE_PUBLISHED` registry-offer gate + clipboard URL copy & highlighted folder reveal before store publication).
- **Fullscreen / Busy Do-Not-Disturb Guard (`src/io/win32_window.rs`):** `is_user_do_not_disturb()` via `SHQueryUserNotificationState` suppresses interrupting browser-intake popups and automatic Mini/Full window surfacing during fullscreen games, presentations, or lockscreen sessions.
- **Remote ZIP Directory Inspector (`src/core/remote_zip.rs`):** `inspect_remote_zip()` reads EOCD (including ZIP64) and Central Directory entries using at most two small HTTP Range requests without downloading file payloads.
- **Remote ZIP Picker & Selective Extraction (`src/ui/main_view.rs`, `src/core/remote_zip.rs`, `src/core/engine.rs`):** `Inspect ZIP…` in the row context menu opens a modal with per-entry checkboxes (`Select all` / `None`), sizes, `Esc`/backdrop dismissal, and wheel scrolling. `Extract N` fetches only the selected entries (Local Header + compressed bytes via `Range`), inflates `stored`/`deflate`, rejects encrypted/unsupported/oversized entries, sanitizes every path component below `<download_dir>\<archive>\`, and writes atomically. Covered by `tests/remote_zip_ranges.rs` against a local HTTP range server.
- **Anti-Bot Status Hints (`src/core/http.rs`, `src/core/ranged.rs`):** `cf-mitigated: challenge` and Cloudflare `403/429/503` responses now surface an actionable message ("download it in the browser") instead of a bare `HTTP 403`.
- **Live Relink Validation (`src/core/engine.rs`):** `DownloadEngine::validate_relink_probe()` verifies range support and matching `Content-Length` before reusing partial download state.
- **New Theme Presets (`src/ui/settings_view.rs`):** Added **Graphite Dark** (`#16181d`) and **Soft Paper** (`#f4f6f8`) presets alongside the existing OLED/Light themes.

- **About card (`src/ui/settings_view/cards/updates.rs`, `src/ui/legal.rs`):** Settings → **About** shows name, version, copyright and the GPL-3.0 "no warranty" notice (section 5(d)), plus buttons for the source repository, the license, the third-party licenses and the privacy policy. The texts are embedded in the executable and opened from `%TEMP%\LeanGet-notices\`.
- **`THIRD_PARTY_LICENSES.txt`:** full license/copyright texts of the 452 crates compiled into the Windows build, generated by `packaging/gen-third-party-licenses.js`; shipped in the portable ZIP.

### Fixed
- **PRIVACY.md:** TLS uses the bundled Mozilla roots (`webpki-roots`), not the Windows certificate store; the native messaging host is registered on every launch, not only via the Settings button. **THIRD_PARTY_NOTICES.md:** removed a license count table whose rows did not add up to the package total.

- **Extension setup flow (`src/ui/settings_view.rs`, `src/io/native_host_reg.rs`):** *Set up in Chrome / Edge / Brave* now registers the native host and **reports a failed registration** (it was silently ignored, so the standalone exe without `leanget-host.exe` looked successful), copies the extensions address, shows the `extension` folder in Explorer and then opens a **new window of the chosen browser** (found via the `App Paths` registry key) instead of leaving only an Explorer window. A missing `extension` folder is reported instead of revealing a wrong relative path. Chrome and Edge ignore `chrome://` / `edge://` URLs given on the command line, so the page address is pasted by the user.

### Changed
- **UI Review Pass (`src/ui/`, `src/main.rs`, `src/config.rs`):**
  - Main window now has a `640×400` minimum size (config clamp raised to match) and the filter toolbar wraps instead of clipping `Clear completed` / the filter box.
  - Long filenames end in a real `…` (`.line_clamp(1).text_ellipsis()`; GPUI `0.2.2` never draws the ellipsis with `.truncate()`).
  - Hover tooltips (`TextTooltip` / `text_tooltip`) on icon-only controls: row remove, Mini-View opacity/pause/expand/hide, `After:` hook and speed pill.
  - **Focus mode** moved from the status bar into the speed menu (it is a speed preset), and the speed pill shows `Focus · 2.0 MB/s` while active. The status bar reads `N active · speed · N done (size)`.
  - Download rows are a hairline list on the window surface instead of a card per row, are tighter, and completed rows no longer draw a full green bar.
  - Mini-View backdrop alpha raised from `0.78` to `0.92` so the window behind no longer shows through the speed/ETA text.
  - Schedule card explains the hour window; Site Rules fields have visible labels instead of placeholder-only labels. `11 px` text raised to `12 px`.
- **README:** rewritten with screenshots (`docs/screenshots/`).
- **Embedded SVG Icons (`src/ui/assets.rs`, `resources/icons/`):** The Mini-View opacity/expand/hide buttons and the row dismiss/delete controls render 14 px monochrome SVGs (tinted by the theme text colour) instead of `◐ ↗ ×` glyphs; `Application::new().with_assets(...)` serves them from the binary (no external files).
- **Theme Contrast & Chip Styling (`src/ui/theme.rs`, `src/ui/settings_view.rs`, `src/ui/main_view.rs`):**
  - Replaced dark solid active chips with soft-tinted `selection_bg` pills (`accent` border, `accent_text` label) that brighten smoothly on hover instead of darkening.
  - Added dedicated `primary_bg` / `primary_hover` / `primary_fg` tokens for solid primary CTA buttons (`Download`) with guaranteed WCAG AA white-text contrast (`≥ 4.5:1`) in both Light and Dark themes, and brighter hover states in Light mode.
  - Framed the `MainView` empty state inside a subtle bordered surface card.

## [0.1.0-dev] - 2026-11-26 (first internal build)

### Added
- Native Windows 11 HTTP/HTTPS download manager in Rust + GPUI (`0.2.2`) + Tokio.
- Multi-segment HTTP/HTTPS engine (`1–8` segments) with dynamic work-stealing, `If-Range` strong validators, per-host `429`/`503` backoff, proxy support, Night Mode schedule, per-domain site rules, safe `.zip`/`.tar.gz`/`.tar` auto-extraction, NTFS `:Zone.Identifier`, and automatic SHA-256 verification.
- Full Window, Floating Mini-View (Acrylic/Mica, edge snapping, Dynamic Pill), and Zero-VRAM Win32 Tray modes.
- Companion Manifest V3 Chromium extension (`extension/`) with `leanget-host.exe` Native Messaging bridge and Batch Page-Link Grabber.

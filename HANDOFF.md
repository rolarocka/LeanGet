# Handoff: open items after the bug-hunt swarm (commit 3b31ab0)

State: everything in 3b31ab0 passed `cargo clippy --all-targets -- -D warnings` and `cargo test`
(116 lib + 5 host tests) and `node --check extension/background.js`. No release build was made.
Two fix workers (`core-fix`, `io-fix`) were stopped early; `io-fix` had already landed F9 (tray Focus)
and some main.rs edits, `core-fix` changed nothing. The items below are NOT done.

## Do first (P2)
1. **Cookie resume after restart** (src/core/engine.rs ~762-767, model.rs `cookies` is `skip_serializing`).
   A paused cookie-authenticated download is probed without cookies after an app restart; a login/HTML
   200 or size mismatch makes the engine delete `.part`/`.meta`. Plan: add `#[serde(default)] had_cookies: bool`
   to `DownloadItem`; on resume with `had_cookies && cookies.is_none()` fail with
   "Login cookies expired - add the download again from the browser" and leave `.part`/`.meta` untouched.
   Also never delete partial data when the probe looks like an HTML interstitial.
2. **Forwarded URL lost** (src/main.rs ~92-96): the losing instance treats `send_ipc_command(..).is_ok()`
   as delivered, but `Ok` can carry `IpcResponse{ok:false}`. Check `resp.ok`, retry on "still starting",
   report failure visibly (non-zero exit). Install the IPC handler before `TrayController::start` if possible.
   (Check first what io-fix already changed in main.rs.)
3. **Pipe released before shutdown finishes** (src/main.rs ~427): drop the IPC server last, after
   engine/runtime teardown, so a new instance cannot load state while the old one still writes.

## P3
- 0-byte placeholder after a crash between `claim_final_target` and rename (engine.rs ~888, 919-945):
  treat an existing 0-byte own-name target as reusable.
- Meta saved after a failed `sync_data` on abort paths (engine.rs ~851 vs ~1188-1195).
- reqwest `read_timeout` (30 s) also covers waiting for response headers: slow-first-byte servers fail.
- `SWEPT_TARGETS` in atomic_fs.rs grows unbounded; first write scans the whole folder on the runtime.
- `dedup_with` disk probes run while the state mutex is held (engine.rs ~727-748).
- filename.rs `split_header_params`: escaped quotes / unbalanced quote.
- Tray window (win32_tray.rs): map WM_CLOSE / WM_ENDSESSION to `TrayEvent::Quit`; keep balloons queued until
  the icon is accepted; retry `SleepInhibitor::set_active` failures.
- native_host_reg.rs rollback: distinguish NotFound from other read errors, do not delete keys we did not create.
- ipc.rs: ACCESS_DENIED on first-instance create is always treated as AlreadyRunning; autostart/`--tray` losers and
  host-launched processes must not send ShowMain.
- extension/background.js: remove the `removeFile` of Chrome's completed duplicate (data-loss risk), wrap
  `getSettings()` so a paused download always resumes, send no cookies for incognito without a matching store.

## Needs a human in the running app
Tray icon after an Explorer restart, Appearance card look (swatches, light-mode accents, Strong contrast),
speed smoothing feel (2 s tau, 500 ms refresh, 12 s sparkline), segment-bar toggle, Focus button (main and tray),
shift-click delete confirmation, extension behaviour in a real browser.

## Release
Close the running `leanget.exe` first, then `cargo build --release` and `.\target\release\leanget.exe --smoke-exit-ms 1200`.
Docs not updated: AGENTS.md / INDEX.md (early single-instance claim `start_early`/`HandlerSlot`, per-connection
workers, `.corrupt` backup naming).
Cargo hazard: never share one CARGO_TARGET_DIR across git worktrees (identical test exe names, stale binaries).

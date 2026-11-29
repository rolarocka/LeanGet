# Velopack spike checklist (Windows Sandbox only)

Keep-or-kill test for `docs/INSTALLER-PLAN.md` step 2. Never run `Setup-*.exe` on the host:
the hooks write real `HKCU` keys (RUNBOOK traps 1, 2 and 7).

Build on the host: `pwsh -File packaging\velopack-spike\spike.ps1`, then double-click
`packaging\velopack-spike\out\spike.wsb`. Networking is off; the feed is the mapped
`C:\spike\Releases` folder.

The spike app logs to `%TEMP%\velospike.log` and opens it in Notepad on a normal start.

Automated run (no clicking): with the Sandbox window open, `wsb list` gives the id, then per phase
`wsb exec --id <id> -r ExistingLogin -c "powershell.exe -NoProfile -ExecutionPolicy Bypass -File C:\spike\sandbox-test.ps1 <install|edge|update|uninstall>"`.
Reports appear in `packaging\velopack-spike\results\<phase>.txt`. Stop the Sandbox (`wsb stop`)
before rebuilding: the mapped `out\` folder is locked while it runs.

| # | Step (inside the Sandbox) | Pass when |
|---|---|---|
| 1 | Run `C:\spike\Setup-0.0.1.exe` | Installs without UAC to `%LocalAppData%\LeanGet.Spike\`, Start menu entry exists, log shows `after-install 0.0.1` with `Ok(..)` and a later `first run`. |
| 2 | `reg query HKCU\Software\Microsoft\Edge\NativeMessagingHosts\dev.rolarocka.leanget` (and the Chrome and Brave keys) | Default value points to `%APPDATA%\LeanGet\leanget-host.json`; that JSON's `path` is `...\LeanGet.Spike\current\leanget-host.exe`. |
| 3 | Edge → `edge://extensions` → Developer mode → Load unpacked → `%LocalAppData%\LeanGet.Spike\current\extension` | Extension loads with id `dkkgnfiiopeaacamdenhhjpgglpgohfc`, no errors. |
| 4 | `%LocalAppData%\LeanGet.Spike\current\velospike.exe --update-from C:\spike\Releases` | Log: `update available: 0.0.2`, `before-update (obsolete) 0.0.1`, `after-update 0.0.2`, `restarted after update 0.0.2`, installed version 0.0.2. |
| 5 | Repeat step 2; restart Edge, check the extension | Keys and JSON still point into `current\`; extension still loaded (no "missing folder" error). |
| 6 | Settings → Apps → uninstall "LeanGet Spike" | Log: `before-uninstall 0.0.2` with successful deletes; the three keys and `leanget-host.json` are gone; `%LocalAppData%\LeanGet.Spike` is gone. |
| 7 | Note Defender / SmartScreen warnings on any step | None that block the install. Record what appeared. |

**Kill** (fall back to Inno Setup) when a hook cannot write or delete the keys, the update breaks
the host path or the unpacked extension, or Defender blocks the setup.

Record the result (pass/fail per row, versions, warnings) in `docs/INSTALLER-PLAN.md` under step 2.

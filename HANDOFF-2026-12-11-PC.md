# LeanGet — PC Handoff (2026-12-11, evening, continuation point)

## 0. TL;DR — resume here

```powershell
git pull --ff-only
git log --oneline -6   # expect b95aeb7 or newer on main, clean tree
```

State: PC session slices 1–6 done and pushed (compile gate, go-live/AR-009/
AR-042/AR-061, measurements, AR-012/AR-052/AR-018, .part TOCTOU + AR-049,
VM commit verified, AR-043 context-menu keyboard). Owner GUI walk passed
(menu keys, tray, Mini). Headline open item: **GPUI window-recreation leak**
(RUNBOOK §59) — owner decision taken: **option 1+3** (accept + document for
now, report upstream). Upstream issue is **drafted below, not yet filed** —
file it next session (outward-facing, owner reviews text first).

## 1. Where things stand

- HEAD: `b95aeb7` (this handoff adds one commit on top). Clean tree, synced.
- Gates on the PC (final run): clippy `-D warnings` PASS, `cargo test`
  435 passed (1 ignored), Node extension tests 5/5, release build PASS,
  portable smokes (full + tray) PASS, go-live-check 9 PASS / 4 WARN / 0 FAIL.
- Repo still **private**; versions all 0.1.7. Installed Velopack copy on the
  PC is the old build — updating it to current `main` is a good real-world test.

## 2. The GPUI leak — decision record (RUNBOOK §59 has the numbers)

Every tray<->window cycle leaks ~32 MB private / +24 threads / +137 handles;
attributed to GPUI 0.2.2 by a minimal repro (zero LeanGet code, same growth
per `Application::new().run()` cycle). Owner chose: **(1) accept + document
now; (2) report upstream.** The single-long-lived-Application restructure
(option 2 in §59) is NOT approved — it would give up the 0-VRAM tray design
and needs its own scoped project + GUI re-walk if ever chosen.

### Upstream issue — ready to file (draft, not yet posted)

Title: `Windows: each Application lifecycle leaks threads/handles/memory`

Body sketch: GPUI 0.2.2 on Windows 11; creating and dropping an
`Application` (open window, quit, sleep 1 s, repeat) grows the process by
roughly +14 threads / +100 handles / tens of MB per cycle, never returned
(measured: Private Bytes 162 -> 218 -> 277 -> 335 -> 390 MB over five
`Application::new().run()` cycles of an empty window app; flat between
cycles). Minimal repro: empty `div()` root view, `cx.quit()` after 600 ms
timer, loop the whole `Application::new().run(...)` five times in `main`.
Suspect the Windows platform/dispatcher lifetime (per-Application state
created in `platform/windows/` that drop does not fully reclaim). Impact:
apps that run one `Application` per window session (tray-style) accumulate
memory/threads per reopen. Filed via: `gh issue create --repo zed-industries/zed --title ...` (confirm repo/labels with owner first).

## 3. Still open (unchanged owner/GUI items)

- Sandbox update E2E (AR-001): needs owner's go for a throwaway test-feed
  build (FEED_BASE/pinned key are hard constants; no override seam shipped).
- GUI walk leftovers: DPI steps 100/150/200 %, Tray popup-menu click and
  balloon visuals, Mini hover tooltip, Task-Manager GPU column values
  (PDH counter is frozen for this process — §55; TM/ETW numbers welcome).
- Context-menu arrow keys (Tab/Enter/Esc done, §58); scroll-to-focused
  runtime check inside the same walk.
- Owner decisions: repo public switch, manifest-key + feed-signing-key
  custody whereabouts, Chrome/Edge store accounts, SignPath, PR-CI quota.

## 4. How to resume

1. `git pull --ff-only`, confirm clean tree at/after `b95aeb7`.
2. File (or re-draft) the upstream GPUI issue from §2 above — owner reviews text.
3. Optional quick wins: update the installed Velopack copy to current main
   and watch tray cycles; or run the DPI/visual walk from §3 with the owner.
4. Before any release: `packaging\go-live-check.ps1`, then
   `packaging\release-local.ps1` (RUNBOOK §4); smoke tests from a portable
   copy only (never the `target\` exe against the real profile).

Session detail: RUNBOOK §§53–59. Previous handoffs: `HANDOFF-2026-12-11.md`
(phone waves), `docs/HANDOFF-2026-12-11-VM-CHECKS.md` (Linux VM checks).

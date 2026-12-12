# HANDOFF 2026-12-12 — AIO review fixes (LeanGet)

Base: `a954b0b` on `main`. Autonomous slice on the Linux VM (Muse),
implementing `docs/TODO-2026-12-12-AIO-REVIEW.md` (29 findings: 4× P2,
25× P3) as far as it could be done and verified there. CHANGELOG entry
under `[Unreleased]` ("AIO review 2026-12-12 fixes").

## Done: 24 of 29 findings (all 4 P2 + 20 of 25 P3)

Checked off in the TODO; details per finding are there and in the
CHANGELOG. In short:

- **P2 archive extraction:** staging is a fresh exclusively-created
  folder, so a pre-existing `<name>.leanget-extracting` user folder is
  never recursively deleted; skipped entries (links/unsafe/non-file)
  are counted instead of reporting complete success, the archive is
  only recycled after a complete extraction, extraction failures/skips
  show as a persisted `extract_error` on the row, and multi-member
  gzip is read via `MultiGzDecoder`.
- **P2 pending update:** a pending update is never applied (including
  on quit) or shown Ready without a matching signed-feed digest
  record; digestless feeds are refused before download and
  legacy/planted packages without a record are discarded for
  re-download. A signed-feed replay below the highest seen version is
  refused.
- **P2 second primary:** a no-IPC start fails closed instead of running
  as a possible second primary on the same state.
- **20 P3:** IPC batches over 200 items are rejected instead of
  truncated; IPC discovery fails closed without `LOCALAPPDATA` (no
  shared-temp fallback, app and host); 206 responses are checked
  against the sent validator and the requested range end; transport
  chunks are sliced into the bounded 256 KiB write buffer; claim
  markers carry a magic body bound to row id/name and the startup
  sweep only deletes magic-bearing stale markers (no more name-pattern
  deletion of Remote-ZIP temps); redirect `Location` userinfo is
  stripped; the MOTW fail-closed extension list covers
  bundle/ClickOnce/gadget/scriptlet/macro-template types; Remote-ZIP
  validates the local header (name/method/flags) against the central
  directory and decodes legacy CP437 names (UTF-8 flag respected);
  Alt+Click bypass is bound to tab + clicked URL; the clipboard poll
  retains only a fingerprint + extracted digest/candidate (64 KiB scan
  cap); legal notices unpack into a fresh exclusive temp folder; the
  native-host manifest is read with a 64 KiB cap; state/site-rule
  entry caps (10,000 rows / 256 rules) are enforced at load and in
  Settings; the tray VRAM wording no longer claims an unmeasured
  figure; CI permissions are per-job (`contents: read` for audit,
  write only for the publishing job), the Rust toolchain is pinned,
  and the feed-signing secret is only provided on the tag path (manual
  dispatch is an unsigned dry run).

## Open: 5 of 29 findings, with reasons

- Browser-triggered downloads to private/loopback targets and
  incognito downloads persisting in history: product/protocol
  decisions.
- Hostile state keeping an absolute UNC/system parent: legitimate
  custom folders vs. probe protection, owner decision.
- No fuzz targets for the parser surface: needs nightly/cargo-fuzz,
  not verifiable on the VM.
- Mini-view DPI (`scale_factor().max(1.0)`, one-time configuration):
  needs visual verification on Windows.

## Gates (Linux VM, 2026-12-12, as recorded in the TODO)

| Gate | Result |
|---|---|
| Node extension tests (5 suites) | PASS (200 items → 3 messages ≤ 262,144 bytes) |
| `cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | PASS, no own warnings (only `proc-macro-error2` future-incompat note) |
| Third-party notices regeneration + `cmp` | Identical to `THIRD_PARTY_LICENSES.txt` |
| Whitespace scan (outside `target/`) | No matches |
| `cargo test` / clippy on native Linux | Not runnable — `xattr` via GPUI (`ENOATTR`); Linux is not a target |
| `cargo test --target x86_64-pc-windows-gnu --no-run` | Link stage reached, `x86_64-w64-mingw32-gcc` missing on the VM; no execution |
| `cargo fmt --check` | Not runnable — rustfmt missing on the VM; advisory in CI |

No release build, GUI run, benchmark, Wine, or Windows runtime check.
Windows behavior (Velopack apply incl. the final
`wait_exit_then_apply_updates`, MOTW/ADS on NTFS vs. FAT32/exFAT,
pipe DACL under a second user, tray/DPI visuals) remains
**UNVERIFIED** until the owner's run on the PC (`git pull`, then the
AGENTS.md gates: clippy, `cargo test`, Node suites, portable smoke).

## Not in this commit: workflow change

The CI change to `.github/workflows/release.yml` (per-job permissions,
pinned Rust toolchain, feed-signing secret only on the tag path) is
**not** part of this commit: the GitHub integration used for this
push lacks the workflows permission (403). The local file on the VM
carries the change; apply it separately on the PC in its own commit.

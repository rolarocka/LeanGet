# PC gate handoff — 2027-01-01 review fixes

Branch: `fix/review-sac-privacy-antirrollback-recovery` (base `main @ 52eda5e`).
No tag, no release, no merge without Luis. Winget PR #510225 (v1.2.1) stays
pending; do not claim `winget install` works until it merges.

## What changed

- Smart App Control disclosure in README, website EN/DE, PRIVACY.md.
- PRIVACY.md proxy correction: env proxies ignored, only explicit proxy used.
- Embedded anti-rollback floor in `src/core/app_update.rs` (+ tests).
- Extension: ambiguous-handoff popup recovery notice; store package strips
  `browser-e2e.js`.
- Orphaned `site/index.html` removed (`website/` is the live Cloudflare
  Pages source; the other `site/` files were local-only, never tracked).
- `scripts/verify.ps1` hygiene regex widened to `docs/HANDOFF*.md` /
  `docs/TODO*.md` (preventive: those process files turned out to be
  local-only extras, not tracked — the audit overstated this).
  Note: `.github/workflows/ci.yml` carries the same regex and could not be
  edited through the connector — update it on the PC to the verify.ps1 form.
- `scripts/verify.ps1` gains a `chaos-hook-check` compile gate.
- CHANGELOG `[Unreleased]` + Winget channel ledger updated.

## Verified in the VM

- All 12 Node suites PASS (`extension/*.test.js`, `packaging/*.test.js`),
  including new `ambiguousHandoffNotice` assertions in `protocol.test.js`.

## UNVERIFIED — PC gate, in order

1. `.\scripts\verify.ps1` full run (fmt, clippy, cargo test incl. new
   embedded-floor test, chaos-hook check, hygiene, release, smokes).
2. Update `.github/workflows/ci.yml` hygiene regex to match verify.ps1,
   push from the PC, confirm PR CI green.
3. Extension popup sight check: ambiguous notice text, filename rendering.
4. `packaging\build-extension-store-package.ps1` dry run: zip has no
   `browser-e2e.js`, no tests, no manifest key.
5. Website sight check EN/DE (SAC text, install heading) after deploy;
   deploy only with Luis's approval.
6. Open product decisions, unchanged: Authenticode signing, extension
   permission narrowing before store listing, Rustyard ARM correction,
   AlternativeTo review.

Merge only after the PC gate is green.

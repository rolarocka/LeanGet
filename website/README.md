# LeanGet website

Static product website for LeanGet, deployed with Cloudflare Pages (no build step, zero third-party CDNs/trackers).

## Structure

- `index.html` — Semantic page markup (EN/DE), legal notice (`#impressum`), and privacy policy (`#datenschutz`). Keeps `vX.Y.Z` present for release checks.
- `styles.css` — Precision Obsidian & Electric Cyan design system, glass surfaces, bento layout, scroll-reveal motion, and responsive rules.
- `app.js` — Bilingual EN/DE switching, hash routing, scroll-linked showcase parallax, `IntersectionObserver` reveals, interactive segment work-stealing simulator with live sparkline, Dark/Light screenshot comparator, theme preview toggles, SHA-256 copy button, and image lightbox.
- `assets/` — App icon and screenshots (`main-dark.png`, `main-light.png`, `mini-dark.png`, `mini-light.png`, `settings-dark.png`, `settings-light.png`, `icon.png`).
- `_headers` — Strict Cloudflare Pages CSP (`script-src 'self'; style-src 'self'; connect-src 'none'`) and cache headers.

## Maintenance

- On every LeanGet release, update the version number (`vX.Y.Z`), changelog entry, feature list, and screenshots in `website/` (keep `docs/screenshots/` and `website/assets/` in sync).
- Keep all scripts and styles in external files (`app.js`, `styles.css`) — no inline `<script>`, `<style>`, or `style=""` attributes — so the strict CSP in `_headers` stays intact without brittle hashes.
- Verify no third-party requests, cookies, or `localStorage` usage are introduced (required by the privacy policy in `#datenschutz`).

## Cloudflare Pages setup (one-time, in the Cloudflare dashboard)

1. Workers & Pages → Create → Pages → Connect to Git.
2. Authorize GitHub and select the `rolarocka/LeanGet` repository.
3. Production branch: `main`.
4. Build command: none (leave empty).
5. Build output directory: `website`.
6. Deploy. Every later commit to `main` that touches this folder deploys automatically to https://leanget.pages.dev

The existing Direct Upload project `leanget` cannot be converted to a Git connection; create the Git-connected project fresh (same name after deleting the upload project, or a new name and reassign the domain).

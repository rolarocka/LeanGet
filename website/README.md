# LeanGet website

Static product website for LeanGet, deployed with Cloudflare Pages.

## Maintenance

- Edit `index.html` in this folder. It is a single self-contained file
  (inline CSS/JS, embedded images), bilingual EN/DE, with legal notice
  (Impressum) and privacy policy (Datenschutzerklärung) included.
- `_headers` forces `Content-Type: text/html; charset=utf-8` on Cloudflare
  Pages. Keep it.
- On every LeanGet release, update the version number, feature list and
  screenshots on the website in the same commit or right after.
- This `website/` folder is the only website source (the older `../site/`
  copy was removed); edit the site here only.

## Cloudflare Pages setup (one-time, in the Cloudflare dashboard)

1. Workers & Pages → Create → Pages → Connect to Git.
2. Authorize GitHub and select the `rolarocka/LeanGet` repository.
3. Production branch: `main`.
4. Build command: none (leave empty).
5. Build output directory: `website`.
6. Deploy. Every later commit to `main` that touches this folder deploys
   automatically to https://leanget.pages.dev

The existing Direct Upload project `leanget` cannot be converted to a Git
connection; create the Git-connected project fresh (same name after deleting
the upload project, or a new name and reassign the domain).

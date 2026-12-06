# Go-Live Checkliste (Vorbereitung — nichts davon ist ausgeführt)

Stand der Vorbereitung: 2026-12-06, Basis `3b63696` plus die unten gelisteten
Prep-Dateien und die Fixes aus dem externen Review vom 2026-12-06 (LG-001 bis LG-015)
im Arbeitsbaum. **Kein Schritt dieser Liste wurde ausgeführt**: Das Repo
bleibt vorerst privat (Owner: ~1 Woche ab 2026-12-06 bis zur Public-Entscheidung),
es gab keine Einreichung, keine Signierung, keinen Tag und kein Publish.

## Bereits verifiziert (lokal, reproduzierbar)

- Suite grün: Clippy `-D warnings`, 360 Lib- + 4 Main- + 9 Host- + 9 Integrations-
  Tests + `tests/crash_resume.rs`, Node-Tests ×4, Portable-Smoke (Full + Tray) Exit 0.
- Live-E2E gegen die echte App (Portable-Kopie + lokaler Range-Server): Ranged
  Download, Native-Host-Forward, Auto-Extract und Kill-mid-Write-Resume
  byte-identisch belegt (Details im Commit `b4737d4`).
- Setup-Exe gebaut und in `%USERPROFILE%\Downloads\LeanGet.App-0.1.7-win-Setup.exe`
  abgelegt; SHA-256 stimmt mit der `SHA256SUMS.txt` des Release-Laufs überein
  (`packaging/release-local.ps1` führt alle Checks + Scans + Smoke selbst aus).
- Pre-flight: `pwsh -File packaging\go-live-check.ps1` → 7 PASS, 4 erwartete WARN
  (uncommittete Prep-Dateien, Store-IDs `None`, Custody nicht eingetragen), 0 FAIL.
- Store-Paket gebaut: `pwsh -File packaging\build-extension-store-package.ps1`
  → `LeanGet-extension-0.1.7-store.zip` in `%TEMP%\leanget-extension-store\`
  (manifest.json an der Wurzel, ohne `key`, ohne `*.test.js`).
- `cargo audit`: Das direkte `zip` steht auf 9.9.0 (die `extract()`-Advisories
  des alten 2.6.1 sind damit für LeanGets eigene Kopie erledigt). Übrig bleibt
  das transitive `zip 8.6.0` über das gepinnte Velopack 1.2.161 - ausschließlich
  zu `ZipArchive::extract()` / `ZipStreamReader::extract()`, APIs, die LeanGet
  nie aufruft (manuelles begrenztes Kopieren in `archive.rs`/`remote_zip.rs`);
  in `.cargo/audit.toml` mit Begründung ignoriert. Der CI-Job
  `audit-dependencies` (rustsec/audit-check, SHA-gepinnt) nutzt dieselbe Datei
  und blockiert seit dem Review-Fix `build-windows` (und damit das Tag-Publish).

## Gate 1 — Repository public (Owner-"Go" erforderlich)

1. Parallel-Check vorher: `pwsh -File packaging\go-live-check.ps1` (0 FAIL) und
   `git status` sauber (Prep committet).
2. Sichtbarkeit umstellen: GitHub-UI (Settings → General → Danger Zone →
   Change visibility → Public) oder `gh repo edit rolarocka/LeanGet --visibility public`
   und den Warnhinweis bestätigen. **Nicht ohne ausdrückliches Owner-Go.**
3. Anonyme Verifikation (zweiglos, ohne Token):
   - `https://github.com/rolarocka/LeanGet/releases` → 200 statt 404
   - `https://github.com/rolarocka/LeanGet/releases/latest/download/releases.win.json` → 200
   - Setup-Asset unter `releases/latest/download/LeanGet.App-win-Setup.exe` → 200
4. Rollback jederzeit möglich: Sichtbarkeit wieder auf Private stellen.

## Gate 2 — LG-005: In-App-Update live beweisen (nach Gate 1)

In Windows Sandbox oder frischer VM (nie auf dem Owner-System, RUNBOOK-Fallen 1/2):

1. Setup der vorherigen Version installieren, App startet, Bridge-Schlüssel zeigen
   auf `…\current\`.
2. Neue Version releasen (Gate 7). In der installierten App:
   Settings → Updates → **Check** → **Download** → **Restart to update**.
   Erwartung: neue Version startet, `leanget.log` enthält `velopack:`-Zeilen,
   About zeigt die neue Version, HKCU-Bridge zeigt weiterhin auf `current\`,
   Extension lädt aus `…\current\extension`.
3. Quit-Apply separat: Update herunterladen, App normal beenden (nicht Restart),
   erneut starten → neue Version aktiv, Log-Zeile `velopack: update … applies after exit`.
4. Ergebnis (Versionen, Feed-URL, Log-Auszug, Bridge-Werte) in
   `docs/INSTALLER-PLAN.md` unter „Verification“ eintragen und die
   „still not recorded“-Notiz ersetzen.

## Gate 3 — Store-Listings (nach Gate 1)

1. Konten: Chrome Web Store (einmalig 5 USD), Edge Partner Center (kostenlos) —
   siehe `STORE-LISTING.md` §1.
2. Privacy-URL = öffentliche `PRIVACY.md` im Repo (wird erst mit Gate 1 erreichbar).
3. Paket neu bauen (nicht das alte Zip wiederverwenden):
   `pwsh -File packaging\build-extension-store-package.ps1`, dasselbe Zip in beide
   Stores hochladen, Texte/Begründungen aus `STORE-LISTING.md` §4 übernehmen.
4. **Vor** der ersten Einreichung: Ablageort des Manifest-Keys in `STORE-LISTING.md`
   §3 eintragen (nur der Ort, nie der Schlüssel selbst).
5. Nach Freigabe beider Listings: `CHROME_STORE_EXTENSION_ID` /
   `EDGE_STORE_EXTENSION_ID` in `src/io/native_host_reg.rs` setzen, Patch-Release
   (Gate 7), verifizieren: Native-Host-Manifest enthält beide IDs,
   „Set up in Chrome/Edge“ bietet den Store-Weg an.

## Gate 4 — Signing-Entscheid (durch LG-004 getriggert, braucht Owner-Zertifikat)

Befund: Velopack prüft den Feed-SHA-256 beim Download, LeanGet zusätzlich vor dem
Apply — schützt gegen Transport-/lokale Manipulation, nicht gegen einen
kompromittierten Feed+Release (kein Publisher-Anker).

Zwischenstand 2026-12-06: Die Ed25519-Feed-Signatur ist verdrahtet — `app_update.rs`
pinnt den öffentlichen Schlüssel, `releases.win.json` wird von `release-local.ps1`
und CI (Secret `LEANGET_FEED_SIGNING_KEY`) signiert und ohne gültige Signatur vom
Client verweigert. Authenticode für die Binaries selbst (SmartScreen) bleibt offen.
Optionen:

| Weg | Aufwand | Bemerkung |
|---|---|---|
| Azure Trusted Signing | Azure-Identitätsprüfung, laufende Kosten/Dimension | Bevorzugt von `vpk` über `--azureTrustedSignFile <metadata.json>` |
| OV-Code-Signing-Zertifikat | Kauf + Hardware-Token | Klassisch über `--signParams`/signtool |
| SignPath (Open Source) | Bewerbung/Review | Kostenlos für OSS, CI-Integration |

Verifizierte `vpk`-1.2.161-Flags (aus `vpk pack --help`):
`--signParams, -n <PARAMS>` (signtool-Parameter),
`--signTemplate <COMMAND>` (`{{file}}` wird ersetzt),
`--azureTrustedSignFile <PATH>` (Metadaten-JSON für Azure Trusted Signing).
Integration erst verdrahten, wenn ein Zertifikat existiert: in
`release-local.ps1` und `release.yml` hinter Env/Secret, danach
`Get-AuthenticodeSignature` → `Valid` inkl. Zeitstempel prüfen, SmartScreen-
Erwartung in README anpassen. Bis dahin bleibt Authenticode offen; der Feed ist
über die Ed25519-Signatur abgesichert (siehe Zwischenstand oben).

## Gate 5 — `zip`-9-Upgrade der direkten Dependency (erledigt 2026-12-06)

Erledigt: direkte Dependency auf `zip 9.9.0` gehoben. `zip` 9 verwirft
Windows-ungültige Komponenten (Device-Namen, ADS-Doppelpunkt) bereits in
`enclosed_name()`; `archive.rs` nutzt deshalb `entry.name()` roh und lässt die
bestehende `safe_archive_target`-Validierung/Sanitization allein entscheiden
(Traversal/Absolut/Prefix werden verworfen, Device-/ADS-Namen sanitized) —
die beiden Spike-Failing-Tests und die komplette Archiv-/RemoteZIP-Suite sind
damit grün. Verbleibend ignoriert in `.cargo/audit.toml` sind nur noch die
Advisories gegen den transitiv über das gepinnte Velopack 1.2.161 kommenden
`zip 8.6.0` (entpackt ausschließlich hash-verifizierte nupkgs); sie fallen mit
einem künftigen Velopack-Upgrade weg.

## Gate 6 — Icon-Provenance (Entscheid)

Ist-Zustand: `resources/icons/*.svg` sind handgeschriebene LeanGet-Pfade;
`resources/leanget.ico` (505 Byte) und `extension/icons/icon-{16,48,128}.png`
haben keine dokumentierte Herkunft (NOTICES §3, RUNBOOK §6). Optionen:
(a) so belassen und als Projekt-Artwork akzeptieren, (b) aus vorhandenen SVGs
neu generieren (PNGs + ICO aus einem SVG-Master). (b) ist ein eigener,
reviewter Change inkl. NOTICES-Update — vor der Store-Einreichung entscheiden.

## Gate 7 — Normaler Release danach (RUNBOOK §4)

Version in `Cargo.toml`, `extension/manifest.json`, `packaging/leanget.iss`
gleichziehen, CHANGELOG-`[Unreleased]` benennen, `go-live-check.ps1` ohne FAIL,
`release-local.ps1` oder Tag-Push (Actions), Feed anonym mit 200 prüfen,
In-App-Update aus der vorherigen Setup-Version gegenprüfen (Gate 2).

## Ausdrücklich gestoppt bis zum Go

Keine Sichtbarkeitsänderung, keine Store-Einreichung, kein Zertifikatkauf,
kein Tag, kein Publish, kein `workflow_dispatch` mit Release-Absicht.

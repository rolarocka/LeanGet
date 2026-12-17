# Go-Live Checkliste (Vorbereitung — öffentlicher Schalter und Einreichungen offen)

Stand der Vorbereitung: 2026-12-11, Basis `e6cebbf` (2026-12-09). Die Prep-Dateien
und die Fixes aus dem externen Review vom 2026-12-06 (LG-001 bis LG-015) sind
inzwischen committet. Ein Handy-Pass am 2026-12-11 hat die von hier ausführbaren
Punkte abgearbeitet: Gate 1 ist durch alle lokal prüfbaren Checks gelaufen (Stand
unten), Gate 3 wurde als Paket gebaut und verifiziert, Gate 4 hat eine
Signing-Weg-Entscheidung, und Gate 6 ist umgesetzt (Icons neu aus einem
SVG-Master generiert). **Nicht ausgeführt**: Sichtbarkeitswechsel (braucht das
ausdrückliche Owner-Go zum Public-Schalter; die Schätzung „~1 Woche ab
2026-12-06" landet um den 2026-12-13), keine Einreichung, kein Zertifikatkauf,
kein neuer Tag, kein Publish. Details: `HANDOFF-2026-12-11.md`, RUNBOOK §29.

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

> **Nachtrag 2026-12-15:** Der Public-Schalter wurde umgelegt (RUNBOOK §96): Sichtbarkeit
> `PUBLIC`, Release `v0.1.10` ist *Latest*, anonyme Checks 200 (Releases-Seite, Feed, Signatur,
> Setup, API latest). Gate 2 (In-App-Update in Windows Sandbox) bleibt offen.
>
> **Nachtrag 2026-12-17:** Das Repository wurde auf Owner-Wunsch wieder auf **PRIVATE** gestellt
> (`gh repo edit rolarocka/LeanGet --visibility private --accept-visibility-change-consequences`,
> RUNBOOK §101). Die anonymen Checks aus Schritt 3 sind damit nicht mehr erfüllbar,
> Release-Assets und Update-Feed sind für Dritte nicht abrufbar (der Update-Check in installierten
> Kopien endet mit 404, bis das Repo wieder öffentlich ist oder der Feed an einer öffentlichen
> Quelle liegt), und Gate 3 ist blockiert, solange keine öffentlich erreichbare Privacy-URL
> existiert (`STORE-LISTING.md`). Rollback: Sichtbarkeit wieder auf `public` stellen (Schritt 2).

Stand 2026-12-11 (Handy-Host, Äquivalente zu `go-live-check.ps1` gelaufen):
Branch `main`, Arbeitsbaum vor diesem Pass sauber, Versionen konsistent
(`0.1.7` in Cargo/manifest/ISS/CHANGELOG), keine Trailing-Whitespace-Funde in
getrackten Dateien, Secret-Scan ohne Treffer außer der Scan-Zeile selbst,
Personal-Data-Scan nur die bekannten Fixtures (`example.com`, synthetisches
`C:\Users\Test`), Autoren nur noreply-Adressen, einzige gelöschte Datei der
Historie `.github/workflows/pages.yml` (Site läuft über Cloudflare Pages).
Release `v0.1.7` ist publiziert (non-draft, non-prerelease) inkl.
`releases.win.json` und `.sig` — der anonyme Feed-Check nach dem
Sichtbarkeitswechsel sollte also ohne neues Release bestehen. Erwartete
WARNs bleiben: Store-IDs `None`, Custody nicht eingetragen; `vpk`- und
Downloads-Setup-Checks sind Windows-Checks und wurden hier nicht wiederholt.
Der Schalter selbst wurde in diesem Pass **nicht** umgelegt.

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

> **Nachtrag 2026-12-16 (RUNBOOK §§99, 100):** Die Windows-Sandbox-Läufe fanden zwei Blocker.
> Erstens beendete sich die App bei elevated Start (Sandbox-`WDAGUtilityAccount`, „Als
> Administrator ausführen“) nach dem Single-Instance-Claim mit Exit 1, weil die Discovery-Datei
> unter elevated Token der Administratoren-Gruppe gehört, der Owner-Check aber nur die
> TokenUser-SID prüfte — behoben in 0.1.12. Zweitens erzeugt Velopacks Delta-Pfad
> (`download_updates` → `Update.exe patch`) ein neu gepacktes Full-Paket, dessen Größe und
> SHA-256 sich vom publizierten Full-Paket unterscheiden; Leangets `pending_update.toml`
> speicherte den Feed-Digest des Full-Pakets und lehnte genau dieses Paket beim Apply ab —
> behoben in 0.1.13 (gemessener Digest des gestagten Pakets bei Delta-Strategie, Feed-Digest
> weiter Pflicht bei Full-Download).
>
> Belegt in frischer Sandbox: 0.1.12 startet elevated, Ping `app_version` 0.1.12, Feed/Delta
> anonym 200; 0.1.12 wird per 0.1.13-Delta gepatcht, die echte 0.1.12-App beendet sich mit
> `close_behavior = "quit"` per `WM_CLOSE` (Exit 0, `velopack: update 0.1.13 applies after
> exit`), danach `velopack: after-update 0.1.13`, Bridge auf `current\leanget-host.exe`,
> `sq.version` 0.1.13, exe/host-Hashes = Nupkg, 0.1.13 startet elevated und antwortet mit
> `app_version` 0.1.13. **Weiterhin offen (Gate 2):** der Klickpfad Settings → Updates →
> Check → Download → Restart to update selbst und der separate Restart-to-apply-Pfad über die
> UI. `pending_update.toml` wurde im Sandbox-Lauf mit dem Record geschrieben, den das
> gefixte `download()` erzeugt (unit-getestet), nicht durch einen Download-Klick.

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

Stand 2026-12-11: Das Store-Paket wurde äquivalent zum PowerShell-Skript gebaut
und verifiziert (Stage ohne `*.test.js`, Manifest ohne `key`, `manifest.json`
an der Zip-Wurzel, 12 Einträge, 15.808 Bytes,
SHA-256 `321ad5cef9b892998a77976deea84af06fa92d11f332957370988cbc90b414e0`).
Das Artefakt lag nur auf dem Handy-Host (`/tmp/opencode/leanget-extension-store/`)
und wird vor der Einreichung auf dem PC ohnehin neu gebaut (Schritt 3 unten).
Offen bleiben die Owner-Schritte: Konten, Custody-Eintrag (Schritt 4),
Einreichung beider Stores.

1. Konten: Chrome Web Store (einmalig 5 USD), Edge Partner Center (kostenlos) —
   siehe `STORE-LISTING.md` §1.
2. Privacy-URL = öffentlich erreichbare `PRIVACY.md` (die GitHub-Seite ist nur bei öffentlichem Repo erreichbar; seit 2026-12-17 ist das Repo privat, siehe Nachtrag Gate 1 — Alternative: öffentliche Privacy-Seite auf der Website).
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

Entscheidung 2026-12-11: Primärweg ist **SignPath (Open Source)** — kostenlos,
CI-integrierbar, passt zu GPL/public-Repo; Bewerbung erst nach Gate 1 möglich.
Fallback ist Azure Trusted Signing, falls SignPath-Ablehnung/Review scheitert.
OV-Zertifikat (Kauf + Hardware-Token) ist zurückgestellt. Verdrahtet wird
nichts, bevor ein Konto/Zertifikat existiert (siehe Text unter der Tabelle);
Owner-Aktion: SignPath-Bewerbung nach dem Public-Gang.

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

## Gate 6 — Icon-Provenance (entschieden und umgesetzt 2026-12-11)

Entscheidung: Variante (b), mit einem neuen App-Icon-SVG als Master
(die vorhandenen `resources/icons/*.svg` sind UI-Linienicons, kein
App-Icon-Master). Umgesetzt am 2026-12-11: `resources/icons/app-icon.svg`
handgeschrieben, `extension/icons/icon-{16,48,128}.png` und
`resources/leanget.ico` (weiter ein einzelnes 32×32-PNG-Frame) werden von
`packaging/gen_app_icons.py` (nur Python-stdlib) daraus generiert; die zwei
Farben des alten Icons (`#0a0c10`/`#38bdf8`) wurden übernommen, die Glyphe ist
bewusst nahezu identisch. Die alten, undokumentierten Binärdateien sind
ersetzt; Herkunft und Generator stehen in `THIRD_PARTY_NOTICES.md`. Visuell
an 16/48/128 px geprüft; der Windows-Build übernimmt die ICO beim nächsten
PC-Release-Lauf (Gate 7) unverändert über `leanget.rc`.

## Gate 7 — Normaler Release danach (RUNBOOK §4)

Version in `Cargo.toml`, `extension/manifest.json`
gleichziehen, CHANGELOG-`[Unreleased]` benennen, `go-live-check.ps1` ohne FAIL,
`release-local.ps1` oder Tag-Push (Actions), Feed anonym mit 200 prüfen,
In-App-Update aus der vorherigen Setup-Version gegenprüfen (Gate 2).

## Ausdrücklich gestoppt bis zum Go

Keine Sichtbarkeitsänderung, keine Store-Einreichung, kein Zertifikatkauf,
kein Tag, kein Publish, kein `workflow_dispatch` mit Release-Absicht.
Der Handy-Pass am 2026-12-11 hat daran nichts geändert: Gate-1-Checks, das
Store-Paket (Gate 3), die Signing-Entscheidung (Gate 4) und der Icon-Redraw
(Gate 6) sind Vorbereitung innerhalb dieser Liste, keine der gestoppten
Aktionen. Der Public-Schalter fällt erst mit dem ausdrücklichen Owner-Go.

# LeanGet — AIO Review 2026-12-12

Read-only Review (Windows-Desktop-Referenz), Version 0.1.7. Nur Funde dieses Projekts.
Keine Codeänderung, kein Commit. Prior Reviews/Handoffs/TODO-Funde wurden nicht als
Fundquelle benutzt; `RUNBOOK.md` wurde als Konventions-/Betriebsdokument gelesen, die
Funde unten stammen aus Code, Konfiguration und den ausgeführten Gates.

**Ergebnis: 29 Funde — 0× P1, 4× P2, 25× P3.**

**Umsetzung 2026-12-12 (VM, uncommitted):** alle 4 P2 und die unten abgehakten P3 sind umgesetzt; offen bleiben Browser-Private-Targets und Incognito-Persistenz (Produkt-/Protokollentscheidung), UNC-State-Parent (legitime Custom-Ordner vs. Probe-Schutz, Owner-Entscheidung), Fuzz-Targets (Nightly/cargo-fuzz, hier nicht verifizierbar) und Mini-View-DPI (Windows-Visualprüfung nötig). Sweep löscht Remote-ZIP-Tmp-Dateien nicht mehr per Namensmuster (kein Owner-Marker möglich). Gates siehe Bericht/Handoff.

Schwere: P1 = Datenverlust/Codeausführung ohne enge Vorbedingung, P2 = konkreter
Schaden unter plausiblen Bedingungen, P3 = begrenzter Schaden, Semantik-, Budget-
oder Härtungsthema.

## P2

- [x] **P2 — Extract-Staging wird rekursiv gelöscht, auch wenn es ein echter Nutzerordner ist**
  `src/core/archive.rs:420-431` (sowie `remove_staging_dir`, `src/core/archive.rs:392-401`)
  Szenario: Neben `bundle.zip` existiert ein vom Nutzer angelegter Ordner
  `bundle.leanget-extracting` mit Inhalt. Beim Auto-Extract wird er ohne Nachfrage
  per `remove_dir_all` gelöscht, weil der deterministische Name als „nur von uns
  erzeugt" angenommen wird. Gleiches auf dem Fehlerpfad nach Teil-Extraktion.
  Fix: Staging mit Zufallsname/GUID exklusiv per `create_new` anlegen; ein
  vorbestehendes Verzeichnis niemals rekursiv löschen; Ownership-Marker mit
  Zufallsinhalt prüfen, bevor gelöscht wird.

- [x] **P2 — Pending-Update ohne Digest-Record wird beim Quit automatisch angewendet**
  `src/core/app_update.rs:675-686`, `src/core/app_update.rs:839-851`,
  `src/core/app_update.rs:915-945`
  Szenario: Fehlt `pending_update.toml` (oder trägt der signierte Feed keine
  SHA-256, dann wird kein Record geschrieben), akzeptiert
  `verify_staged_package_with_record` das Paket allein aufgrund seiner Lesbarkeit.
  `apply_pending_on_exit` wendet ein im Velopack-Packages-Ordner liegendes,
  höher versioniertes `.nupkg` bei jedem normalen Quit an — ohne dass LeanGet es
  über den signierten Feed heruntergeladen oder der Nutzer es bestätigt hätte.
  Voraussetzung ist Schreibzugriff als derselbe Windows-User, aber der Pfad
  unterläuft genau die Feed-Trust-Garantie, die Ed25519-Signatur und
  Digest-Record aufbauen.
  Fix: Apply nur mit passendem Digest-Record; digestlose Feeds beim Download
  ablehnen; Legacy-Pakete einmalig gegen den signierten Feed revalidieren oder
  verwerfen und neu herunterladen. Kein Auto-Apply ohne Record.

- [x] **P2 — Stille Teil-Extraktion gilt als Erfolg, Archiv kann danach recycelt werden**
  `src/core/archive.rs:278-286`, `src/core/archive.rs:647-658`,
  `src/core/task.rs:768-773`
  Szenario: ZIP/TAR-Einträge mit ungültigem UTF-8-Namen, unsicherem Pfad,
  Symlink/Hardlink oder Nicht-Datei-Typ werden übersprungen (`continue`), die
  Extraktion meldet trotzdem Erfolg. Mit aktivem
  `recycle_archive_after_extract` wandert das Original in den Papierkorb, obwohl
  Einträge fehlen — der Nutzer sieht einen vollständigen Ordner, der keiner ist.
  Fix: Übersprungene Einträge zählen und zurückgeben, in der Row sichtbar
  machen („n Einträge übersprungen"), Recycle nur bei vollständiger Extraktion.

- [x] **P2 — No-IPC-Instanz arbeitet als zweite Primary auf demselben State**
  `src/main.rs:356-362`, `src/main.rs:391-411`
  Szenario: Scheitert Claim/Bind/GUID-Erzeugung, während eine echte Primary
  läuft, startet die zweite Instanz trotzdem mit Config/State-Laden, Engine, UI
  und optionalem CLI-Download. Nur Post-Processing-Resume und Artefakt-Sweep
  sind an `ipc_server.is_some()` gebunden. Zwei Prozesse schreiben dann
  denselben `state.toml` und dieselben Zielpfade (lost update, doppelte
  Downloads, Finalize-Kollisionen).
  Fix: Bei möglicher fremder Primary fail-closed (Fehlermeldung + Exit) oder
  expliziter Read-only-/No-Engine-Modus; No-IPC-Vollbetrieb nur, wenn
  nachweislich keine andere Instanz läuft.

## P3

- [ ] **P3 — Browser-ausgelöste Downloads auf private/Loopback-Ziele ohne Herkunftsunterscheidung**
  `src/core/http.rs:102-175`, `extension/background.js:217-252`
  Szenario: Die Engine akzeptiert HTTP/HTTPS auf localhost/LAN/Link-Local,
  egal ob manuell eingegeben oder von einer Website über die Extension
  ausgelöst. Die native App unterliegt nicht den Private-Network-Schranken des
  Browsers; eine Seite kann so GETs gegen interne HTTP-Dienste auslösen
  (Existenz-/Timing-Sondierung, GET-Seiteneffekte). Legitime LAN-Downloads
  sprechen gegen pauschales Blocken.
  Fix: Herkunft (Browser-Interception vs. manuell) durchreichen; private Ziele
  aus Browser-Herkunft warnen/blocken oder per Opt-in erlauben.

- [ ] **P3 — Incognito-Downloads werden persistent in der LeanGet-Historie**
  `extension/background.js:252`, `PRIVACY.md:60`
  Szenario: URL, Dateiname, Zielpfad und Referrer eines Incognito-Downloads
  landen in `state.toml` und überleben das Schließen des Incognito-Fensters.
  In `PRIVACY.md` dokumentiert, aber gegen die Erwartung, die „Incognito"
  erzeugt.
  Fix: Incognito-Herkunft übertragen und Row nicht persistieren, oder vor dem
  ersten Incognito-Handoff deutlich warnen/Opt-in einholen.

- [x] **P3 — Multi-Member-Gzip wird nur teilweise extrahiert**
  `src/core/archive.rs:8`, `src/core/archive.rs:688`
  Szenario: `GzDecoder` statt `MultiGzDecoder` liest nur den ersten
  Gzip-Member. Konkatenierte Member sind gültiges Gzip; spätere TAR-Inhalte
  fehlen still — zusammen mit Recycle-after-Extract ein Datenverlustpfad.
  Fix: `MultiGzDecoder` verwenden, Trailing-Data-/CRC-Verhalten testen.

- [x] **P3 — Extraktionsfehler nur im Log, Row endet als Erfolg**
  `src/core/task.rs:800-815`
  Szenario: Hash-Fehler werden auf der Row sichtbar (`sha256_error`),
  Extraktionsfehler nur per `diag::note`. Die Row endet `Completed` ohne
  sichtbaren Extraktionsstatus — Fake-Success.
  Fix: `extract_error` analog zu `sha256_error` persistieren und anzeigen.

- [x] **P3 — IPC-Batch über 200 Items wird still trunkiert**
  `src/io/ipc.rs:91`, `src/io/ipc.rs:966-988`
  Szenario: `sanitize_remote_command` schneidet per `.take(200)` ab. Sind die
  ersten Items erfolgreich, meldet der Handler OK, obwohl der Rest verloren
  ist (lost post). Die Extension splittet selbst, der Pipe-/Host-Vertrag ist
  trotzdem verlustbehaftet.
  Fix: >200 ablehnen oder Teilmenge plus verworfene Anzahl im Response melden.

- [ ] **P3 — Hostile State kann absoluten UNC-/System-Parent behalten**
  `src/config.rs:522-560`
  Szenario: Das Leaf wird sanitized, ein absoluter Parent ohne `..` bleibt
  beliebig — auch UNC-Freigabe oder Systemordner. Startup-Resume probt
  `target_path.is_file()` (SMB-Verbindung/Auth-Versuch), Finalize/Cancel/Delete
  schreiben/löschen dort. Same-User-Datei und Custom-Ordner sind legitim,
  daher P3.
  Fix: UNC-Parents aus dem State nicht automatisch proben; Parent gegen
  konfigurierte Wurzeln prüfen oder Bestätigung verlangen.

- [x] **P3 — IPC-Discovery-Fallback in geteiltem Temp**
  `src/io/ipc.rs:187-191`, `src/bin/leanget_host.rs:122-127`
  Szenario: Ohne `LOCALAPPDATA` wird `std::env::temp_dir()` benutzt — ein
  vorhersehbarer Pfad in geteiltem Temp (Squatting/Symlink/DoS), auch wenn
  Pipe-DACL und Image-Check den Payload schützen.
  Fix: Ohne `LOCALAPPDATA` fail-closed statt Temp-Fallback.

- [x] **P3 — 206-Response-Validator wird nicht gegen Meta geprüft**
  `src/core/ranged.rs:639-730`
  Szenario: Segment-Requests senden `If-Range`, prüfen aber ETag/Last-Modified
  der 206-Response nicht gegen die Meta. Ein nicht konformer Server kann eine
  geänderte Datei gleicher Größe als 206 liefern; alte und neue Bytes werden
  gespleißt. Die Probe schützt nur den Zeitpunkt vor Segmentstart.
  Fix: Response-Validator, falls vorhanden, strikt vergleichen; Content-Range-End
  zusätzlich gegen das angeforderte Ende prüfen (größeres Ende wird derzeit
  akzeptiert und nur durch Segment-Remaining abgeschnitten).

- [x] **P3 — Chunk-Größe nicht vor Pufferung begrenzt**
  `src/core/ranged.rs:731`, `src/core/ranged.rs:839`, `src/core/ranged.rs:1137`
  Szenario: Ranged und Single-Stream hängen den ganzen reqwest-Chunk an den
  256-KiB-Puffer, bevor die Flush-Schwelle greift. Bei bis zu 6 Downloads ×
  8 Segmenten hängt das Memory-Budget von der Transport-Chunkgröße ab.
  Fix: Chunk in Scheiben verarbeiten oder Puffer hart kappen.

- [x] **P3 — Claim-Marker kann fremde leere Datei als eigene ausweisen**
  `src/core/task.rs:1088-1095`
  Szenario: Existierendes 0-Byte-Target plus vorhandener `.leanget.claim`-Marker
  wird wiederverwendet und per Rename ersetzt. Marker ist eine leere Datei mit
  vorhersehbarem Namen; Altlast oder Same-User-Prozess kann ihn pflanzen.
  Fix: Marker mit nicht vorhersehbarem Inhalt/ID und State-Bindung, oder
  Platzhalter-Identität (File-ID) prüfen.

- [x] **P3 — Startup-Sweep löscht musterkonforme Nutzerdateien**
  `src/core/task.rs:862-890`
  Szenario: Älter als 1 Stunde werden `*.leanget.claim` und
  `<name>.tmp.<pid>.<seq>` im Download-Ordner ohne Nachfrage gelöscht
  (max. 4096 Einträge). Eine Nutzerdatei mit passendem Namen ist weg.
  Fix: Inhalt/Owner-Marker prüfen oder nur bekannte State-Ziele sweepen.

- [x] **P3 — Feed-Replay ohne Ablauf-/Monotonie-Schutz**
  `src/core/app_update.rs:190-223`
  Szenario: Ed25519 schützt die Integrität, aber der Feed trägt keinen
  Timestamp, keine Generation, keine Mindestversion. Ein alter signierter Feed
  kann erneut ausgeliefert werden; kein Downgrade unter die installierte
  Version (Velopack), aber ein Update auf eine ältere verwundbare Version
  oberhalb der aktuellen ist möglich, wenn neuere Fixes existieren.
  Fix: Signiertes `issued_at`/Expiry oder monotone Feed-Version in den
  signierten Bytes; Client speichert die höchste gesehene Version.

- [x] **P3 — Redirect-`Location` mit Userinfo wird nicht bereinigt**
  `src/core/http.rs:102-175`
  Szenario: Der manuelle Redirect-Follower entfernt Header cross-origin,
  bereinigt aber Userinfo in `next_url` nicht. `final_url` kann Credentials
  tragen und wird weiterverwendet; ob reqwest daraus Authorization erzeugt,
  ist nicht durch einen Test gepinnt.
  Fix: Userinfo in jedem Hop strippen (wie bei Ingestion) und Test ergänzen.

- [x] **P3 — MOTW-Fail-closed-Erweiterungsliste unvollständig**
  `src/io/atomic_fs.rs:406-420`
  Szenario: Fehlen u. a. `.msixbundle`, `.appxbundle`, `.application`, `.xbap`,
  `.gadget`, `.scf`, `.shb`, `.sct`, `.wsc`, `.dotm`, `.xltm`, `.potm`, `.mde`,
  `.ade`, `.xll`. Relevant, wenn MOTW auf Nicht-NTFS/fehlgeschlagenem ADS nicht
  gesetzt werden kann: solche Dateien werden ohne Mark publiziert statt
  fail-closed.
  Fix: Liste gegen Windows-SmartScreen-/ShellExecute-Typen verifizieren und
  vervollständigen; Testliste mitziehen.

- [x] **P3 — Remote-ZIP: Local Header nicht gegen Central Directory abgeglichen**
  `src/core/remote_zip.rs:255-308`, `src/core/remote_zip.rs:702-713`
  Szenario: Name, Methode und Flags des Local Header werden nicht gegen den
  CD-Eintrag geprüft. CRC schützt den Inhalt, ein inkonsistentes Archiv kann
  aber falsch interpretiert werden.
  Fix: Local-Header-Felder gegen CD validieren, bei Abweichung ablehnen.

- [x] **P3 — Remote-ZIP: CP437-/Legacy-Dateinamen als UTF-8-lossy**
  `src/core/remote_zip.rs:284`
  Szenario: ZIP-Flag Bit 11 (UTF-8) wird nicht ausgewertet; Legacy-Namen
  werden verstümmelt, Kollisionen nur dedupliziert.
  Fix: Bit 11 auswerten, sonst CP437 dekodieren.

- [x] **P3 — Alt-Bypass ist global statt klick-/tabgebunden**
  `extension/background.js:20`, `extension/background.js:315`
  Szenario: Jeder trusted Alt-Click setzt `altBypassUntil = now + 3000`. Ein
  Download in anderem Tab/Fenster innerhalb von 3 s wird ebenfalls nicht
  intercepted; umgekehrt kann ein fremder Download den Bypass verbrauchen.
  Fix: Bypass an Tab/URL/Zeitfenster des Klicks binden.

- [x] **P3 — Clipboard-Poll hält vollen Clipboard-Text unbegrenzt im Speicher**
  `src/ui/main_view.rs:39-43`, `src/ui/main_view.rs:857-864`
  Szenario: Alle 500 ms (aktiv) bzw. 2 s (inaktiv) wird der Clipboard-Text
  gelesen und als `last_clipboard_text` vollständig behalten — auch große oder
  sensible Inhalte, obwohl nur URL-/Hash-Erkennung gebraucht wird.
  Fix: Länge kappen und/oder nur Hash + erkannten Kandidaten behalten.

- [x] **P3 — Legal-Notices in vorhersehbarem Temp-Verzeichnis**
  `src/ui/legal.rs:21-28`
  Szenario: `%TEMP%\LeanGet-notices` ist vorhersehbar; `write_atomic` folgt
  einem gepflanzten Junction im Parent, die Datei wird danach per ShellExecute
  geöffnet. Same-User-Voraussetzung, daher P3.
  Fix: Zufalls-Unterverzeichnis per `create_new` oder AppData statt Temp.

- [x] **P3 — Native-Host-Manifest wird unbegrenzt gelesen**
  `src/io/native_host_reg.rs:242-243`
  Szenario: `manifest_targets_host` liest `leanget-host.json` per `fs::read`
  ohne Cap. Eine riesige Datei in `%APPDATA%\LeanGet` wird komplett in den
  Speicher geladen, sobald der Status geprüft wird.
  Fix: Bounded Read wie bei Config/State (z. B. 64 KiB).

- [x] **P3 — Eintragszahl in State/Config nur durch 16 MiB begrenzt**
  `src/config.rs:425-434`, `src/config.rs:583-634`
  Szenario: Sehr viele kleine Items/Site-Rules sind möglich; Snapshot,
  Persistenz, UI-Filter und Duplicate-Checks sind teilweise O(n) oder O(n²).
  Kein explizites Item-/Rule-Limit.
  Fix: Explizite Caps beim Laden und in der UI, Überschuss sichtbar verwerfen.

- [x] **P3 — „~0 VRAM" im Tray ist eine ungemessene Behauptung**
  `README.md:132`, `src/main.rs:758`
  Szenario: Tray zerstört das GPUI-Fenster, aber ein gemessener
  GPU-Speicherwert liegt in keinem Gate vor. Die Zahl steht trotzdem in
  README und Code-Kommentar (fake value).
  Fix: Auf Windows messen (Task Manager/GPU-Speicher vor/nach Tray) und Wert
  mit Bedingungen dokumentieren, oder Formulierung abschwächen.

- [ ] **P3 — Keine Fuzz-Targets für die Parser-Oberfläche**
  `tests/` (nur `crash_resume.rs`, `remote_zip_ranges.rs`), kein `fuzz/`
  Szenario: ZIP-CD-Parser, Content-Disposition, Log-Redaction, IPC-Framing,
  Filename-Sanitizing und TAR/ZIP-Extraktion parsen fremde Bytes ohne
  Fuzzing; Host-Tests decken nur handgeschriebene Fälle ab.
  Fix: `cargo-fuzz`-Targets für mindestens Remote-ZIP-CD, Archive-Extraktion
  und Log-Redaction; Korpus aus bestehenden Testfällen seeden.

- [x] **P3 — CI: `contents: write` gilt auch für den Audit-Job, Toolchain ungepinnt**
  `.github/workflows/release.yml:9-10`, `.github/workflows/release.yml:38-43`
  Szenario: Die Top-Level-Permission gibt jedem Job Schreibrechte, auch dem
  reinen Dependency-Audit. Actions sind per SHA gepinnt, die Rust-Toolchain
  ist aber floating `stable` — Release-Builds sind nicht reproduzierbar
  gepinnt. `workflow_dispatch` läuft mit dem Feed-Signing-Secret im
  Packaging-Schritt, publiziert aber nichts.
  Fix: Permissions pro Job minimieren (`contents: read` für Audit),
  Toolchain-Version pinnen, Secret nur im Tag-Pfad bereitstellen.

- [ ] **P3 — Mini-View-DPI: `scale_factor().max(1.0)` und einmalige Konfiguration**
  `src/ui/mini_view.rs:266-274`, `src/ui/mini_view.rs:1185`
  Szenario: Skalierung unter 100 % wird auf 1.0 geklemmt; die native
  Fensterkonfiguration läuft einmal (`configured`-Flag), ein Monitorwechsel
  mit anderer DPI re-klemmt die gespeicherte physische Position nicht erneut.
  GPUI selbst ist PerMonitorV2 (`resources/leanget.manifest.xml:5`), der
  Mini-View-Sonderpfad ist es nur teilweise.
  Fix: Echten Scale-Faktor verwenden, bei DPI-/Monitorwechsel neu klemmen,
  auf Windows mit 100/125/150/200 % und Monitorwechsel verifizieren.

## Phasen R0–R9 (Kurzbefund)

- **R0 Detection:** Rust 2024, GPUI 0.2.2, Tokio, reqwest/rustls; zwei Binaries
  (`leanget.exe`, `leanget-host.exe`), MV3-Extension über Native Messaging →
  Named Pipe → Engine. Version 0.1.7 konsistent in `Cargo.toml`,
  Extension-Manifest, `packaging/leanget.iss`. Kein `DESIGN.md`/`SECURITY.md`
  im Root; kein `.git` im synchronisierten Repo (keine Commit-ID prüfbar).
- **R1 Pfade:** Startup (Velopack-Hooks vor IPC/Config/UI, Single-Instance per
  GUID-Pipe + `create_new`-Claim, Forwarding mit 5-s-Deadline), IPC/Bridge →
  Engine → Finalize (`.leanget.part`/`.meta`, Validator-/`If-Range`-Logik,
  `create_new`-Claim, MOTW vor Rename), Archive-Extraktion (Staging + Rename),
  Persistenz (atomare Writes, DPAPI für Proxy-Credentials/Referrer), Update
  (Ed25519-Feed, Digest-Record, Apply nach Shutdown), Shutdown (Gates,
  bounded Waits, Pipe-Release zuletzt). Schwachstellen: P2-Funde oben.
- **R2 Semantik:** Queue/Retry/Throttle, Dedup unter Lock, Batch-Hold gegen
  O(n²)-Snapshots, ID-Exhaustion behandelt. Abweichungen: Teil-Extraktion als
  Erfolg, Extraktionsfehler unsichtbar, IPC-Trunkierung, Alt-Bypass global,
  Site-Rule-Subfolder wird still auf ein Leaf reduziert
  (`src/core/engine.rs:2419-2421`, kein Escape, aber stille Umbenennung).
- **R3 Boundary Safety:** `unsafe` nur in `src/io/` plus dokumentierter
  Ausnahme `src/bin/leanget_host.rs`, durchgehend mit `SAFETY`-Kommentaren
  (109 `unsafe`-Stellen gezählt). Handle/COM-RAII (Token, CoTaskMem, DPAPI-
  Blob, Registry-Keys), HRESULT-/Win32-Fehler geprüft, Tray-UTF-16-Trunkierung
  surrogate-sicher (`src/io/win32_tray.rs:724-740`), Manifest
  `PerMonitorV2` + `longPathAware=true`, statische CRT,
  `/DEPENDENTLOADFLAG:0x800`. Kein Handle-Leak gefunden (Menü/Timer/Icon/
  Fenster werden zerstört bzw. sind prozesslebenslang).
- **R4 UI-Thread/Async/Generation:** Shell-Aktionen auf Hintergrund-Threads,
  Persistenz debounced off-UI, ZIP-Preview mit Request-ID gegen stale
  Ergebnisse (`src/ui/zip_preview.rs:121-141`), Delete-/Clear-/Size-Epochen
  gegen stale Timer, Ticker mit `MissedTickBehavior::Delay`. Kein stale-async-
  Fund; Restrisiko Clipboard-Poll (P3).
- **R5 Budgets statisch:** Caps u. a. Config/State 16 MiB, IPC/Native-Message
  256 KiB, Batch 200, Archive 50.000 Entries/16 GiB, Remote-ZIP CD 8 MiB/
  10.000 Entries/Entry 512 MiB, Update-Feed 1 MiB/Paket 128 MiB, Log 256 KiB,
  Sweeps 4096/2048 Einträge. Lücken: Chunk-Pufferung, Eintragszahl,
  Manifest-Read, Clipboard-Text (je P3).
- **R6 Threats:** Traversal/UNC/Reparse weitgehend abgewehrt (Sanitizing,
  `open_no_reparse`, Junction-Checks, `create_new` statt Folgen), Command-
  Quoting geprüft (Autostart-Exe gequotet, Host startet nur Sibling ohne
  Argumente, Browser-Launch ohne Shell), Archive-Escape abgewehrt (Links
  übersprungen, Zielpfad max. 1024 UTF-16-Units/Tiefe 64), Registry nur HKCU
  und opt-in, Single-Instance mit DACL (User+SYSTEM+Admins) und
  SID-/Image-Prüfung, Update-Feed Ed25519-signiert, Secrets redigiert
  (`src/core/log_redact.rs`, DPAPI, Cookies/Userinfo nie persistiert), keine
  Telemetrie (kein Phone-home; Update-Check nur manuell). Restrisiken: P2/P3
  oben, v. a. Update-Apply ohne Record, private Ziele, Incognito-Persistenz.
- **R7 DPI/Keyboard/Sprachen:** PerMonitorV2-Manifest, Mini-View mit
  Scale-Faktor (P3), Tab/Shift-Tab-Fokus, Aktivierungstasten, Text-Input mit
  IME-Marked-Range (`src/ui/text_input.rs:449-517`). UI nur Englisch
  (`extension/popup.html:2` `lang="en"`), keine Lokalisierung — Produkt-
  entscheidung, kein eigener Fund.
- **R8 Host-Test-Ehrlichkeit/Fuzz:** Umfangreiche Unit-/Integrationstests
  (~450 Testfunktionen gezählt), Extension-Tests laufen auf Linux. Aber:
  Windows-Verhalten (DACL, Tray, MOTW/ADS, DPAPI, Velopack-Apply, DPI) ist
  durch Host-Tests nicht beweisbar und wurde hier nicht ausgeführt; keine
  Fuzz-Targets (P3).
- **R9 Version/Notices/CI:** Version 0.1.7 an allen geprüften Stellen gleich;
  `THIRD_PARTY_LICENSES.txt` per Generator-Check identisch (475 Crates,
  281 Texte, 18 ohne Lizenzdatei, davon 2 non-MIT — im Generator als Warnung
  ausgewiesen); Release-Workflow mit SHA-gepinnten Actions, Tag-/Versions-/
  Velopack-Pin-Gates, Asset-Immutabilität, Feed-Signatur Pflicht. Lücken:
  Job-Permissions/Toolchain-Pin (P3), keine Authenticode-Signatur der
  Binaries (dokumentierte Owner-Entscheidung, SmartScreen-Prompt möglich).

## Die 12 Fragen

1. **Stale async?** Kein Fund. ZIP-Preview-Request-IDs, Delete-/Clear-/Size-
   Epochen, Shutdown-/Power-/Final-Flush-Gates an Commit-Punkten und
   Lost-Wake-Recheck im Ticker decken die geprüften Pfade ab.
2. **Lost post?** Ja, begrenzt: IPC-Batch >200 wird still trunkiert und als
   OK gemeldet (P3). Extension-seitiges Splitting verhindert das im Normalweg.
3. **Hostile on-disk state?** Weitgehend abgewehrt (16-MiB-Cap, `.corrupt`-
   Backups ohne Überschreiben, Re-Sanitizing, Part/Meta aus Target abgeleitet,
   doppelte IDs entfernt, Cookies/Userinfo nie serialisiert). Rest: absoluter
   UNC-/System-Parent bleibt (P3), Eintragszahl unbegrenzt (P3).
4. **Path escape?** Kein Escape gefunden. Traversal/Root/Prefix/Parent werden
   abgelehnt, Komponenten Windows-sanitized (Device-Namen/ADS/Bidi), Zielpfad
   längen-/tiefenbegrenzt. TOCTOU-Junction-Races bleiben theoretisch
   (Same-User), `create_dir_all_checked` prüft vor dem Anlegen.
5. **Handle leak?** Keiner gefunden. Token/COM/DPAPI/Registry/Menu/Timer/
   Fenster haben RAII bzw. explizite Close-/Destroy-Pfade; Tray-Icon ist
   prozesslebenslang.
6. **Extraction escape?** Kein Escape gefunden. Symlinks/Hardlinks werden
   übersprungen, Staging + Rename, Dateien `create_new`, MOTW vor Schreiben,
   ausführbare Dateien bei MOTW-Fehler fail-closed. Aber: Teil-Extraktion als
   Erfolg (P2), Multi-Member-Gzip (P3), MOTW-Listenlücken (P3).
7. **Destructive wrong target?** Ja: Extract-Staging-Rekursivlöschung (P2),
   Claim-Marker-Wiederverwendung fremder leerer Datei (P3), Sweep
   musterkonformer Nutzerdateien (P3).
8. **Fake values?** „~0 VRAM" ungemessen (P3); Extraktionsfehler unsichtbar
   bei `Completed`-Row (P3); Teil-Extraktion als Vollerfolg (P2). Keine
   Platzhalter-/Demo-Daten in der UI gefunden.
9. **DPI?** Manifest PerMonitorV2 + longPathAware; GPUI skaliert. Mini-View
   klemmt Scale auf ≥1.0 und konfiguriert nativ nur einmal (P3). Auf Windows
   nicht verifiziert (siehe Frage 11).
10. **Gates?** Siehe Tabelle unten. Linux-Cargo-Gates sind wegen der
    GPUI-Abhängigkeit `xattr` nicht ausführbar; Windows-GNU-Clippy ist grün,
    Test-Links scheitern am fehlenden MinGW-Linker. Das ist eine
    Umgebungsgrenze, kein Produktfehler — aber auch kein bestandener
    Windows-Testlauf.
11. **Windows verifiziert?** Nein, in diesem Review nicht. Kein GUI-,
    Release-, Benchmark- oder Wine-Lauf (per Auftrag ausgeschlossen).
    `docs/WINDOWS-VERIFICATION.md` dokumentiert Teilprüfungen vom 2026-12-09
    (Tray, IPC-DACL, Sweep); Update-Apply, Installer, DPI-Visuals und
    Browser-Handoff bleiben dort offen und wurden hier nicht nachgeholt.
12. **Update unsigned/downgrade?** Feed: unsigned/forged wird fail-closed
    abgelehnt (Ed25519, gepinnter Key, exakte Feed-Bytes). Paket: mit
    Digest-Record wird vor Apply erneut gehasht; ohne Record wird trotzdem
    angewendet, auch automatisch beim Quit (P2). Downgrade unter die
    installierte Version ist durch Velopack ausgeschlossen; Feed-Replay auf
    eine ältere Version oberhalb der aktuellen ist möglich (P3). Binaries
    sind nicht Authenticode-signiert (dokumentiert).

## Gates (ausgeführt)

| Gate | Befehl | Ergebnis |
|---|---|---|
| Node-Extension-Tests | `node extension/batch.test.js` u. a. (5 Suiten) | PASS (200 Items → 3 Nachrichten ≤ 262.144 Bytes) |
| Cargo-Test Linux | `cargo test --locked` | Exit 101 — `xattr 0.2.3` via GPUI: `cannot find value ENOATTR`; Linux kein Ziel |
| Cargo-Clippy Linux | `cargo clippy --locked --all-targets -- -D warnings` | Exit 101 — gleiche `xattr`-Ursache |
| Cargo-Clippy Windows-GNU | `cargo clippy --locked --all-targets --target x86_64-pc-windows-gnu -- -D warnings` | PASS, keine eigenen Warnungen (nur Future-Incompat-Notiz `proc-macro-error2`) |
| Cargo-Test-Kompilierung Windows-GNU | `cargo test --locked --target x86_64-pc-windows-gnu --no-run` | Exit 101 — `x86_64-w64-mingw32-gcc` fehlt; Link-Stufe erreicht, keine Ausführung |
| Third-Party-Notices | `cargo metadata --locked --filter-platform x86_64-pc-windows-msvc` + `packaging/gen-third-party-licenses.js` nach `/tmp`, `cmp` | Identisch mit `THIRD_PARTY_LICENSES.txt` (475 Crates, 281 Texte, 18 ohne Lizenzdatei, 753 KiB) |
| Whitespace (Ersatz ohne Git) | `grep -rnI -E '[[:blank:]]+$'` ohne `target/` | Keine Treffer |
| Format | `cargo fmt --check` | Nicht ausführbar — `rustfmt` in der Linux-Toolchain nicht installiert; in CI advisory (`continue-on-error`) |

Nicht ausgeführt (per Auftrag): Release-Builds, GUI, Benchmarks, Wine,
Windows-Laufzeitprüfungen.

## Residual Risks / nicht geprüft

- Echtes Windows-Verhalten: Pipe-DACL unter zweitem User, Tray-Visuals,
  MOTW/ADS auf NTFS vs. FAT32/exFAT, DPAPI-Roundtrip, Velopack-Install/
  Update/Apply, DPI-Monitorwechsel, IME/CJK-Eingabe, Shell-Erweiterungen.
- Velopack-Interna über die geprüfte 1.2.161-Checksum-/Pending-Semantik
  hinaus; Inno-Setup-Pfad (`packaging/leanget.iss`, per-user, `lowest`)
  nur statisch gelesen.
- Site (`site/`) nur oberflächlich; keine Live-Prüfung von GitHub-Releases,
  Store-Listings oder Extension-Store-Paketen.
- Same-User-Angreifer mit Schreibzugriff auf Profil/Download-Ordner ist an
  mehreren Stellen (Update-Paket, Claim-Marker, Junctions) die
  Voraussetzung der P3-Funde; gegen einen solchen Angreifer ist die App
  nicht gehärtet und erhebt diesen Anspruch auch nicht.

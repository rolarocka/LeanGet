# LeanGet P3-Backlog aus dem Review-Board (Stand 620955f)

Quelle: unabhängiges Review-Board R0–R10 (2026-12-14). Der vollständige Bericht mit Evidenz,
Impact, Trigger, kleinster Korrektur, Abnahme und Aufwand je Befund liegt als Datei an Orca-Item 81
(`leanget-review-board-620955f.md`); die Kurzliste hier ist die Arbeitsliste im Repo.

**Status 2026-12-14 (Welle 7):** 35 von 36 gefixt/abgedeckt (Wellen 1–7 + AIO LG-001..LG-004,
PC-Gate siehe RUNBOOK §84); 1 akzeptiertes Risiko (RB-04, unten begründet).
Gefixt: RB-03, RB-05, RB-06, RB-07, RB-08, RB-09, RB-10, RB-11, RB-12, RB-13, RB-14, RB-15, RB-16,
RB-17, RB-18, RB-20, RB-21, RB-22, RB-23, RB-24, RB-25, RB-26, RB-27, RB-28, RB-29 (bereits durch
LG-003 erledigt, hier nur nachgetragen), RB-30, RB-31, RB-32, RB-33, RB-34, RB-35, RB-36, RB-37, RB-38,
RB-39; UI-A1/A3/A4 erledigt.

Kein Befund darf ohne Entscheidung verschwinden: entweder gefixt (Test/Nachweis) oder explizit
als akzeptiertes Risiko mit Begründung geschlossen.

## Security / Windows-IO (10)

| ID | Kurz | Anker |
|---|---|---|
| RB-03 | Tray-Fenster gehorcht unauthentifizierten `WM_CLOSE`/`WM_APP`-Nachrichten | `src/io/win32_tray.rs:30-33,602-629` |
| RB-04 | Pipe-Peer-Identität ist Image-Pfad-String + PID-Reuse-Fenster | `src/io/ipc.rs:280-300,554-575` |
| RB-05 | Lesepfade folgen Symlinks/Junctions, Schreibpfade nicht | `src/io/atomic_fs.rs:158-169` |
| RB-06 | Discovery-Datei erbt ACL, Owner wird beim Lesen nicht geprüft | `src/io/ipc.rs:203-241` |
| RB-07 | `sweep_stale_tmp_files` löscht nach Namensmuster im Zielordner | `src/io/atomic_fs.rs:114-151` |
| RB-08 | `write_atomic` ersetzt Ziel-ACL/Attribute/Streams (kein `ReplaceFileW`) | `src/io/atomic_fs.rs:322-397` |
| RB-09 | DPAPI ohne App-Entropie | `src/io/dpapi.rs:40-74` |
| RB-10 | Browser-Start vertraut HKCU-`App Paths` | `src/io/native_host_reg.rs:67-98` |
| RB-11 | MOTW wird per Pfad nach der Handle-Prüfung geschrieben | `src/io/atomic_fs.rs:423-457`; `src/core/task.rs:1011-1067` |
| RB-12 | Stale-Claim über mtime-Granularität → Split-Brain | `src/io/ipc.rs:358-379`; `src/main.rs:143-157` |

## Engine / Lifecycle (7)

| ID | Kurz | Anker |
|---|---|---|
| RB-13 | Pipe-Trust-Gate doppelt (App + Host), kann driften | `src/io/ipc.rs:266-322,516-595`; `src/bin/leanget_host.rs:153-191,235` |
| RB-14 | `cancel_remove`-Rennen lässt `.part`/`.meta`/Claim liegen | `src/core/task.rs:155-176`; `src/core/engine.rs:1849-1868` |
| RB-15 | Post-Processing-Erfolg vor Crash nicht persistiert → doppelter Ordner | `src/core/task.rs:630-639,771-802` |
| RB-16 | Aufgeben nach `MAX_POST_PROCESSING_RESUMES` ist still | `src/core/engine.rs:549-553` |
| RB-17 | 0-Byte-Crash-Platzhalter blockiert den eigenen Namen | `src/core/task.rs:1105-1117,920-941,1144-1155` |
| RB-18 | `segments_form_partition`-Kommentar verspricht mehr als der Check | `src/core/model.rs:79-116` |
| RB-39 | Site-Rule-Unterordner wird still auf das letzte Pfadsegment reduziert | `src/core/engine.rs:2443-2448` |

## Transfer / HTTP (5)

| ID | Kurz | Anker |
|---|---|---|
| RB-20 | HEAD/GET-Total-Konflikt beim Frischstart = Endlosschleife ohne Fallback | `src/core/ranged.rs:775-781`; `src/core/task.rs:417-430` |
| RB-21 | Retry-Budget wird bei Fortschritt nie zurückgesetzt | `src/core/ranged.rs:461-463,966-978` |
| RB-22 | Resume verwirft Teildaten, wenn HEAD `Accept-Ranges` verschweigt | `src/core/http.rs:674-694`; `src/core/task.rs:398-417` |
| RB-23 | `attachment` als Substring statt Token im Content-Disposition | `src/core/http.rs:680-682,753-755` |
| RB-24 | 206 ohne gesendeten Validator hebt die Änderungserkennung aus | `src/core/ranged.rs:31-48,763-774` |

## UI (4)

| ID | Kurz | Anker |
|---|---|---|
| RB-25 | Clipboard wird synchron auf dem UI-Thread gelesen | `src/ui/main_view.rs:947-958`; Timer `:784-799` |
| RB-26 | Drag-and-drop von `.url` macht Datei-IO auf dem UI-Thread | `src/ui/main_view.rs:1573-1576`; `src/ui/mod.rs:396-425` |
| RB-27 | Mini-View weckt jede Sekunde und klont die ganze Config | `src/ui/mini_view.rs:163-179`; `src/ui/mod.rs:249-256` |
| RB-37 | Mini-View klemmt Scale auf ≥1.0, native Konfiguration nur einmal | `src/ui/mini_view.rs:263-270,1185` |

## Release / Tests / Doku (10)

| ID | Kurz | Anker |
|---|---|---|
| RB-28 | Totes Inno-Setup-Skript hängt im Versions-Gate | `packaging/leanget.iss:2`; `.github/workflows/release.yml:73-77` |
| RB-29 | `contents: write` umfasst Build/Test/Sign im selben Job | `.github/workflows/release.yml:29-36,130-138,220-224` |
| RB-30 | Zweiter, nicht auditierter Lockfile-Graph (`velopack-spike`) | `packaging/velopack-spike/Cargo.toml:1-13` |
| RB-31 | PRIVACY.md nennt einen Notices-Pfad, den der Code nie erzeugt | `PRIVACY.md:67` vs. `src/ui/legal.rs:30-40` |
| RB-32 | Second-Instance-Forwarding ist ungetestet | `src/main.rs:118-245` |
| RB-33 | Extension-Worker/Popup sind ungetestet | `extension/background.js:77-137,203-373` |
| RB-34 | THIRD_PARTY_NOTICES driftet (serde_json 1.0.154 vs. Lock 1.0.157) | `THIRD_PARTY_NOTICES.md:23` |
| RB-35 | Browser-Downloads erreichen LAN-/Loopback-Ziele ohne Herkunftsunterscheidung | `extension/background.js:203-271`; `src/core/http.rs:102-179` |
| RB-36 | Hostile State behält absoluten UNC-/System-Parent | `src/config.rs:537-573` |
| RB-38 | Keine Fuzz-Targets für die Parser-Oberfläche | kein `fuzz/` |

## Vorgeschlagene Reihenfolge (aus dem Bericht, Waves 1–3)

1. **Welle 1 (Tage):** RB-20, RB-21, RB-22, RB-23, RB-03, RB-05, RB-07, RB-09, RB-12, RB-31,
   RB-14, RB-15, RB-16, RB-17, RB-39, RB-35, RB-25, RB-26, RB-27, RB-28, RB-29, RB-30.
2. **Welle 2 (Wochen):** RB-04, RB-11, RB-06, RB-08, RB-24, RB-18, RB-32, RB-33, RB-38,
   RB-36, RB-37, RB-13.
3. **Welle 3 (Quartal):** öffentliches Repo/Feed, Store-IDs, A11y, Windows-Perf-Baseline,
   Binary-Signierung.

## Akzeptierte Risiken (nicht als Fix zählen)

- **RB-01** (P2): Extension-`cookies`-Grant über alle Hosts — Entscheidung 2026-12-14:
  akzeptiert, dokumentieren; Revisit vor Store-Listung / Chromium-Auflage / XSS-Fund.
- **RB-01b** (Vorlauf, `state.toml`-Zeilen-URL im Klartext): dokumentiertes akzeptiertes Risiko
  (RUNBOOK §69.0b), `.meta` ist DPAPI-versiegelt.
- **Incognito-Persistenz**: in `PRIVACY.md:61` offengelegt, Produktentscheidung.
- **RB-04** (Pipe-Peer-Identität über PID + Image-Pfad): akzeptiertes Restrisiko (2026-12-14).
  Windows-Named-Pipes liefern nur die Peer-PID (`GetNamedPipeClientProcessId` /
  `GetNamedPipeServerProcessId`), kein Peer-Prozess-Handle. Der Trust-Check öffnet die PID,
  prüft Token-SID (gleicher Benutzer) und exakten Image-Pfad; Pipe-Name (GUID), Pipe-DACL und
  Discovery-Datei-ACL/Owner begrenzen den Angreifer auf den gleichen Benutzer. Das verbleibende
  Fenster (Prozessende + PID-Reuse zwischen PID-Abfrage und `OpenProcess`, während ein
  dupliziertes Pipe-Handle die Verbindung offen hält) erfordert lokale Codeausführung als
  dieser Benutzer und wird für das Single-User-Desktop-Bedrohungsmodell akzeptiert
  (Kommentar in `src/io/ipc.rs` / `src/io/ipc_trust.rs`). Revisit bei Mehrmandanten-/
  Dienst-Szenario oder wenn Windows eine handle-basierte Peer-Identität anbietet.
- **RB-38** (fortlaufendes Coverage-Fuzzing): als festes Gate durch den deterministischen
  Mutations-Harness `tests/parser_fuzz.rs` plus `extraction_survives_mutated_zip_and_tar_corpus`
  abgedeckt (Filename/Content-Disposition, Remote-ZIP-EOCD/CD/Local-Header, Log-Redaction,
  IPC-JSON/Framing, ZIP/TAR-Extraktion; xorshift, reproduzierbar, ohne neue Dependency).
  Echte libFuzzer/cargo-fuzz-Ziele bleiben offen (nightly + zweites Manifest/Lockfile würden
  RB-30 widersprechen); Revisit, wenn eine Fuzzing-Pipeline mit eigenem CI-Job freigegeben ist.

## Zusätzliche UI-Audit-Punkte (PC, 2026-12-14)

| ID | Kurz | Status |
|---|---|---|
| UI-A1 | `is_portable_mode()` pro Render-Frame; `SettingsView::portable_mode` cached beim Bau | Welle 2 |
| UI-A2 | `.url`-Drop liest Dateien (bis 64 KiB je Datei) auf dem UI-Thread — identisch mit RB-26 | Welle 2 |
| UI-A3 | „Open Extension Folder“ ruft `extension_folder_path()` (current_exe + Probes) vor dem Offload | Welle 2 |
| UI-A4 | deferred: `theme.rs` 1-s-TTL-RegReads, `find_existing_completed`-Probe, `set_proxy`-Client-Bau | Welle 5 |

(function () {
  "use strict";

  var reduced = window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  /* ========================================================================
     Bilingual Copy (EN / DE) — zero cookies, zero localStorage
     ======================================================================== */
  var I18N = {
    en: {
      metaTitle: "LeanGet — Native Rust Download Manager for Windows 11",
      metaDesc: "LeanGet is a free, open-source, native Rust download manager for Windows 11 — no Electron. Up to 8 parallel segments, crash-safe resume, a floating Mini View and zero telemetry.",
      brandHome: "LeanGet home",
      navSections: "Sections",
      navFeatures: "Features",
      navScreenshots: "Screenshots",
      navPrivacy: "Privacy",
      navInstall: "Install",
      navChangelog: "Changelog",
      navDownload: "Download",
      langLabel: "Language",
      skipToContent: "Skip to content",

      heroTitle: "Downloads at full speed. Zero bloat.",
      heroLede: "Built in <strong>Rust</strong> for Windows 11 — compiled native code without Electron or a garbage collector. Each file streams over up to 8 parallel segments, interrupted downloads resume safely, and Chrome, Edge and Brave hand downloads straight over. Free and open source (GPL-3.0-only).",
      heroDownload: "Download for Windows",
      heroSource: "Source on GitHub",
      heroMeta: "v1.3.0 · Windows 11 (x64) · native Rust · ~14 MB · GPL-3.0-only · no account",
      heroNote: "<b>Heads-up: Windows SmartScreen will probably warn you.</b> LeanGet is <em>not code-signed yet</em>, so a fresh download may show “Windows protected your PC” with an unknown publisher. That warning is expected for an unsigned app. Click <em>More info → Run anyway</em> — or verify the SHA-256 first. <a href=\"#install\">How to check ↓</a>",
      capMain: "Main window, dark theme. Every progress bar splits into live segments; the status bar shows combined speed and sparkline.",
      altMainDark: "LeanGet main window in the dark theme: three active downloads with per-segment progress bars, two completed downloads and one failed download",
      altMainLight: "LeanGet main window in the light theme",
      altSettings: "LeanGet settings, Appearance page: theme presets, theme modes and accent colors",
      altMini: "LeanGet Mini View: a floating bar showing three active downloads",

      m1Val: "~14 MB", m1Lbl: "Self-contained binary",
      m2Val: "1–8", m2Lbl: "Parallel segments per file",
      m3Val: "~370 KB", m3Lbl: "Browser native bridge",
      m4Val: "0", m4Lbl: "Telemetry or trackers",

      featTitle: "What LeanGet does",
      featSub: "Built for Windows 11 with direct browser handoff, resume safety, and a small memory footprint.",
      f1Title: "Parallel segments with work-stealing",
      f1Text: "Up to 8 connections per file. When a segment finishes early, its worker splits the largest remaining range and takes the back half — so the last few percent never crawl while one slow connection finishes alone.",
      f2Title: "Crash-safe resume",
      f2Text: "Pause, crash, reboot, come back days later. Progress lives beside the partial file, and strict <code>If-Range</code> validation (RFC 9110) verifies the server file before reusing a single byte.",
      f3Title: "Direct browser handoff",
      f3Text: "The Manifest V3 extension passes downloads of 1&nbsp;MB and up to LeanGet with cookies, referrer and user-agent, so login-gated files work cleanly. Right-click sends any link; <code>Alt+Click</code> lets the browser keep it. The Batch Link Grabber collects up to 200 filtered links per page. Cookies stay strictly in memory.",
      f4Title: "Mini View & tray mode",
      f4Text: "A crisp always-on-top bar that snaps to screen edges and collapses into a pill when idle. Close to tray to hide the window while downloads keep running.",
      f5Title: "SHA-256 verification",
      f5Text: "Paste a hash with your link and LeanGet marks the file <em>Verified</em> or <em>Mismatch</em> as soon as it lands. Every release ships a <code>SHA256SUMS.txt</code> for the same reason.",
      f6Title: "Inspect remote ZIPs",
      f6Text: "Browse the contents of a <code>.zip</code> on a server using small HTTP Range requests and extract only the entries you need.",
      f7Title: "Scheduler & speed limiter",
      f7Text: "Queue downloads for a time window — overnight and across midnight. A global token-bucket limiter and one-click Focus mode keep the rest of your connection snappy.",
      f8Title: "Polite to servers",
      f8Text: "Retries honor <code>Retry-After</code>, hosts returning <code>429</code> or <code>503</code> back off automatically, and expired signed links can be replaced without losing partial data.",

      featMoreTitle: "Built for real daily use",
      f9Title: "Site rules per domain",
      f9Text: "Set max connections, target subfolder, and Mini View behavior per domain.",
      f10Title: "Auto-extract archives",
      f10Text: "<code>ZIP</code>, <code>TAR.GZ</code>, <code>TGZ</code> and <code>TAR</code> extract automatically on completion — path-traversal safe, with optional Recycle Bin cleanup.",
      f11Title: "Mark of the Web",
      f11Text: "Every downloaded and extracted file receives NTFS <code>Zone.Identifier</code> metadata, just like a browser, so Windows and Office apply their usual protections.",
      f12Title: "Taskbar progress & flash",
      f12Text: "Overall progress tracks right on the Windows taskbar button and flashes on completion — no need to keep the window open in front.",
      f13Title: "Sleep inhibitor & Do Not Disturb",
      f13Text: "Keeps your PC awake while downloads are active, and stays silent whenever a fullscreen app or game takes focus.",
      f14Title: "After-completion hooks",
      f14Text: "Open the download folder, sleep or shut down when the queue finishes — always with a clear countdown first.",
      f15Title: "Clipboard sniffer",
      f15Text: "Copy a download URL and LeanGet offers to grab it immediately without manual pasting.",
      f16Title: "Duplicate guard",
      f16Text: "Catches URLs already in your queue before downloading the same large file twice.",
      f17Title: "Signed delta updates",
      f17Text: "Checked only when you click. Velopack downloads just the changed bytes from a signed release feed.",
      f18Title: "HTTP proxy (DPAPI-sealed)",
      f18Text: "Routes downloads through an HTTP proxy when required. Proxy credentials are encrypted at rest with Windows DPAPI.",

      labTitle: "How work-stealing splits a download",
      labSub: "An interactive model of how LeanGet keeps active segments busy — pick a segment count and run it.",
      p1: "<b>Work-stealing:</b> a finished worker splits the largest remaining range and takes the tail half.",
      p2: "<b>Disk never blocks the network:</b> 256 KiB write buffers run on Tokio's blocking pool with a two-thread engine.",
      p3: "<b>Zero GC pauses:</b> engine snapshots share immutable state by reference; GPUI draws only visible rows.",
      labAria: "Illustration of one file split into parallel segments filling at different rates",
      labFoot: "illustration, not a benchmark",
      labCountLabel: "Segment count",
      labSegments: "Segments:",
      labReady: "ready — {n} {unit}",
      unitOne: "segment",
      unitMany: "segments",
      labDownloading: "downloading…",
      labPaused: "paused",
      labStealing: "work-stealing: idle worker took the tail",
      labComplete: "complete — SHA-256 verified ✓",
      playRun: "▶ Run simulation",
      playPause: "❚❚ Pause",
      playAgain: "↻ Run again",

      rustTitle: "Built in Rust. On purpose.",
      rustSub: "Rust compiles to lean native Windows code and guarantees memory safety at compile time — <em>without</em> a garbage collector.",
      r1Title: "Native, not a web page in a box",
      r1Text: "One ~14 MB executable with a GPU-rendered GPUI interface — runs directly on Windows 11 without Electron, Chromium, or .NET.",
      r2Title: "Memory safety with zero GC pauses",
      r2Text: "Whole bug classes — use-after-free, data races between segment workers — are impossible to compile. No collector pauses during heavy transfers.",
      r3Title: "Engineered for parallel I/O",
      r3Text: "An async Tokio engine drives up to 8 segment workers per file with work-stealing, while 256 KiB write buffers decouple disk flushes from network reads.",
      r4Title: "Small enough to audit",
      r4Text: "About 14 MB total, a ~370 KB standalone browser bridge, no background Windows service. Delta updates download only what changed.",

      specTitle: "The technical short version",
      sp0k: "Built with", sp0v: "<span class=\"mono\">Rust</span> (Edition 2024), native x64 Windows binary.",
      sp1k: "Size", sp1v: "<span class=\"mono\">~14 MB</span> self-contained. No .NET, no VC++ redistributable.",
      sp2k: "Segments", sp2v: "<span class=\"mono\">1–8</span> parallel HTTP Range connections with work-stealing.",
      sp3k: "Resume", sp3v: "<code>.leanget.part</code> + atomic sidecar; strict <code>If-Range</code>.",
      sp4k: "Browser", sp4v: "Chrome, Edge, Brave — MV3 extension + <span class=\"mono\">~370 KB</span> bridge.",
      sp5k: "Interface", sp5v: "GPUI (GPU-rendered), Mica/Acrylic, light &amp; dark themes.",
      sp6k: "Your data", sp6v: "Local only in <code>%APPDATA%\\LeanGet\\</code>. Nothing uploaded.",
      sp7k: "Telemetry", sp7v: "None (zero analytics, crash uploads, or ad IDs).",
      sp8k: "License", sp8v: "GPL-3.0-only. Free and ad-free.",
      sp9k: "Updates", sp9v: "<span class=\"mono\">Velopack</span> per-user install, no admin, signed delta updates.",

      galTitle: "Clean in every theme",
      galSub: "Ten theme presets, ten accent colors, custom hex palettes, Mica or Acrylic backdrop. Full keyboard navigation.",
      cmpTitle: "Main window — Dark vs. Light",
      cmpHint: "Drag slider or use arrow keys",
      cmpDark: "Dark",
      cmpLight: "Light",
      cmpSliderAria: "Compare dark and light theme screenshots",
      shotSettingsTitle: "Settings & Appearance",
      shotMiniTitle: "Floating Mini View",
      themeDark: "Dark",
      themeLight: "Light",
      capSettings: "Ten theme presets, accent palettes and custom hex colors — contrast is validated against theme tokens.",
      capMini: "Always-on-top compact bar that snaps to screen edges and collapses into a pill when idle.",

      privTitle: "What LeanGet connects to",
      privSub: "LeanGet connects to the servers you download from, to a proxy if you configure one, and to GitHub only when you click <em>Check for updates</em>. That is the entire list.",
      privNote: "Details: <a href=\"#datenschutz\">privacy policy</a>. The app's own policy ships in the repo (PRIVACY.md) and inside <em>Settings → About</em>.",
      c1: "<b>No telemetry.</b> Usage analytics, crash uploads, advertising IDs, and fingerprints are never collected.",
      c2: "<b>No account.</b> Starts offline with zero login prompts, license servers, or startup pings.",
      c3: "<b>Cookies stay in memory.</b> Session cookies from your browser never touch disk and stay on their origin domain.",
      c4: "<b>Secrets stay sealed.</b> Signed URLs are redacted in logs; download URLs, referrers and proxy credentials are DPAPI-sealed at rest.",
      c5: "<b>Updates are manual.</b> Checked only when you click, verified against an Ed25519-signed feed.",
      c6: "<b>Open source.</b> GPL-3.0-only — read every line or build it yourself.",

      instTitle: "Install LeanGet",
      instSub: "Windows 11, x64. Per-user Velopack installer or portable ZIP — both on GitHub Releases with SHA-256 checksums.",
      s1Title: "Download",
      s1Text: "Grab <code>LeanGet.App-win-Setup.exe</code> from the latest release — or choose the portable ZIP.",
      s2Title: "Install",
      s2Text: "Installs per user with zero administrator rights. Sets up the native browser bridge automatically.",
      s3Title: "Connect browser",
      s3Text: "Open <em>Settings → Browser → Set up in Chrome</em> (or Edge/Brave). Or press <code>Ctrl+V</code> directly in LeanGet.",
      ssTitle: "About the SmartScreen warning — please read before first launch",
      ssText: "LeanGet has <em>no code-signing certificate yet</em>. Until signing and reputation are in place, Windows flags a fresh download as an unknown publisher and may display <em>“Windows protected your PC”</em>. That is expected — only download LeanGet from the official GitHub Releases page linked above.",
      ss1: "Start <code>LeanGet.App-win-Setup.exe</code> (or <code>leanget.exe</code> from the portable ZIP).",
      ss2: "If “Windows protected your PC” appears, click <em>More info</em>.",
      ss3: "Then click <em>Run anyway</em>. The installer requires no administrator rights.",
      ssHashTitle: "<b>Want proof first? Verify the SHA-256.</b> Compare against <code>SHA256SUMS.txt</code> from the same release in PowerShell:",
      ssHashText: "If the hash matches, the file is byte-for-byte identical to the published release. If not, delete it immediately and re-download from GitHub. You can also build LeanGet directly from source.",
      copyBtn: "Copy",
      copiedBtn: "Copied ✓",
      copyFailBtn: "Copy failed",

      faqTitle: "Common questions",
      q1: "Is it really free?",
      a1: "Yes. Free software under the GNU General Public License v3.0 only — free of ads, paid tiers, and accounts. And, as the license says, without any warranty.",
      q2: "Which browsers are supported?",
      a2: "Chrome, Edge and Brave, via a Manifest V3 extension and Native Messaging. Until the extension is listed in the browser stores it is loaded as an unpacked extension; <em>Settings → Browser</em> walks through the setup.",
      q3: "Installer or portable ZIP?",
      a3: "The installer is the easy path: per-user install, browser bridge set up, self-update on request. The portable ZIP installs nothing; an empty <code>portable.flag</code> next to <code>leanget.exe</code> keeps all data in a <code>data\\</code> folder beside it.",
      q4: "Where does my data live?",
      a4: "Under <code>%APPDATA%\\LeanGet\\</code> — config, queue, log. Nothing is uploaded. Delete that folder (and uninstall, if you used the installer) and everything is gone.",
      q5: "Can I build it myself?",
      a5: "Yes: Windows 11, a stable Rust toolchain (Edition 2024, MSVC target) and the Windows SDK. The README has the exact commands, including the tests.",
      q6: "Support or bug reports?",
      a6: "Email <a href=\"mailto:rr.ai.support@gmail.com\">rr.ai.support@gmail.com</a> or open a GitHub issue. The LeanGet version and the log from <code>%APPDATA%\\LeanGet\\</code> help — check the log for URLs you would rather not share before sending it.",
      q7: "Why does Windows warn me about LeanGet?",
      a7: "Because LeanGet is not code-signed yet, Windows SmartScreen flags the fresh download as coming from an unknown publisher: “Windows protected your PC”. Click <em>More info → Run anyway</em> to start it. Smart App Control is stricter: where it is active, Windows can block an unsigned app outright with no “Run anyway” and no per-app exception — do not turn it off just for LeanGet. Compare its SHA-256 with <code>SHA256SUMS.txt</code> from the same GitHub release first — the <a href=\"#install\">Install section</a> shows how.",
      q8: "Why Rust?",
      a8: "Because it compiles to small, fast native code, catches memory and concurrency bugs at compile time, and needs no garbage collector and no Electron runtime. That is how LeanGet stays around 14 MB while running up to 8 parallel segments per file.",

      clTitle: "Changelog",
      clSub: "The latest releases at a glance. The full history lives in the repository.",
      clLatest: "Latest",
      clShowOlder: "Show earlier releases (v0.5.0 → v0.1.0)",
      cl054: "<ul><li>Keyboard activation fix: removed redundant keydown handlers across UI controls so pressing <code>Enter</code> or <code>Space</code> no longer double-toggles switches, steps controls twice, arms and confirms two-step actions in one press, or immediately closes newly opened overlays.</li></ul>",
      cl130: "<ul><li>Hardening: directory identity is now mandatory across ranged saves and finalize, Remote ZIP strictly requires matching <code>206</code> validator echoes (shared with <code>ranged.rs</code>), and stale-temp cleanup is restricted to the <code>.leanget-tmp.</code> namespace.</li><li>Testing: added fault-injection tests (short writes, <code>ERROR_DISK_FULL</code>, sync and rename errors), Windows symlink/lock/dir-swap race tests, and expanded deterministic parser fuzz corpora (HTTP headers, <code>PartMeta</code>, ZIP64, deflate).</li><li>Docs &amp; channel: corrected write-buffer size to 512 KiB in README/AGENTS, synced security and Windows verification docs; Winget PR #510225 remains pending review.</li></ul>",
      cl122: "<ul><li>Update anti-rollback floor: the signed-feed replay guard now also enforces the build's own version as a floor, and transitive dependency zbus was bumped to 5.19.3 (RUSTSEC-2026-0752).</li><li>Accuracy &amp; recovery: Smart App Control disclosure added (unsigned binaries can be blocked outright), PRIVACY.md clarifies proxy env vars are ignored, ambiguous native-messaging timeouts now explain recovery in the popup, and the store package drops browser-e2e.js.</li><li>Channel note: Winget PR #510225 remains pending review with v1.2.1 manifests; LeanGet is not installable via Winget yet.</li></ul>",
      cl121: "<ul><li>Archive hardening: the whole decompressed tar.gz stream is now budget- and cancellation-bounded, including skipped entries and PAX/longname records that previously bypassed the limits.</li><li>Extraction on FAT32/exFAT no longer burns a 100 ms Mark-of-the-Web retry sleep per file.</li></ul>",
      cl120: "<ul><li>Security hardening: guarded reqwest DNS-rebinding resolver across HTTP clients, targeted FFI/unsafe buffer-alignment and handle-ownership fixes, and DPAPI buffer zeroization.</li><li>Browser extension fix: Alt+Click bypass now works in Chromium (Chrome/Edge/Brave) where DownloadItem omits tabId, using origin-matched referrer, incognito binding, and one-shot consume.</li><li>Known limits: manual real-profile browser checks remain open, archive extraction has no blanket wall-clock timeout, and a full unsafe audit, Miri run, and fuzzing campaign have not been performed.</li></ul>",
      cl110: "<ul><li>Data-loss hardening: fail-closed finalize, resume, extraction and update paths; sealed download URLs at rest; integrity-anchored resume metadata; handle-verified publish.</li><li>Fixes: the publish rename no longer appends heap garbage to the target filename, and startup no longer deadlocks when a portable profile sits beside an existing roaming profile.</li><li>Sealed state load measured at 4.04 s per 10,000 distinct rows (accepted for 1.1; about 40 ms per 100 rows).</li></ul>",
      cl100: "<ul><li>Security hardening: IPC claim ownership (pid + start time, heartbeat), handle-verified hashing and extraction, reparse-point refusal, sealed staged-update records, redirect SSRF guard, exact BA-owned DACL template.</li><li>Engine: redirect-aware site-rule caps, batch intake watermark, 429/503 host throttling, shutdown detaches a wedged fsync instead of hanging.</li><li>Updates: strict version parsing with prerelease precedence, monotonic signed feed, pinned delta-package identity including mainExe.</li></ul>",
      cl053: "<ul><li>Blind-review remediation: pause/cancel wins over server restarts without wiping partial data; resumed downloads keep strict validator/total checks; credentialed proxy URLs no longer leak through errors or logs.</li><li>Hardening &amp; privacy: handle-based Remote ZIP marking, IFileOperation recycle bin, masked proxy passwords, modal focus trap, clipboard-monitor toggle.</li><li>Release pipeline: static-CRT import scan, Velopack delta feed, Chrome MV3 extension load verified.</li></ul>",
      cl052: "<ul><li>Security hardening: update packages verified through a single locked handle, elevated/non-elevated discovery bridge, hash-gated extraction, and public-to-private redirect blocking.</li><li>IPC &amp; batch fixes: partial-batch retries no longer re-send accepted links, stale-claim race closed, strict protocol versioning.</li><li>Extension: session badge counter for handed-off downloads; release pipeline hardened (immutable assets, scoped signing).</li></ul>",
      cl051: "<ul><li>Security &amp; engine fixes: NTFS junction guard, safe finalize metadata errors, case-insensitive site rules, ZIP64 tail-window fetch, and explicit partial batch errors.</li><li>IPC &amp; extension hardening: handle-based discovery verification, bounded startup forward timeout, <code>download</code> attribute support, and cold-start settings guard.</li><li>UI polish: Mini View DWM theme/DPI/status fixes, ZIP preview focus fix, equal-height delete confirmation, and Windows word-navigation shortcuts.</li></ul>",
      cl050: "<ul><li>Hardening: clipboard read cap, DPAPI buffers zeroed, bounded shutdown.</li><li>Browser extension: faster batch grabbing, media filter parity.</li><li>Winget package submitted (moderator approval pending), CI verification on every push.</li></ul>",
      cl0114: "<ul><li>Security hardening for Mark of the Web, updater restart, native host and archive extraction.</li><li>Fresh installs now quit when you close the window.</li><li>Mini View spacing rebuilt on a consistent grid.</li></ul>",
      cl0113: "<ul><li>Fixed in-app delta updates being refused at apply time.</li></ul>",
      cl0112: "<ul><li>Fixed elevated starts being blocked by the single-instance check.</li></ul>",
      cl0111: "<ul><li>Fixed a tray reopen leak that kept window state alive.</li></ul>",
      cl0110: "<ul><li>Large performance pass: lock-free ranged downloads, double-buffered writes, less UI work per tick. Includes internal milestones 0.1.8/0.1.9 (hardening, privacy sealing).</li></ul>",
      cl017: "<ul><li>Mini View floating bar. Includes 0.1.5/0.1.6: appearance presets, hardening, update fixes.</li></ul>",
      cl014: "<ul><li>In-app delta updates via Velopack installer, finalizing state, extension/app protocol version.</li></ul>",
      cl013: "<ul><li>Fixed startup on clean Windows installations.</li></ul>",
      cl012: "<ul><li>Fixed crash when choosing the download folder.</li></ul>",
      cl011: "<ul><li>Security: Mark of the Web on extracted files, no extraction overwrites, filename and extension sender checks.</li></ul>",
      cl010: "<ul><li>First release: multi-segment downloads, browser extension, remote ZIP inspector, tray mode.</li></ul>",
      clFull: "Full history: <a href=\"https://github.com/rolarocka/LeanGet/blob/main/CHANGELOG.md\" target=\"_blank\" rel=\"noopener\">CHANGELOG.md on GitHub</a>",

      aboutTitle: "Built by one developer.",
      aboutText: "LeanGet is written by <b>one person</b> — rolarocka, in Osnabrück, Germany. Independent, self-funded, and free. That is why there is no account system and no telemetry. Bugs and ideas go to <a href=\"mailto:rr.ai.support@gmail.com\">rr.ai.support@gmail.com</a> or GitHub issues.",
      finalDownload: "Download LeanGet",
      finalNote: "Not code-signed yet — SmartScreen may warn on first launch. <a href=\"#install\">Why, and how to verify the download</a>",
      backLink: "← Back to LeanGet",
      footSmall: "© 2026 rolarocka · Free software under GPL-3.0-only, without any warranty. Downloads can overwrite existing files — keep backups of important data and use hash verification where available. Use at your own risk. Support: rr.ai.support@gmail.com",
      footNav: "Footer",
      footPrivacyPolicy: "Privacy Policy",
      footLegal: "Legal Notice",
      closeLightbox: "Close image preview"
    },

    de: {
      metaTitle: "LeanGet — Nativer Rust-Download-Manager für Windows 11",
      metaDesc: "LeanGet ist ein kostenloser, nativer Rust-Download-Manager für Windows 11, Open Source und ohne Electron. Bis zu 8 parallele Segmente, absturzsicheres Fortsetzen, eine schwebende Mini View und null Telemetrie.",
      brandHome: "LeanGet Startseite",
      navSections: "Bereiche",
      navFeatures: "Features",
      navScreenshots: "Screenshots",
      navPrivacy: "Privatsphäre",
      navInstall: "Installation",
      navChangelog: "Changelog",
      navDownload: "Download",
      langLabel: "Sprache",
      skipToContent: "Zum Inhalt springen",

      heroTitle: "Downloads mit voller Kraft. Ohne Ballast.",
      heroLede: "Gebaut in <strong>Rust</strong> für Windows 11 — kompilierter nativer Code ohne Electron oder Garbage Collector. Jede Datei lädt über bis zu 8 parallele Segmente, unterbrochene Downloads setzen sicher fort, und Chrome, Edge und Brave übergeben Downloads direkt. Kostenlos und Open Source (GPL-3.0-only).",
      heroDownload: "Für Windows herunterladen",
      heroSource: "Quellcode auf GitHub",
      heroMeta: "v1.3.0 · Windows 11 (x64) · natives Rust · ~14 MB · GPL-3.0-only · kein Konto",
      heroNote: "<b>Vorab: Windows SmartScreen wird dich wahrscheinlich warnen.</b> LeanGet ist <em>noch nicht code-signiert</em>, daher zeigt Windows bei einem frischen Download möglicherweise „Windows hat Ihren PC geschützt“ mit unbekanntem Herausgeber. Diese Warnung ist bei einer unsignierten App zu erwarten. Klicke auf <em>Weitere Informationen → Trotzdem ausführen</em> — oder prüfe vorher die SHA-256. <a href=\"#install\">So geht die Prüfung ↓</a>",
      capMain: "Hauptfenster im dunklen Design. Jeder Fortschrittsbalken teilt sich in Live-Segmente auf; die Statuszeile zeigt Gesamtgeschwindigkeit und Sparkline.",
      altMainDark: "LeanGet-Hauptfenster im dunklen Design: drei aktive Downloads mit Fortschrittsbalken je Segment, zwei abgeschlossene Downloads und ein fehlgeschlagener Download",
      altMainLight: "LeanGet-Hauptfenster im hellen Design",
      altSettings: "LeanGet-Einstellungen, Seite „Appearance“: Design-Presets, Design-Modi und Akzentfarben",
      altMini: "LeanGet Mini View: eine schwebende Leiste mit drei aktiven Downloads",

      m1Val: "~14 MB", m1Lbl: "Eigenständige Binary",
      m2Val: "1–8", m2Lbl: "Parallele Segmente pro Datei",
      m3Val: "~370 KB", m3Lbl: "Browser-Native-Bridge",
      m4Val: "0", m4Lbl: "Telemetrie oder Tracker",

      featTitle: "Funktionen im Überblick",
      featSub: "Gebaut für Windows 11: direkte Browser-Übergabe, sicheres Fortsetzen und geringer Speicherbedarf.",
      f1Title: "Parallele Segmente mit Work-Stealing",
      f1Text: "Bis zu 8 Verbindungen pro Datei. Ist ein Segment früh fertig, teilt sein Worker das größte verbleibende und übernimmt die hintere Hälfte — so kriechen die letzten Prozent nie hinterher.",
      f2Title: "Absturzsicheres Fortsetzen",
      f2Text: "Pause, Absturz, Neustart, Tage später weitermachen. Der Fortschritt liegt neben der Teildatei, und strikte <code>If-Range</code>-Prüfungen (RFC 9110) sichern ab, dass die Datei unverändert ist.",
      f3Title: "Direkte Browser-Übergabe",
      f3Text: "Die Manifest-V3-Erweiterung übergibt Downloads ab 1&nbsp;MB samt Cookies, Referrer und User-Agent an LeanGet — auch hinter Logins. Rechtsklick sendet jeden Link; <code>Alt+Klick</code> lässt ihn im Browser. Der Batch Link Grabber sammelt bis zu 200 gefilterte Links pro Seite. Cookies bleiben strikt im RAM.",
      f4Title: "Mini View & Tray-Modus",
      f4Text: "Eine schwebende Always-on-top-Leiste, die an Bildschirmrändern einrastet und im Leerlauf zur Pille schrumpft. Schließen in den Tray versteckt das Fenster, während Downloads weiterlaufen.",
      f5Title: "SHA-256-Prüfung",
      f5Text: "Füge einen Hash zum Link hinzu und LeanGet zeigt sofort <em>Verified</em> oder <em>Mismatch</em> nach Abschluss. Jedes Release enthält aus demselben Grund eine <code>SHA256SUMS.txt</code>.",
      f6Title: "In entfernte ZIPs schauen",
      f6Text: "Liste den Inhalt einer <code>.zip</code> per kleinen HTTP-Range-Requests direkt vom Server und lade nur die Dateien, die du brauchst.",
      f7Title: "Zeitplan & Geschwindigkeitslimit",
      f7Text: "Starte Warteschlangen in einem Zeitfenster — auch über Mitternacht. Ein globaler Token-Bucket-Begrenzer und Fokus-Modus halten deine Leitung für alles andere flüssig.",
      f8Title: "Höflich zu Servern",
      f8Text: "Wiederholungen beachten <code>Retry-After</code>, Hosts mit <code>429</code> oder <code>503</code> werden automatisch gedrosselt, und abgelaufene signierte Links lassen sich ohne Verlust der Teildatei ersetzen.",

      featMoreTitle: "Gemacht für den echten Alltag",
      f9Title: "Regeln pro Domain",
      f9Text: "Lege maximale Verbindungen, Ziel-Unterordner und Mini-View-Verhalten pro Domain fest.",
      f10Title: "Archive automatisch entpacken",
      f10Text: "<code>ZIP</code>, <code>TAR.GZ</code>, <code>TGZ</code> und <code>TAR</code> werden pfadsicher automatisch entpackt — auf Wunsch landet das Archiv danach im Papierkorb.",
      f11Title: "Mark of the Web",
      f11Text: "Jede geladene und entpackte Datei erhält die NTFS-<code>Zone.Identifier</code>-Markierung wie im Browser, damit Windows und Office ihre Schutzprüfungen anwenden.",
      f12Title: "Taskleisten-Fortschritt & Blinken",
      f12Text: "Der Taskleisten-Button zeigt den Gesamtfortschritt live an und blinkt beim Abschluss — das Fenster muss nicht im Vordergrund bleiben.",
      f13Title: "Sleep-Inhibitor & Nicht stören",
      f13Text: "Hält den PC während aktiver Downloads wach und bleibt still, sobald ein Spiel oder Vollbildprogramm läuft.",
      f14Title: "Aktionen nach Abschluss",
      f14Text: "Öffne den Ordner, versetze den PC in den Ruhezustand oder fahre ihn herunter — immer mit sichtbarem Countdown.",
      f15Title: "Zwischenablage-Sniffer",
      f15Text: "Kopiere einen Download-Link und LeanGet erkennt ihn sofort zur direkten Übernahme ohne Einfügen.",
      f16Title: "Duplikat-Schutz",
      f16Text: "Erkennt Links, die schon in der Liste liegen, bevor dieselbe große Datei doppelt geladen wird.",
      f17Title: "Signierte Delta-Updates",
      f17Text: "Prüfung nur auf deinen Klick. Velopack lädt ausschließlich geänderte Bytes aus einem signierten Feed.",
      f18Title: "HTTP-Proxy (DPAPI-versiegelt)",
      f18Text: "Unterstützt HTTP-Proxys im Firmen- oder Heimnetz. Zugangsdaten werden mit Windows DPAPI versiegelt gespeichert.",

      labTitle: "So teilt Work-Stealing eine Datei auf",
      labSub: "Ein interaktives Modell, wie LeanGet aktive Segmente auslastet — wähle die Segmentanzahl und starte es.",
      p1: "<b>Work-Stealing:</b> Ein fertiger Worker teilt den größten verbleibenden Bereich und übernimmt die hintere Hälfte.",
      p2: "<b>Die Platte blockiert nie das Netz:</b> 256-KiB-Schreibpuffer laufen auf Tokios Blocking-Pool mit Zwei-Thread-Engine.",
      p3: "<b>Null GC-Pausen:</b> Engine-Snapshots teilen Zustand per Referenz; GPUI rendert nur sichtbare Zeilen.",
      labAria: "Illustration einer Datei, die in parallele Segmente aufgeteilt ist, die sich unterschiedlich schnell füllen",
      labFoot: "Illustration, kein Benchmark",
      labCountLabel: "Segmentanzahl",
      labSegments: "Segmente:",
      labReady: "bereit — {n} {unit}",
      unitOne: "Segment",
      unitMany: "Segmente",
      labDownloading: "lädt herunter…",
      labPaused: "pausiert",
      labStealing: "Work-Stealing: freier Worker übernimmt den Rest",
      labComplete: "fertig — SHA-256 verifiziert ✓",
      playRun: "▶ Simulation starten",
      playPause: "❚❚ Pause",
      playAgain: "↻ Nochmal",

      rustTitle: "In Rust gebaut. Mit Absicht.",
      rustSub: "Rust kompiliert zu schlankem, nativem Windows-Code und erzwingt Speichersicherheit zur Compile-Zeit — <em>ohne</em> Garbage Collector.",
      r1Title: "Nativ, keine Webseite in einer Box",
      r1Text: "Eine ~14 MB kleine Binary mit GPU-gerenderter GPUI-Oberfläche — läuft direkt auf Windows 11, ohne Electron, Chromium oder .NET.",
      r2Title: "Speichersicher ohne GC-Pausen",
      r2Text: "Ganze Fehlerklassen — Use-after-Free, Data Races zwischen Segment-Workern — sind zur Compile-Zeit ausgeschlossen. Keine Collector-Ruckler unter Last.",
      r3Title: "Gemacht für parallele I/O",
      r3Text: "Eine asynchrone Tokio-Engine steuert bis zu 8 Segment-Worker pro Datei mit Work-Stealing; 256-KiB-Puffer entkoppeln Festplatte und Netzwerk.",
      r4Title: "Klein genug zum Prüfen",
      r4Text: "Rund 14 MB insgesamt, eine ~370 KB Browser-Bridge, kein Windows-Hintergrunddienst. Delta-Updates laden nur Änderungen.",

      specTitle: "Die technische Kurzfassung",
      sp0k: "Gebaut mit", sp0v: "<span class=\"mono\">Rust</span> (Edition 2024), native x64-Windows-Binary.",
      sp1k: "Größe", sp1v: "<span class=\"mono\">~14 MB</span> eigenständig. Kein .NET, kein VC++-Redistributable.",
      sp2k: "Segmente", sp2v: "<span class=\"mono\">1–8</span> parallele HTTP-Range-Verbindungen mit Work-Stealing.",
      sp3k: "Fortsetzen", sp3v: "<code>.leanget.part</code> + atomare Sidecar; striktes <code>If-Range</code>.",
      sp4k: "Browser", sp4v: "Chrome, Edge, Brave — MV3-Erweiterung + <span class=\"mono\">~370 KB</span> Bridge.",
      sp5k: "Oberfläche", sp5v: "GPUI (GPU-gerendert), Mica/Acrylic, helles &amp; dunkles Design.",
      sp6k: "Deine Daten", sp6v: "Nur lokal unter <code>%APPDATA%\\LeanGet\\</code>. Nichts wird hochgeladen.",
      sp7k: "Telemetrie", sp7v: "Keine (null Analysen, Absturz-Uploads oder Werbe-IDs).",
      sp8k: "Lizenz", sp8v: "GPL-3.0-only. Kostenlos und werbefrei.",
      sp9k: "Updates", sp9v: "<span class=\"mono\">Velopack</span> pro Benutzer, ohne Admin, signierte Delta-Updates.",

      galTitle: "Klar in jedem Design",
      galSub: "Zehn Design-Presets, zehn Akzentfarben, eigene Hex-Paletten, Mica oder Acrylic. Vollständige Tastaturnavigation.",
      cmpTitle: "Hauptfenster — Dunkel vs. Hell",
      cmpHint: "Regler ziehen oder Pfeiltasten nutzen",
      cmpDark: "Dunkel",
      cmpLight: "Hell",
      cmpSliderAria: "Dunkles und helles Design vergleichen",
      shotSettingsTitle: "Einstellungen & Appearance",
      shotMiniTitle: "Schwebende Mini View",
      themeDark: "Dunkel",
      themeLight: "Hell",
      capSettings: "Zehn Design-Presets, Akzentfarben und eigene Hex-Paletten — der Kontrast wird gegen Design-Tokens geprüft.",
      capMini: "Kompakte Always-on-top-Leiste, die an Bildschirmrändern einrastet und im Leerlauf zur Pille schrumpft.",

      privTitle: "Wohin LeanGet sich verbindet",
      privSub: "LeanGet verbindet sich mit den Servern deiner Downloads, einem Proxy (falls eingerichtet) und GitHub nur bei Klick auf <em>Check for updates</em>. Das ist die gesamte Liste.",
      privNote: "Details: <a href=\"#datenschutz\">Datenschutzerklärung</a>. Die eigene Policy der App liegt im Repo (PRIVACY.md) und unter <em>Settings → About</em>.",
      c1: "<b>Keine Telemetrie.</b> Nutzungsanalysen, Absturz-Uploads, Werbe-IDs und Fingerabdrücke werden nicht erhoben.",
      c2: "<b>Kein Konto.</b> Startet offline — ohne Login, Lizenzserver oder Start-Ping.",
      c3: "<b>Cookies bleiben im RAM.</b> Session-Cookies aus dem Browser landen nie auf der Festplatte und bleiben bei ihrer Domain.",
      c4: "<b>Geheimnisse bleiben versiegelt.</b> Signierte URLs werden in Logs geschwärzt; Download-URLs, Referrer und Proxy-Daten sind per DPAPI geschützt.",
      c5: "<b>Updates nur auf Wunsch.</b> Prüfung erst per Klick, verifiziert gegen einen Ed25519-signierten Feed.",
      c6: "<b>Open Source.</b> GPL-3.0-only — lies jede Zeile oder baue es selbst.",

      instTitle: "LeanGet installieren",
      instSub: "Windows 11, x64. Velopack-Installer pro Benutzer oder portable ZIP — beides auf GitHub Releases mit SHA-256-Prüfsummen.",
      s1Title: "Herunterladen",
      s1Text: "Lade <code>LeanGet.App-win-Setup.exe</code> aus dem neuesten Release — oder wähle die portable ZIP.",
      s2Title: "Installieren",
      s2Text: "Installation pro Benutzer ohne Administratorrechte. Richtet die Browser-Bridge automatisch ein.",
      s3Title: "Browser verbinden",
      s3Text: "Öffne <em>Settings → Browser → Set up in Chrome</em> (oder Edge/Brave). Oder drücke <code>Strg+V</code> direkt in LeanGet.",
      ssTitle: "Zur SmartScreen-Warnung — bitte vor dem ersten Start lesen",
      ssText: "LeanGet hat <em>noch kein Code-Signing-Zertifikat</em>. Bis Signierung und Reputation vorliegen, stuft Windows einen frischen Download als unbekannten Herausgeber ein und zeigt ggf. <em>„Windows hat Ihren PC geschützt“</em>. Lade LeanGet ausschließlich von der offiziellen GitHub-Releases-Seite oben herunter.",
      ss1: "Starte die <code>LeanGet.App-win-Setup.exe</code> (oder <code>leanget.exe</code> aus der portablen ZIP).",
      ss2: "Erscheint „Windows hat Ihren PC geschützt“, klicke auf <em>Weitere Informationen</em>.",
      ss3: "Klicke dann auf <em>Trotzdem ausführen</em>. Der Installer braucht keine Administratorrechte.",
      ssHashTitle: "<b>Erst sicher sein? Prüfe die SHA-256.</b> Vergleiche in PowerShell mit der <code>SHA256SUMS.txt</code> desselben Releases:",
      ssHashText: "Stimmt der Hash überein, entspricht die Datei exakt dem veröffentlichten Release. Wenn nicht, sofort löschen und neu von GitHub laden. Alternativ kannst du LeanGet direkt selbst kompilieren.",
      copyBtn: "Kopieren",
      copiedBtn: "Kopiert ✓",
      copyFailBtn: "Fehler beim Kopieren",

      faqTitle: "Häufige Fragen",
      q1: "Ist es wirklich kostenlos?",
      a1: "Ja. Freie Software unter der GNU General Public License v3.0 only — werbefrei und ohne Konto oder Bezahlstufe. Und, wie es in der Lizenz steht, ohne Gewährleistung.",
      q2: "Welche Browser werden unterstützt?",
      a2: "Chrome, Edge und Brave, über eine Manifest-V3-Erweiterung und Native Messaging. Bis die Erweiterung in den Browser-Stores gelistet ist, wird sie als entpackte Erweiterung geladen; <em>Settings → Browser</em> führt durch die Einrichtung.",
      q3: "Installer oder portable ZIP?",
      a3: "Der Installer ist der einfache Weg: Installation pro Benutzer, Browser-Bridge eingerichtet, Selbst-Update auf Wunsch. Die portable ZIP installiert nichts; eine leere <code>portable.flag</code> neben der <code>leanget.exe</code> hält alle Daten in einem <code>data\\</code>-Ordner daneben.",
      q4: "Wo liegen meine Daten?",
      a4: "Unter <code>%APPDATA%\\LeanGet\\</code> — Konfiguration, Warteschlange, Log. Nichts wird hochgeladen. Lösche diesen Ordner (und deinstalliere, falls du den Installer genutzt hast), und alles ist weg.",
      q5: "Kann ich es selbst bauen?",
      a5: "Ja: Windows 11, eine stabile Rust-Toolchain (Edition 2024, MSVC-Target) und das Windows SDK. Die README enthält die genauen Befehle, inklusive der Tests.",
      q6: "Support oder Fehler melden?",
      a6: "Schreibe an <a href=\"mailto:rr.ai.support@gmail.com\">rr.ai.support@gmail.com</a> oder öffne ein Issue auf GitHub. Die LeanGet-Version und das Log aus <code>%APPDATA%\\LeanGet\\</code> helfen — prüfe das Log vorher auf URLs, die du lieber nicht teilen möchtest.",
      q7: "Warum warnt Windows mich vor LeanGet?",
      a7: "Weil LeanGet noch nicht code-signiert ist, meldet Windows SmartScreen den frischen Download als von einem unbekannten Herausgeber: „Windows hat Ihren PC geschützt“. Über <em>Weitere Informationen → Trotzdem ausführen</em> startet es. Smart App Control ist strenger: Wo sie aktiv ist, kann Windows eine unsignierte App komplett blockieren, ohne „Trotzdem ausführen“ und ohne Ausnahme pro App — schalte sie nicht nur für LeanGet ab. Vergleiche vorher die SHA-256 mit der <code>SHA256SUMS.txt</code> desselben GitHub-Releases — der <a href=\"#install\">Installationsbereich</a> zeigt, wie.",
      q8: "Warum Rust?",
      a8: "Weil es zu kleinem, schnellem nativem Code kompiliert, Speicher- und Concurrency-Fehler zur Compile-Zeit abfängt und weder Garbage Collector noch Electron-Runtime braucht. So bleibt LeanGet bei etwa 14 MB und fährt trotzdem bis zu 8 parallele Segmente pro Datei.",

      clTitle: "Changelog",
      clSub: "Die neuesten Versionen auf einen Blick. Die vollständige Historie liegt im Repository.",
      clLatest: "Aktuell",
      clShowOlder: "Ältere Versionen anzeigen (v0.5.0 → v0.1.0)",
      cl054: "<ul><li>Tastatur-Aktivierungs-Fix: doppelte Keydown-Handler in UI-Steuerelementen entfernt, sodass <code>Enter</code> und <code>Space</code> Schalter nicht mehr doppelt umschalten, Schrittregler nicht doppelt bewegen, zweistufige Aktionen nicht in einem Druck bestätigen und neu geöffnete Overlays nicht sofort wieder schließen.</li></ul>",
      cl130: "<ul><li>Härtung: Verzeichnisidentität ist bei Range-Saves und Finalize jetzt verpflichtend, Remote ZIP verlangt strikt passende <code>206</code>-Validator-Echos (geteilt mit <code>ranged.rs</code>), und das Aufräumen alter Temp-Dateien beschränkt sich auf den <code>.leanget-tmp.</code>-Namensraum.</li><li>Tests: Fault-Injection-Tests (Short Writes, <code>ERROR_DISK_FULL</code>, Sync- und Rename-Fehler), Windows-Symlink-/Lock-/Dir-Swap-Race-Tests sowie erweiterte deterministische Parser-Fuzz-Korpora (HTTP-Header, <code>PartMeta</code>, ZIP64, Deflate).</li><li>Doku &amp; Kanal: Schreibpuffer in README/AGENTS auf 512 KiB korrigiert, Sicherheits- und Windows-Verifikationsdoku aktualisiert; Winget PR #510225 ist weiter in Prüfung.</li></ul>",
      cl122: "<ul><li>Update-Anti-Rollback-Floor: Der signierte Feed-Replay-Schutz erzwingt jetzt auch die eigene Build-Version als Untergrenze, und die transitive Abhängigkeit zbus wurde auf 5.19.3 aktualisiert (RUSTSEC-2026-0752).</li><li>Transparenz &amp; Recovery: Smart-App-Control-Hinweis ergänzt (unsignierte Binaries können vollständig blockiert werden), PRIVACY.md stellt klar, dass Proxy-Umgebungsvariablen ignoriert werden, mehrdeutige Native-Messaging-Timeouts zeigen im Popup jetzt die Wiederherstellung, und das Store-Paket enthält kein browser-e2e.js mehr.</li><li>Hinweis: Winget PR #510225 mit v1.2.1-Manifesten ist weiter in Prüfung; LeanGet ist noch nicht über Winget installierbar.</li></ul>",
      cl121: "<ul><li>Archiv-Härtung: Der gesamte dekomprimierte tar.gz-Stream ist jetzt budget- und abbruchbegrenzt, inklusive übersprungener Einträge und PAX-/Longname-Records, die vorher an den Limits vorbeiliefen.</li><li>Entpacken auf FAT32/exFAT verbrennt keine 100-ms-Mark-of-the-Web-Retry-Wartezeit mehr pro Datei.</li></ul>",
      cl120: "<ul><li>Sicherheits-Härtung: geschützter reqwest-DNS-Rebinding-Resolver für alle HTTP-Clients, gezielte FFI/unsafe-Fixes für Puffer-Alignment und Handle-Ownership sowie DPAPI-Puffer-Zeroisierung.</li><li>Browser-Erweiterung: Alt+Click-Bypass funktioniert jetzt in Chromium (Chrome/Edge/Brave), wo DownloadItem kein tabId liefert, über Origin-Referrer-Prüfung, Incognito-Bindung und einmaligen Verbrauch.</li><li>Bekannte Grenzen: manuelle Browser-Profil-Checks stehen noch aus, die Archiv-Entpackung hat kein pauschales Wall-Clock-Timeout, und ein vollständiges Unsafe-Audit, Miri-Lauf sowie Fuzzing wurden nicht durchgeführt.</li></ul>",
      cl110: "<ul><li>Datenverlust-Härtung: fehlschluss-sichere Finalize-, Resume-, Extraktions- und Update-Pfade; versiegelte Download-URLs im Ruhezustand; integritätsverankerte Resume-Metadaten; Publish über den verifizierten Handle.</li><li>Fixes: Das Publish-Rename hängt keine Heap-Müllzeichen mehr an den Zieldateinamen, und der Start deadlockt nicht mehr, wenn ein portables Profil neben einem vorhandenen Roaming-Profil liegt.</li><li>Versiegeltes State-Load gemessen mit 4,04 s pro 10.000 verschiedene Zeilen (für 1.1 akzeptiert; etwa 40 ms pro 100 Zeilen).</li></ul>",
      cl100: "<ul><li>Sicherheits-Härtung: IPC-Claim-Eigentum (PID + Startzeit, Heartbeat), Hashing und Extraktion über den verifizierten Handle, Reparse-Point-Ablehnung, versiegelte Staged-Update-Datensätze, Redirect-SSRF-Guard, exakte BA-eigene DACL-Schablone.</li><li>Engine: Redirect-bewusste Site-Rule-Caps, Batch-Intake-Watermark, 429/503-Host-Drosselung, Shutdown löst einen hängenden Fsync statt zu hängen.</li><li>Updates: striktes Versionsparsing mit Prerelease-Präzedenz, monotoner signierter Feed, gepinnte Delta-Paket-Identität inkl. mainExe.</li></ul>",
      cl053: "<ul><li>Blind-Review-Sanierung: Pause/Abbruch gewinnt gegen Server-Neustarts, ohne Teil-Daten zu verwerfen; fortgesetzte Downloads behalten strikte Validator-/Total-Prüfungen; Zugangsdaten in Proxy-URLs gelangen nicht mehr über Fehlermeldungen oder Logs nach außen.</li><li>Härtung &amp; Datenschutz: Remote-ZIP-Markierung über den offenen Handle, Papierkorb per IFileOperation, maskierte Proxy-Passwörter, Modal-Fokusfalle, Clipboard-Monitor-Schalter.</li><li>Release-Pipeline: Static-CRT-Import-Scan, Velopack-Delta-Feed, Chrome-MV3-Ladeverifikation der Extension.</li></ul>",
      cl052: "<ul><li>Sicherheits-Härtung: Update-Pakete über einen gesperrten Handle verifiziert, Discovery-Bridge zwischen erhöhten und normalen Rechten, Hash-geschützte Extraktion und Blockierung von Redirects auf private Hosts.</li><li>IPC- &amp; Batch-Fixes: Teil-Batch-Wiederholungen senden akzeptierte Links nicht erneut, Stale-Claim-Race geschlossen, strikte Protokollversion.</li><li>Extension: Sitzungs-Badgezähler für übergebene Downloads; Release-Pipeline gehärtet (unveränderliche Assets, eingeschränkter Signing-Secret).</li></ul>",
      cl051: "<ul><li>Sicherheits- &amp; Engine-Fixes: NTFS-Junction-Schutz, sichere Finalize-Fehlerbehandlung, case-insensitive Site-Rules, ZIP64-Tail-Fetch und explizite Teilfehler bei Batch-Downloads.</li><li>IPC- &amp; Extension-Härtung: Handle-basierte Discovery-Prüfung, begrenzte Start-Deadline, <code>download</code>-Attribut und Cold-Start-Schutz für Einstellungen.</li><li>UI-Feinschliff: Mini-View-DWM-/DPI-/Status-Fixes, ZIP-Preview-Fokus, einheitliche Zeilenhöhe beim Löschen und Windows-Wortnavigation.</li></ul>",
      cl050: "<ul><li>Härtung: Obergrenze beim Lesen der Zwischenablage, DPAPI-Puffer werden genullt, begrenztes Herunterfahren.</li><li>Browser-Erweiterung: schnelleres Batch-Grabbing, Medienfilter angeglichen.</li><li>Winget-Paket eingereicht (Moderator-Freigabe ausstehend), CI-Prüfung bei jedem Push.</li></ul>",
      cl0114: "<ul><li>Sicherheitshärtung für Mark of the Web, Updater-Neustart, Native Host und Archiv-Entpacken.</li><li>Frische Installationen beenden sich jetzt beim Schließen des Fensters.</li><li>Abstände der Mini View auf einem einheitlichen Raster neu aufgebaut.</li></ul>",
      cl0113: "<ul><li>Behoben: Delta-Updates in der App wurden beim Anwenden abgelehnt.</li></ul>",
      cl0112: "<ul><li>Behoben: Starts mit Administratorrechten wurden von der Einzelinstanz-Prüfung blockiert.</li></ul>",
      cl0111: "<ul><li>Tray-Wiederöffnen-Leak behoben, der Fensterzustand am Leben hielt.</li></ul>",
      cl0110: "<ul><li>Großer Performance-Pass: lock-freie Segment-Downloads, doppelt gepufferte Schreibvorgänge, weniger UI-Arbeit pro Tick. Enthält interne Meilensteine 0.1.8/0.1.9 (Härtung, Privatsphäre-Versiegelung).</li></ul>",
      cl017: "<ul><li>Mini-View-Schwebebalken. Enthält 0.1.5/0.1.6: Design-Presets, Härtung, Update-Fixes.</li></ul>",
      cl014: "<ul><li>Delta-Updates in der App per Velopack-Installer, Finalizing-Status, Protokollversion Erweiterung/App.</li></ul>",
      cl013: "<ul><li>Start auf sauberen Windows-Installationen behoben.</li></ul>",
      cl012: "<ul><li>Absturz bei der Download-Ordnerwahl behoben.</li></ul>",
      cl011: "<ul><li>Sicherheit: Mark of the Web auf entpackten Dateien, kein Überschreiben beim Entpacken, Dateinamen- und Erweiterungs-Absenderprüfung.</li></ul>",
      cl010: "<ul><li>Erstes Release: Segment-Downloads, Browser-Erweiterung, Remote-ZIP-Inspektor, Tray-Modus.</li></ul>",
      clFull: "Vollständige Historie: <a href=\"https://github.com/rolarocka/LeanGet/blob/main/CHANGELOG.md\" target=\"_blank\" rel=\"noopener\">CHANGELOG.md auf GitHub</a>",

      aboutTitle: "Von einem Entwickler gebaut.",
      aboutText: "LeanGet wird von <b>einer Person</b> geschrieben — rolarocka, in Osnabrück. Unabhängig, ohne Firma und kostenlos. Deshalb gibt es kein Kontosystem und keine Telemetrie. Fehler und Ideen gehen an <a href=\"mailto:rr.ai.support@gmail.com\">rr.ai.support@gmail.com</a> oder in die GitHub-Issues.",
      finalDownload: "LeanGet herunterladen",
      finalNote: "Noch nicht code-signiert — SmartScreen kann beim ersten Start warnen. <a href=\"#install\">Warum, und wie du den Download prüfst</a>",
      backLink: "← Zurück zu LeanGet",
      footSmall: "© 2026 rolarocka · Freie Software unter GPL-3.0-only, ohne jegliche Gewährleistung. Downloads können bestehende Dateien überschreiben — wichtige Daten sichern und Hash-Verifikation nutzen, wo verfügbar. Benutzung auf eigenes Risiko. Support: rr.ai.support@gmail.com",
      footNav: "Fußzeile",
      footPrivacyPolicy: "Datenschutzerklärung",
      footLegal: "Impressum",
      closeLightbox: "Bildvorschau schließen"
    }
  };

  var lang = "en";
  function t(key) {
    return (I18N[lang] && I18N[lang][key]) || I18N.en[key] || key;
  }

  function initialLang() {
    var m = /[?&]lang=(de|en)\b/.exec(location.search || "");
    if (m) return m[1];
    var nav = (navigator.language || "en").toLowerCase();
    return nav.indexOf("de") === 0 ? "de" : "en";
  }

  var langButtons = Array.prototype.slice.call(document.querySelectorAll("[data-lang]"));
  function applyLang(next, updateUrl) {
    lang = next === "de" ? "de" : "en";
    document.documentElement.lang = lang;
    document.title = t("metaTitle");
    var meta = document.querySelector('meta[name="description"]');
    if (meta) meta.setAttribute("content", t("metaDesc"));

    document.querySelectorAll("[data-i18n]").forEach(function (el) {
      el.innerHTML = t(el.getAttribute("data-i18n"));
    });

    document.querySelectorAll("[data-i18n-attr]").forEach(function (el) {
      el.getAttribute("data-i18n-attr").split(";").forEach(function (pair) {
        var idx = pair.indexOf(":");
        if (idx > 0) {
          el.setAttribute(pair.slice(0, idx).trim(), t(pair.slice(idx + 1).trim()));
        }
      });
    });

    document.querySelectorAll("[data-lang-block]").forEach(function (el) {
      el.hidden = el.getAttribute("data-lang-block") !== lang;
    });

    langButtons.forEach(function (btn) {
      btn.setAttribute("aria-pressed", btn.getAttribute("data-lang") === lang ? "true" : "false");
    });

    if (updateUrl && window.history && history.replaceState) {
      try {
        history.replaceState(null, "", location.pathname + "?lang=" + lang + location.hash);
      } catch (e) { /* sandboxed context may block replaceState */ }
    }

    if (typeof refreshLabLabels === "function") refreshLabLabels();
  }

  langButtons.forEach(function (btn) {
    btn.addEventListener("click", function () {
      applyLang(btn.getAttribute("data-lang"), true);
    });
  });

  /* ========================================================================
     View Routing (home / impressum / datenschutz)
     ======================================================================== */
  var routeMap = {
    impressum: "view-impressum",
    legal: "view-impressum",
    datenschutz: "view-datenschutz",
    "privacy-policy": "view-datenschutz"
  };

  function route() {
    var hash = (location.hash || "").replace("#", "");
    var target = routeMap[hash] || null;
    var home = document.getElementById("view-home");
    if (home) home.hidden = !!target;

    ["view-impressum", "view-datenschutz"].forEach(function (id) {
      var view = document.getElementById(id);
      if (view) view.hidden = id !== target;
    });

    if (target) {
      window.scrollTo({ top: 0, behavior: "instant" });
    } else if (hash && hash !== "top") {
      var el = document.getElementById(hash);
      if (el) el.scrollIntoView();
    }
  }
  window.addEventListener("hashchange", route);

  /* ========================================================================
     Scroll Choreography: Rail, Glass Nav, Hero 3D Perspective & Parallax
     ======================================================================== */
  var nav = document.querySelector(".nav");
  var railFill = document.querySelector(".scroll-rail-fill");
  var stageFrame = document.querySelector(".stage-frame");
  var floatMini = document.querySelector(".float-mini");
  var scrollTicking = false;

  var hasScrollTimeline = window.CSS && CSS.supports && CSS.supports("(animation-timeline: scroll()) and (animation-range: entry)");
  function updateScrollEffects() {
    scrollTicking = false;
    var y = window.scrollY || window.pageYOffset || 0;
    var docH = document.documentElement.scrollHeight - window.innerHeight;
    var ratio = docH > 0 ? Math.min(1, Math.max(0, y / docH)) : 0;

    if (railFill && (reduced || !hasScrollTimeline)) railFill.style.transform = "scaleX(" + ratio.toFixed(4) + ")";
    if (nav) nav.classList.toggle("is-scrolled", y > 16);

    if (!reduced && stageFrame && window.innerWidth > 900) {
      var heroP = Math.min(1, Math.max(0, y / 600));
      var sy = heroP * 18;
      stageFrame.style.transform = "translate3d(0, " + sy.toFixed(1) + "px, 0)";
    } else if (stageFrame) {
      stageFrame.style.transform = "";
    }

    if (!reduced && floatMini && window.innerWidth > 720) {
      var dy = Math.min(28, y * -0.055);
      var dx = Math.min(16, y * 0.02);
      floatMini.style.transform = "translate3d(" + dx.toFixed(1) + "px, " + dy.toFixed(1) + "px, 0)";
    } else if (floatMini) {
      floatMini.style.transform = "";
    }

    if (typeof updateNavSpy === "function") updateNavSpy(y);
  }

  function onScroll() {
    if (!scrollTicking) {
      scrollTicking = true;
      requestAnimationFrame(updateScrollEffects);
    }
  }
  window.addEventListener("scroll", onScroll, { passive: true });
  window.addEventListener("resize", onScroll, { passive: true });
  updateScrollEffects();

  /* ========================================================================
     Staggered Scroll Reveals + Active Nav Spy
     ======================================================================== */
  var revealEls = Array.prototype.slice.call(document.querySelectorAll(".reveal"));
  if (reduced || !("IntersectionObserver" in window)) {
    revealEls.forEach(function (el) { el.classList.add("is-visible"); });
  } else {
    var io = new IntersectionObserver(function (entries) {
      entries.forEach(function (entry) {
        if (entry.isIntersecting) {
          entry.target.classList.add("is-visible");
          io.unobserve(entry.target);
        }
      });
    }, { rootMargin: "0px 0px -8% 0px", threshold: 0.08 });
    revealEls.forEach(function (el) { io.observe(el); });
  }

  var navLinks = Array.prototype.slice.call(document.querySelectorAll(".nav-links a[href^=\"#\"]"));
  var navSections = navLinks.map(function (a) {
    return { link: a, el: document.getElementById(a.getAttribute("href").slice(1)) };
  }).filter(function (item) { return !!item.el; });

  function updateNavSpy(scrollY) {
    if (!navSections || !navSections.length) return;
    var y = (typeof scrollY === "number" ? scrollY : window.scrollY || 0) + 180;
    var active = null;
    for (var i = 0; i < navSections.length; i++) {
      if (navSections[i].el.offsetTop <= y) active = navSections[i].link;
    }
    navLinks.forEach(function (a) {
      a.classList.toggle("is-active", a === active);
    });
  }
  updateNavSpy(window.scrollY || 0);

  /* ========================================================================
     Interactive Dark / Light Screenshot Comparison Slider
     ======================================================================== */
  var compareStage = document.querySelector(".compare-stage");
  var compareRange = document.getElementById("compare-range");
  if (compareStage && compareRange) {
    var setPos = function (val) {
      var clamped = Math.min(100, Math.max(0, Number(val)));
      compareStage.style.setProperty("--pos", clamped + "%");
    };
    compareRange.addEventListener("input", function () { setPos(compareRange.value); });
    setPos(compareRange.value);
  }

  /* Theme preview switchers on Settings & Mini View cards */
  document.querySelectorAll("[data-preview-toggle]").forEach(function (group) {
    var targetImg = document.getElementById(group.getAttribute("data-preview-toggle"));
    var buttons = Array.prototype.slice.call(group.querySelectorAll("button[data-src]"));
    if (!targetImg) return;
    buttons.forEach(function (btn) {
      btn.addEventListener("click", function () {
        targetImg.setAttribute("src", btn.getAttribute("data-src"));
        buttons.forEach(function (b) {
          b.setAttribute("aria-pressed", b === btn ? "true" : "false");
        });
      });
    });
  });

  /* ========================================================================
     Interactive Work-Stealing Segment Simulator + Live SVG Sparkline
     ======================================================================== */
  var segBox = document.getElementById("lab-segs");
  var pctEl = document.getElementById("lab-pct");
  var stateEl = document.getElementById("lab-state");
  var playBtn = document.getElementById("lab-play");
  var sparkPath = document.getElementById("spark-line");
  var sparkArea = document.getElementById("spark-area");
  var chips = Array.prototype.slice.call(document.querySelectorAll("[data-segs]"));

  var count = 4;
  var bars = [];
  var progress = [];
  var speeds = [];
  var sparkSamples = [];
  var raf = null;
  var last = 0;
  var labStateKey = "labReady";
  var playKey = "playRun";

  function refreshLabLabels() {
    if (!stateEl || !playBtn) return;
    var txt = t(labStateKey);
    if (labStateKey === "labReady") {
      txt = txt.replace("{n}", String(count)).replace("{unit}", t(count === 1 ? "unitOne" : "unitMany"));
    }
    stateEl.textContent = txt;
    stateEl.classList.toggle("is-done", labStateKey === "labComplete");
    playBtn.textContent = t(playKey);
  }

  function setLabState(key, play) {
    labStateKey = key;
    if (play) playKey = play;
    refreshLabLabels();
  }

  function renderSpark(values) {
    if (!sparkPath || !sparkArea) return;
    var w = 320;
    var h = 42;
    var n = values.length;
    if (n < 2) {
      sparkPath.setAttribute("d", "M 0 " + h + " L " + w + " " + h);
      sparkArea.setAttribute("d", "M 0 " + h + " L " + w + " " + h + " L " + w + " " + h + " Z");
      return;
    }
    var pts = values.map(function (v, idx) {
      var x = (idx / (Math.max(n - 1, 1))) * w;
      var y = h - Math.min(1, Math.max(0, v)) * (h - 6) - 2;
      return x.toFixed(1) + " " + y.toFixed(1);
    });
    var d = "M " + pts.join(" L ");
    sparkPath.setAttribute("d", d);
    sparkArea.setAttribute("d", d + " L " + w + " " + h + " L 0 " + h + " Z");
  }

  function buildLab() {
    if (!segBox) return;
    segBox.innerHTML = "";
    bars = [];
    progress = [];
    speeds = [];
    sparkSamples = [0.06, 0.06];
    for (var i = 0; i < count; i++) {
      var row = document.createElement("div");
      row.className = "seg";
      var fill = document.createElement("i");
      row.appendChild(fill);
      segBox.appendChild(row);
      bars.push({ row: row, fill: fill });
      progress.push(0);
      speeds.push(0.55 + Math.random() * 0.95);
    }
    renderLab(0, -1);
    renderSpark(sparkSamples);
    setLabState("labReady", "playRun");
  }

  function renderLab(total, stealingIdx) {
    for (var i = 0; i < count; i++) {
      bars[i].fill.style.width = (progress[i] * 100).toFixed(1) + "%";
      var cls = "seg";
      if (progress[i] >= 1) cls += " done";
      else if (i === stealingIdx) cls += " is-stealing";
      bars[i].row.className = cls;
    }
    if (pctEl) pctEl.textContent = Math.round(total * 100) + "%";
  }

  function stepLab(ts) {
    if (!last) last = ts;
    var dt = Math.min(50, ts - last) / 1000;
    last = ts;
    var base = 0.16;
    var done = 0;
    var i;
    var instantRate = 0;

    for (i = 0; i < count; i++) {
      if (progress[i] < 1) {
        var delta = base * speeds[i] * dt * (4 / Math.max(count, 1)) * (count === 1 ? 1 : 1.55);
        progress[i] = Math.min(1, progress[i] + delta);
        instantRate += delta / Math.max(dt, 0.008);
      }
      if (progress[i] >= 1) done++;
    }

    var stealingIdx = -1;
    if (done > 0 && done < count) {
      var min = 2;
      for (i = 0; i < count; i++) {
        if (progress[i] < 1 && progress[i] < min) {
          min = progress[i];
          stealingIdx = i;
        }
      }
      if (stealingIdx >= 0) {
        var boost = base * dt * 1.45;
        progress[stealingIdx] = Math.min(1, progress[stealingIdx] + boost);
        instantRate += boost / Math.max(dt, 0.008);
        if (labStateKey !== "labStealing") setLabState("labStealing");
      }
    }

    var total = 0;
    done = 0;
    for (i = 0; i < count; i++) {
      total += progress[i];
      if (progress[i] >= 1) done++;
    }

    sparkSamples.push(Math.min(1, instantRate / 1.35 + (Math.random() - 0.5) * 0.04));
    if (sparkSamples.length > 48) sparkSamples.shift();
    renderSpark(sparkSamples);
    renderLab(total / count, stealingIdx);

    if (done === count) {
      setLabState("labComplete", "playAgain");
      raf = null;
      last = 0;
      return;
    }
    raf = requestAnimationFrame(stepLab);
  }

  function runLab() {
    if (!segBox) return;
    if (raf) {
      cancelAnimationFrame(raf);
      raf = null;
      last = 0;
      setLabState("labPaused", "playRun");
      return;
    }
    if (progress.every(function (p) { return p >= 1; })) buildLab();
    if (reduced) {
      for (var i = 0; i < count; i++) progress[i] = 1;
      sparkSamples = [0.4, 0.72, 0.85, 0.68, 0.9, 0.5, 0.1];
      renderSpark(sparkSamples);
      renderLab(1, -1);
      setLabState("labComplete", "playAgain");
      return;
    }
    setLabState("labDownloading", "playPause");
    raf = requestAnimationFrame(stepLab);
  }

  chips.forEach(function (chip) {
    chip.addEventListener("click", function () {
      chips.forEach(function (c) {
        c.setAttribute("aria-pressed", c === chip ? "true" : "false");
      });
      count = Number(chip.getAttribute("data-segs"));
      if (raf) {
        cancelAnimationFrame(raf);
        raf = null;
        last = 0;
      }
      buildLab();
    });
  });

  if (playBtn) playBtn.addEventListener("click", runLab);

  /* ========================================================================
     Copy SHA-256 Command Button
     ======================================================================== */
  var copyBtn = document.getElementById("copy-hash-btn");
  var hashCmd = document.getElementById("hash-cmd");
  if (copyBtn && hashCmd) {
    var selectHashText = function () {
      if (!window.getSelection || !document.createRange) return;
      var sel = window.getSelection();
      var range = document.createRange();
      range.selectNodeContents(hashCmd);
      sel.removeAllRanges();
      sel.addRange(range);
    };
    copyBtn.addEventListener("click", function () {
      var text = hashCmd.textContent.trim();
      var showState = function (labelKey, ok) {
        copyBtn.textContent = t(labelKey);
        copyBtn.classList.toggle("is-copied", ok);
        copyBtn.classList.toggle("is-error", !ok);
        setTimeout(function () {
          copyBtn.textContent = t("copyBtn");
          copyBtn.classList.remove("is-copied", "is-error");
        }, 2000);
      };
      var onOk = function () { showState("copiedBtn", true); };
      var onFail = function () {
        selectHashText();
        showState("copyFailBtn", false);
      };
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(text).then(onOk, onFail);
      } else {
        onFail();
      }
    });
  }

  /* ========================================================================
     Image Lightbox
     ======================================================================== */
  var lightbox = document.getElementById("lightbox");
  var lbImg = document.getElementById("lightbox-img");
  var lbCap = document.getElementById("lightbox-cap");
  var lbClose = document.getElementById("lightbox-close");
  var lastTrigger = null;

  function openLightbox(src, alt) {
    if (!lightbox || !lbImg) return;
    lastTrigger = document.activeElement;
    lbImg.setAttribute("src", src);
    lbImg.setAttribute("alt", alt || "");
    if (lbCap) lbCap.textContent = alt || "";
    lightbox.hidden = false;
    requestAnimationFrame(function () { lightbox.classList.add("is-open"); });
    if (lbClose) lbClose.focus();
  }

  function closeLightbox() {
    if (!lightbox || lightbox.hidden) return;
    lightbox.classList.remove("is-open");
    setTimeout(function () {
      lightbox.hidden = true;
      if (lbImg) lbImg.setAttribute("src", "");
      if (lastTrigger && typeof lastTrigger.focus === "function") lastTrigger.focus();
    }, 220);
  }

  document.querySelectorAll("[data-lightbox]").forEach(function (el) {
    el.addEventListener("click", function () {
      var img = el.tagName === "IMG" ? el : el.querySelector("img");
      if (!img) return;
      openLightbox(img.getAttribute("src"), img.getAttribute("alt"));
    });
    el.addEventListener("keydown", function (e) {
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        var img = el.tagName === "IMG" ? el : el.querySelector("img");
        if (img) openLightbox(img.getAttribute("src"), img.getAttribute("alt"));
      }
    });
  });

  if (lbClose) lbClose.addEventListener("click", closeLightbox);
  if (lightbox) {
    lightbox.addEventListener("click", function (e) {
      if (e.target === lightbox) closeLightbox();
    });
  }
  document.addEventListener("keydown", function (e) {
    if (!lightbox || lightbox.hidden) return;
    if (e.key === "Escape") {
      closeLightbox();
    } else if (e.key === "Tab" && lbClose) {
      e.preventDefault();
      lbClose.focus();
    }
  });

  /* ========================================================================
     Boot
     ======================================================================== */
  buildLab();
  applyLang(initialLang(), false);
  route();
})();

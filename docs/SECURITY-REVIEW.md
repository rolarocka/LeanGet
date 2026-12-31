# Security Review — Network, UI, IPC, and Rust

_Last reviewed: 2026-12-31 (post-1.2.0 maintenance verification, branch `maintenance/post-1.2.0-verification` from `main` `ec52e03885c67bb7f833d2bb737e452e33628ca7` = tag `v1.2.0`)_
_Scope: targeted static source review plus resolver, connector, proxy, selected unsafe-boundary regression tests, and headless browser runtime smoke tests. Merged state: PR #2 head `3f2cfc0772384da8aab5b8003aada14f66d893b3` passed check run `52840882161` (`verify` and `audit-dependencies` success, `live-dns-rebinding` skipped) and merged to `main` at `dca3ef5`; PR #3 head `39094790d8ad188597c1fdb4818b4a11de5dd30a` passed check run `52845067282` (same job outcomes) and merged at `ec52e03`; release v1.2.0 was published from that commit by Actions run `52846193504`. Earlier exact-head evidence (PR-CI #182 on `2b980b6cdc141c0492c238db85901109aed66599`: 910 Rust tests passed, 8 ignored) stays attributed to that head only. This is not a full unsafe-code audit or an interactive user-profile/browser installation matrix._

This document records confirmed controls, residual risks, and the next implementation gates. It is not a claim that every security property has been fully audited.

## Executive status

| Area | Finding | Status |
|---|---|---|
| IP address classification | Prefix-based IPv4/IPv6 policy, transition-format handling, and initial literal checks are implemented against the reviewed IANA snapshot. | CI #103 passed on exact branch head |
| GPUI local-resource loading | Reported TextView and CWD-relative menu-icon patterns are not present in the inspected LeanGet UI path. | No direct exposure identified |
| HTTP redirects | Public origins reject local and blocked targets; every hop is checked before its socket request. | Guarded; CI #103 passed |
| DNS rebinding | DNS answers are validated and the accepted address set is passed to reqwest's connector. | Resolver, redirect, and configured-proxy integration tests passed Windows CI #105 |
| Native Messaging / Named Pipe | Framing and size limits, JSON object parsing, typed decoding, extension registration allowlisting, pipe ACL and process trust checks exist. | Strong baseline; retain boundary tests |
| Rust unsafe | Targeted pointer-alignment, ACL-boundary, and owned-handle fixes are implemented and covered by Windows CI. | First-pass fixes verified in CI #115; full contract audit still open |
| Dependency advisories | cargo audit gates release and PR CI. | Implemented; verify each PR run |
| Browser runtime | Headless extension smoke test covers service worker, host permission, content script, popup, and storage on Chrome for Testing and Edge. | CI #130 passed on exact head |

## SEC-NET-01 — DNS rebinding and address classification

**Severity:** Medium residual risk; resolver and registry-based destination policy implemented; exact-commit CI #103 passed.

LeanGet's HTTP clients use a custom reqwest 0.12 resolver. It resolves a hostname once, validates the complete answer set, and returns that exact set to reqwest's connector. Any address currently classified as private/non-public rejects the whole answer set for public DNS names, preventing fallback from a public answer to a private one and avoiding a second independent lookup between validation and connect. The URL hostname remains unchanged for Host, TLS SNI, and certificate validation.

The previous hand-written classifier had incorrect assumptions for NAT64 Local-Use, Teredo, and 6to4, incorrectly blocked ORCHIDv2, and omitted several IANA entries. The branch implementation replaces those ad-hoc checks with an explicit three-way classification and prefix matching:

- IPv4 special-purpose ranges and globally reachable exceptions are handled separately, including the exceptions inside 192.0.0.0/24.
- IPv6 more-specific globally reachable assignments are evaluated before the broad 2001::/23 reservation; ORCHIDv2 (2001:20::/28) is allowed.
- IPv4-mapped and IPv4-translated SIIT addresses, plus NAT64 WKP, decode only standardized fixed IPv4 fields; NAT64 WKP also rejects non-global embedded IPv4 values under RFC 6052.
- NAT64 Local-Use, Teredo, and 6to4 are blocked as complete prefixes; no guessed embedded IPv4 fields are used.
- IPv6 deprecated IPv4-compatible forms, multicast, site-local, and addresses outside global-unicast space are blocked.
- Initial IP-literal URLs are classified before the first socket request. Intentional LAN ranges remain available; blocked special-purpose literals do not.

The registry snapshot and complete policy decision model are documented in [IP-ADDRESS-POLICY.md](IP-ADDRESS-POLICY.md). It distinguishes Destination from Globally Reachable and applies more-specific exceptions before broader blocked prefixes.

The current local-name policy preserves direct LAN use for IP literals, single-label names, .local, .localhost, and .home.arpa. Public-origin redirects reject private literals, explicit local namespaces, and single-label LAN destinations. Redirects originating from an explicitly local initial URL retain the current permissive behavior; this is a separate policy decision requiring dedicated tests.

An explicitly configured proxy is a user-selected trust boundary: its own endpoint may resolve to a private address. When the proxy resolves the destination remotely, LeanGet cannot pin or validate that remote resolution; proxy-side DNS and egress policy remain the proxy operator's responsibility. Ambient system proxies remain disabled.

**Regression coverage on the branch:** table-driven IPv4 and IPv6 registry cases, first/last prefix-edge checks, 192.0.0.0/24 and 2001::/23 more-specific exceptions, mapped/SIIT/NAT64-WKP extraction, and full-prefix rejection for NAT64 Local-Use, Teredo, and 6to4. Initial blocked IP literals are rejected before `client.execute`; explicit loopback/LAN targets remain usable. Existing injected-lookup tests exercise real reqwest requests: a local listener proves that an allowed hostname reaches the injected socket, a public hostname resolving to loopback is rejected before the listener receives a request, and a manually followed redirect hop is independently resolved and rejected when its answer is private. Public-origin redirect checks remain anchored to the original URL.

**Verification:** Windows PR-CI run #103 passed on exact IP-policy implementation head `f4d6e0415ad2a7607e52eeaf3131ec9734e95624`. Run #105 passed on exact proxy-test head `acb564909e9ea5796f9f3d0e0bf69be79abce28c`: dependency audit, formatting, whitespace, repository hygiene, Clippy, Rust tests (899 passed, 7 ignored), extension/feed-signing tests, and third-party license freshness all passed. The configured-proxy integration test proves that the configured proxy endpoint is resolved through the guarded resolver and that the target hostname is not resolved locally. Remote destination resolution remains outside LeanGet's local control. A controlled live external DNS-rebinding exercise later passed on `d9b92ee` (CI run `52833106053`, see Verification record); that live result is attributed to `d9b92ee` only and is not automatically inherited by later commits. Interactive Windows runtime and Chromium profile matrix checks remain open. Verify CI metadata against the exact branch head before treating tests as verified.

## SEC-UI-01 — GPUI ecosystem resource-loading reports

The inspected application depends directly on gpui 0.2.2, not gpui-kit or a GPUI component library. The inspected UI does not render untrusted Markdown/HTML through a TextView-like component. UI SVGs are served by src/ui/assets.rs through an explicit include_bytes! allowlist; unknown asset paths return None.

Therefore, the reported TextView local-file image-loading issue and CWD-relative native menu-icon shadowing issue do not currently map to an identified LeanGet call path. They are useful upstream security lessons, not confirmed LeanGet vulnerabilities.

Guardrails for future UI work:

- Do not render untrusted Markdown/HTML with implicit local-file or filesystem resource resolution.
- Any future remote image resolver must use an explicit scheme/host policy and must not read file:// or arbitrary absolute paths by default.
- Keep shipped UI assets embedded or loaded from explicit trusted absolute paths; do not resolve relative asset names from the process CWD.
- Re-check upstream fixes and the actual dependency path before adopting a GPUI component that introduces rich text, images, or native menus.

Changing the process CWD is not a substitute for safe asset resolution.

## SEC-IPC-01 — Browser bridge validation

The current bridge has independent controls: Native Messaging length framing and a 256 KiB message cap in leanget_host.exe, rejection of line breaks and non-object JSON before forwarding, typed command decoding in src/io/ipc.rs, bounded batch size, extension-ID registration allowlisting, and per-user Named Pipe ACL/process trust checks.

Keep these as separate trust boundaries. A syntactically valid JSON object is not authenticated merely because it parses. Future IPC commands must be added to the typed decoder with explicit field, enum, URL, and resource-limit validation; unknown commands and protocol versions must fail closed.

A Tauri iframe/AES-GCM isolation layer is not directly applicable to Chromium Native Messaging plus a Windows Named Pipe.

## SEC-RUST-01 — Unsafe contracts and parser fuzzing

The repository's coding rules keep Win32/COM unsafe blocks inside `src/io/`, with a documented exception for the small standalone Native Messaging host. That containment is useful, but it does not prove every unsafe contract is correct.

A targeted first-pass review of pointer alignment, variable-length ACL parsing, and handle ownership found and fixed four issues:

1. **Misaligned rename buffer.** `src/io/win32_file.rs::rename_via_handle` cast a `Vec<u8>` allocation to `FILE_RENAME_INFO` and dereferenced it, although `Vec<u8>` guarantees only byte alignment. Commit `3e5d612ca4398ebec7b3400dd670dc870f6b51b6` uses zeroed `Vec<usize>` backing storage, providing native-word alignment while still passing the exact byte length to Win32.
2. **Token SID buffer alignment.** `src/io/ipc_trust.rs::token_info_buffer` allocated `TOKEN_USER` / `TOKEN_OWNER` data in `Vec<u8>`. The structures contain SID pointers into the returned buffer; using byte-aligned backing storage did not establish the alignment expected by the SID consumers. Commit `3e3e7ab0aaec1a6820961436e41c607294a6f4af` changes the backing allocation to `Vec<usize>`, preserves the API-reported byte length, and rejects inconsistent returned lengths.
3. **ACL/ACE bounds and alignment.** `allow_sids_of_dacl` originally checked the ACE's claimed size against the embedded SID length but did not independently constrain it to the containing ACL's bytes-in-use. The parser now checks `AclBytesInUse` against `ACL.AclSize`, ensures each ACE pointer and size remain inside that range, verifies the fixed ACE and SID lengths, and rejects non-DWORD-aligned ACL/ACE addresses and `AceSize` values. Regression coverage includes undersized fixed records, truncated SIDs, misaligned ACE sizes, and ACE sizes extending past the ACL. Commits `3e3e7ab0aaec1a6820961436e41c607294a6f4af` and `34e323a9ad38e3901ead51cacf9b589b0f1e2d86` contain these changes.
4. **Duplicable owning HANDLE wrappers.** `OwnedProcessHandle` and `OwnedTokenHandle` exposed their raw `HANDLE` as public tuple fields and allowed safe construction of multiple apparent owners. They are now crate-private with private fields, explicit unsafe `from_raw` ownership transfer, and read-only `as_handle` access. Commits `1d84b790a21fd85077a7e4ac8e31fdebcb05c3b0` through `6720805c7bb4dccfb41eb9db20be5309bc7b8af1` complete the encapsulation and update callers.

5. **Rejected DPAPI plaintext copy.** `unseal_from_storage` previously passed the DPAPI plaintext `Vec<u8>` directly to `String::from_utf8`. On invalid UTF-8, `FromUtf8Error` owned the rejected secret bytes and dropping the error freed that allocation without clearing it. The error path now takes the bytes back, overwrites them with the existing volatile-zeroing helper, and returns a generic error that does not include plaintext. Commit `55fe16b589aa843b89cbb08ad7483b5c4096d486` contains the fix; commit `200a8ea2c55a4142cd1df7dcb436a064f998538c` adds a Windows DPAPI regression test using a valid sealed non-UTF-8 payload.

Historical Windows PR-CI run #130 passed on exact head `4925b281dd4613bd7d670cee68b1bef37a3a9f95`: 902 Rust tests passed, 8 were ignored, and Chrome/Edge headless browser smoke tests passed. The DPAPI invalid-UTF-8 zeroization regression test is included in that exact head. PR-CI #182 on head `2b980b6cdc141c0492c238db85901109aed66599` passed: 910 Rust tests passed, 8 ignored; dependency audit, formatting, hygiene, Clippy, extension/feed-signing tests, Chrome for Testing runtime smoke test, and third-party license freshness passed; the opt-in live DNS-rebinding job was skipped. The final PR #2 head `3f2cfc0772384da8aab5b8003aada14f66d893b3` passed check run `52840882161` before merging at `dca3ef5`.

This remains a targeted first-pass review, not a complete audit of every unsafe block. The review also inspected the DPAPI allocation guards, clipboard global-memory lock lifetime, token/SID and ACL buffer handling, COM task-memory guards, tray-window userdata lifetime, and Named Pipe handle transfers; no additional confirmed pointer-lifetime or alignment defect was established in those inspected paths. The repository already has deterministic mutated-corpus tests in `tests/parser_fuzz.rs` for filename, ZIP, log-redaction, and IPC parsing; no separate libFuzzer/cargo-fuzz campaign or Miri run has been performed. A complete follow-up audit should still enumerate every unsafe contract and record invariants for pointer validity, alignment, aliasing, ownership, lifetime, and OS handle validity. Apply Miri only to suitable platform-independent code.

No claim of a completed unsafe audit, Miri run, or dedicated fuzz campaign is made here.

## SEC-SUPPLY-01 — Dependency advisory checks

The repository has a RustSec audit job in .github/workflows/release.yml and documented exceptions in .cargo/audit.toml. PR CI also installs pinned cargo-audit 0.23.0 and runs cargo audit.

Do not remove advisory exceptions without checking whether the dependency path and affected API remain present. Evaluate cargo-deny separately once license, source, and duplicate-dependency policies are defined.

## Verification record

- Static source review and the documented address-policy implementation review completed for the paths cited above. This is not a claim that the separate unsafe-code audit, Miri, or fuzzing work is complete.
- CI run #94 historically failed at the tracked-file whitespace check; that documentation issue was corrected. CI #95 passed the corrected documentation commit, and CI #103 passed the exact IP-policy implementation head with all jobs green.
- Headless runtime smoke tests passed on Chrome for Testing 159.0.8154.112 and Edge 159.0.4402.55 in exact-head CI #130. This verifies extension loading, service worker, host permission, content script, popup, and storage; it does not verify interactive installation into an existing user profile or Brave. The configured-proxy integration test passed in CI #105; the DPAPI invalid-UTF-8 zeroization fix and regression test passed exact-head CI #130.
- Controlled live external DNS rebinding passed in CI run `52833106053` (`d9b92ee`, `audit-dependencies` / `verify` / `live-dns-rebinding` all `success`; `core::http::tests::live_external_dns_rebinding_never_reaches_loopback` 1 passed in `29.93s`). Note: `verify` in that run executed before the `Alt+Click` bypass fix `9ad0cec` under `extension/`.
- Automatic PR CI run `52839591702` on `34f52ee` (after `Alt+Click` fix `9ad0cec`) is green: `audit-dependencies` `success`, `verify` (including `Chromium extension runtime tests`) `success`, `live-dns-rebinding` `skipped` (HTTP/DNS code unchanged since `d9b92ee`, so run `52833106053` continues to cover the live DNS-rebinding probe). Manual interactive browser profile checks remain open.
- Local automated verification against the post-`d9b92ee` `Alt+Click` fix passed on Windows 11 IoT Enterprise LTSC 24H2 (Build 26100.10253) with Chrome for Testing `159.0.8154.59` and Edge `159.0.4402.78` (`extension/browser-e2e.js` with `LEANGET_CHROME_PATH`, plus isolated CDP tests A–E for same- and cross-origin `Alt+Click`, one-shot consume, and burst behavior). Miri (unavailable on installed Windows toolchains and not applicable to Win32 FFI) and a dedicated fuzz campaign have not been performed.

## Remaining verification

1. Verify interactive installation, native-host behavior, permission revocation, cookie scope, and post-fix `Alt+Click` in real user profiles on supported Chrome, Edge, and Brave versions; the headless CI smoke test and isolated CDP test are not substitutes.
2. Complete the separate unsafe-code contract audit; run Miri where applicable on portable code and fuzz campaigns for parser and metadata boundaries.
3. Keep all follow-up results tied to an exact commit; do not infer runtime coverage from passing injected-resolver tests or the configured-proxy integration.
4. Known `1.2.0` residual limits: `all_frames: true` remains intentionally disabled in `extension/manifest.json` (`Alt+Click` inside iframes is out of scope), and `src/core/archive.rs` has no blanket wall-clock processing-time timeout (existing size, entry-count, ratio, reparse-point, and cooperative cancellation limits remain active; a blanket timeout would abort legitimate large extractions on slow drives/AV scans, so work is bounded in bytes instead). Post-1.2.0 maintenance additionally bounds the whole decompressed TAR stream (headers, PAX/longname records and skipped-entry payloads included) and skips the MOTW retry sleep on volumes without named streams; both are covered by new regression tests on the maintenance branch and remain UNVERIFIED on Windows until the PC gates run.

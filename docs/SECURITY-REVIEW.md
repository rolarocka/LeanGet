# Security Review — Network, UI, IPC, and Rust

_Last reviewed: 2027-01-02 (published `v1.3.0` at `main` `822f1ba1110cfb74b8a527ba4db05096f5461596`; full static `unsafe`-contract audit completed on `audit/unsafe-contracts`, Slice 1 committed at `47b25af`, Slice 2 completed on `audit/unsafe-contracts`)_
_Scope: targeted static source review plus resolver, connector, proxy, complete static `unsafe`-contract audit across all 14 `unsafe`-containing files (100% contained in `src/io/` plus the narrow `src/bin/leanget_host.rs` exception), fault-injection and Windows FS-race regression tests, deterministic parser-fuzz corpora, and headless browser runtime smoke tests. Published state: `v1.3.0` merged to `main` at `822f1ba` (PR #10, CI runs `53306998613` / `53307703676` `success`, `live-dns-rebinding` `skipped`; Release run `53307714245` `success`, 10 assets). Earlier evidence stays attributed to its exact commit: `v1.2.2` (`8b0da47ba2688f35ac944af9a627b223294bd14b`, PR #8 `2358a1a` + PR #9 `ab83399`, CI run `53192798664`, Release run `53192815315`, 10 assets), `v1.2.1` (`926ef94041598b802d31b0e8bfabd316dd758e2c`, PR #4 check run `52963025306`, push CI `52964058601`), controlled live DNS rebinding on `d9b92ee` (CI run `52833106053`), PR-CI #182 on `2b980b6cdc141c0492c238db85901109aed66599` (910 Rust tests passed, 8 ignored), PR #2 at `dca3ef5` (check run `52840882161`), PR #3 at `ec52e03` (check run `52845067282`), and release `v1.2.0` (run `52846193504`). This is not a Miri run, a dedicated `cargo-fuzz` campaign, or an interactive multi-browser/multi-user installation matrix._

This document records confirmed controls, residual risks, and the next implementation gates. It is not a claim that every security property has been fully audited.

## Executive status

| Area | Finding | Status |
|---|---|---|
| IP address classification | Prefix-based IPv4/IPv6 policy, transition-format handling, and initial literal checks are implemented against the reviewed IANA snapshot. | CI #103 passed on exact branch head |
| GPUI local-resource loading | Reported TextView and CWD-relative menu-icon patterns are not present in the inspected LeanGet UI path. | No direct exposure identified |
| HTTP redirects | Public origins reject local and blocked targets; every hop is checked before its socket request. | Guarded; CI #103 passed |
| DNS rebinding | DNS answers are validated and the accepted address set is passed to reqwest's connector. | Resolver, redirect, and configured-proxy integration tests passed Windows CI #105 |
| Native Messaging / Named Pipe | Framing and size limits, JSON object parsing, typed decoding, extension registration allowlisting, pipe ACL and process trust checks exist. | Strong baseline; retain boundary tests |
| Rust unsafe | Complete static `unsafe`-contract audit across all 14 files (`src/io/` + `src/bin/leanget_host.rs`) finished on `audit/unsafe-contracts` (Slice 1 `47b25af`, Slice 2 completed on `audit/unsafe-contracts`); zero P1 UB/UAF/double-free findings. | Static contract audit complete; Miri and `cargo-fuzz` remain open |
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

A follow-up **complete static `unsafe`-contract audit** on branch `audit/unsafe-contracts` (off `v1.3.0` `822f1ba`) inspected every `unsafe` block and `unsafe fn` across all 14 `unsafe`-containing files (100% contained in `src/io/` plus the narrow `src/bin/leanget_host.rs` exception) against the six invariants (pointer validity/bounds, alignment, aliasing/mutability, ownership/lifetime/RAII, OS handle validity, and accurate `// SAFETY:` contracts). **No P1 UB, use-after-free, or double-free defects were found.** Findings fixed:

- **Slice 1 (`47b25af`, security/memory/handle/ACL core — 7 files + `src/io/ipc/tests.rs`):**
  - P2 (`src/io/atomic_fs.rs`): `write_zone_stream_via_handle` now checks `status.0 < 0 || ads_handle.is_invalid()` before `File::from_raw_handle`.
  - P3 (`src/io/ipc_trust.rs`): added RAII `DescriptorGuard` (`LocalFree` on `Drop`) in `read_discovery_handle_safe` and sharpened the `sid_ptr.add(1).read()` bounds contract.
  - P3 (`src/io/win32_file.rs`): `rename_via_handle` now uses checked `u32::try_from` for `FileNameLength`/`total` and documents `usize` alignment for `FILE_RENAME_INFO`.
  - P3 (`src/io/ipc/tests.rs`): added missing `// SAFETY:` comments, asserted `!ace_ptr.is_null()`, and replaced `&*` with `read_unaligned()` in `assert_pipe_dacl_aces`.
  - P3 (`src/io/long_path.rs`): sharpened `// SAFETY:` contract (`w!`-literals, 4-byte `REG_DWORD`). `src/bin/leanget_host.rs`, `src/io/dpapi.rs`, and `src/io/ipc.rs` were clean (minor test-only note in `leanget_host.rs::write_discovery_fixture` left untouched).
- **Slice 2 (completed on `audit/unsafe-contracts`, remaining 6 Win32/COM/UI files):**
  - P2 (`src/io/win32_clipboard.rs`): `try_read_text` now explicitly checks `ptr.cast::<u16>().is_aligned()` before `std::slice::from_raw_parts::<u16>` (unlocking and returning `NoText` if misaligned), plus sharpened `// SAFETY:` contract covering non-null, alignment, `MAX_CLIPBOARD_UTF16_UNITS` cap, lock lifetime, and `CloseClipboard` pairing.
  - P3 (`src/io/diag.rs`, `src/io/win32_shell.rs`, `src/io/native_host_reg.rs`, `src/io/win32_window.rs`, `src/io/win32_tray.rs`): clean (no soundness/leak/handle bugs); tightened `// SAFETY:` contracts covering same-thread `CrossProcessGuard::drop`, `SHOpenFolderAndSelectItems` borrow semantics and `ShellExecuteW` NUL/error conventions, `RegGetValueW` buffer capacity/clamping and `RegCreateKeyExW`/`RegCloseKey` pairing, `TaskbarProgress` drop order (`list` before `_com`), `GetTickCount64` extern ABI, and `tray_wnd_proc` shared `&TrayShared` re-entrancy lifetime.

The repository already has deterministic mutated-corpus tests in `tests/parser_fuzz.rs`, `src/core/http/tests.rs`, and `src/core/part_file.rs` (filename, ZIP/ZIP64, `decompress_entry`, `Content-Range`, `ETag`/validators, `Retry-After`, `PartMeta`/partitions, log redaction, and IPC parsing). No separate libFuzzer/`cargo-fuzz` campaign or Miri run has been performed (Miri is not applicable to Win32 FFI).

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

## Accepted residual risks (post-1.2.1 review, 2026-12-31)

Recorded explicitly so they are decisions, not oversights. Origin: ChatGPT hardening investigation 2026-12-31, counter-checked against the `main` code; no confirmed critical vulnerability was found.

- **Slow-drip connections (D-01, optional budget implemented).** The 30 s read idle timeout (`src/core/engine.rs`) is re-armed by every non-empty chunk (`src/core/ranged.rs`), so by default a server sending 1 byte every 29 s can still hold a worker. A minimum-progress-rate floor remains rejected because it would break legitimate slow connections and the deliberate Focus Mode throttle. Instead, an optional per-connection time budget (`Config::max_connection_secs`, default `None`, `Some(0)` normalized to `None`, non-zero values clamped to `60..=86_400`) is implemented on `feat/slow-drip-budget` for both ranged and single-stream transfer loops: once armed at stream start it is never reset by incoming chunks, flushes committed bytes on expiry, and fails without retrying as `"connection time budget exceeded"` (distinct from `"read idle timeout"`), covered by deterministic regression tests while leaving Focus Mode and intentionally slow links unaffected.
- **Update downgrade residual (LG-R13-009, accepted).** If `feed_highest_version.txt` in `%APPDATA%\LeanGet` is deleted, the next feed check is treated as first-seen and an older correctly signed feed can be accepted again; a corrupt file is fail-closed. Exploiting this needs write access to the per-user app-data directory, i.e. the same user. A version floor from `CARGO_PKG_VERSION` would be small but is optional; not scheduled.
- **Disk-full & FS-race test coverage (automated; real volume checks still open).** Write errors propagate as segment failures, offsets advance only after successful writes, and a `sync_data` failure aborts before the rename. On `fix/hardening-review-findings`, `cargo test` now runs deterministic `#[cfg(test)]` fault-injection tests for short writes, `WriteZero`, `ERROR_DISK_FULL` (`112`) on ranged and single-stream writes, periodic/final `sync_data` failures, and final-rename failures (`16661a3`), automated Windows FS-race tests for dir-symlink swap, symlinked `.part`, exclusively locked `.part` without abort, and Remote-ZIP reparse-point root/subdirectory refusal (`9f22177`), and expanded deterministic parser-fuzz corpora (`Content-Range`, `ETag`/validators, `Retry-After`, `PartMeta`/partitions, ZIP64 extra field, and `decompress_entry`). Real NTFS volume-full and exFAT VHDX MOTW checks on a physical/VM volume remain `UNVERIFIED`.
- **No blanket extraction wall-clock timeout (A-01, rejected).** Archive work is bounded in bytes, entries, ratio and decompressed-stream budget instead; a blanket timeout would abort legitimate large extractions on slow drives or under AV scans. Decision stands; do not reopen without measurements.
- **Extension permissions (B-01, product decision).** `cookies` plus `http://*/*` / `https://*/*` host permissions are deliberate and recorded in [BROWSER-PERMISSIONS-AUDIT.md](BROWSER-PERMISSIONS-AUDIT.md) with the cookie filtering that bounds them. Optional per-site host permissions are a future product decision, not a patch.
- **Native Messaging origin trust (implemented, runtime unverified).** `allowed_origins` enforcement exists in code: pinned extension ID, allowlist of pinned/store/configured IDs, manifest construction, and registration for Chrome, Brave and Edge with all-or-nothing rollback and unit tests (`src/io/native_host_reg.rs`). Store IDs stay `None` until the listings are live. What remains open is runtime verification in real profiles (PC gate below), not implementation.
- **Installer Authenticode (decided).** No signing, decided 2026-12-01 (RUNBOOK section 1); SmartScreen is disclosed in the README and update integrity rests on the Ed25519-signed feed. Revisit before wider distribution or a Store listing, not as a code slice.
- **Known residual limits:** `all_frames: true` remains intentionally disabled in `extension/manifest.json` (`Alt+Click` inside iframes is out of scope). Post-1.2.0 maintenance bounds the whole decompressed TAR stream (headers, PAX/longname records and skipped-entry payloads included) and skips the MOTW retry sleep on volumes without named streams; both are covered by regression tests and passed Windows CI on `main` (push run `52964058601`); the interactive PC checks below remain open.

## Remaining verification (PC gates, NOT RUN)

1. Installed-app delta update and rollback/manipulation cases in Windows Sandbox (modified package or digest record, removed package, aborted apply, state after restart). The `1.2.0` -> `1.2.1` happy-path update passed on the PC (`WINDOWS-VERIFICATION.md` section 13); Velopack owns rollback; verify it, do not build a second updater.
2. Real Edge and Brave user profiles, second-user Named Pipe refusal, host-manifest rename, and `HTTPS->HTTP` `Secure`-cookie downgrade (`WINDOWS-VERIFICATION.md` sections 5, 12, 13). Chrome `159.0.8154.113` interactive verification passed on `v1.2.1` (`WINDOWS-VERIFICATION.md` section 13); Edge, Brave, and second-user checks remain open.
3. Real NTFS volume-full and exFAT VHDX MOTW checks on the PC (automated `ERROR_DISK_FULL`, lock, symlink/reparse, and directory-swap tests run in `cargo test` on `fix/hardening-review-findings`; see `WINDOWS-VERIFICATION.md` section 14).
4. Live DNS-rebinding exercise at the exact release commit (`v1.3.0` `822f1ba` or the next release commit; the earlier live pass is attributed to `d9b92ee` only; skipped jobs are not passes).
5. Static `unsafe`-contract audit is complete across all 14 files on `audit/unsafe-contracts` (see `SEC-RUST-01`); Miri (where applicable on portable code) and dedicated libFuzzer/`cargo-fuzz` campaigns beyond the deterministic in-tree corpus tests remain open.
6. Keep all follow-up results tied to an exact commit; do not infer runtime coverage from passing injected-resolver tests or the configured-proxy integration.

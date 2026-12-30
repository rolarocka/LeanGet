# Security Review — Network, UI, IPC, and Rust

_Last reviewed: 2026-12-30_
_Scope: static source review plus the resolver/connector integration tests present on the PR branch. The registry-based address classifier and initial IP-literal checks passed exact-commit Windows PR-CI run #103 on `f4d6e0415ad2a7607e52eeaf3131ec9734e95624`._

This document records confirmed controls, residual risks, and the next implementation gates. It is not a claim that every security property has been fully audited.

## Executive status

| Area | Finding | Status |
|---|---|---|
| IP address classification | Prefix-based IPv4/IPv6 policy, transition-format handling, and initial literal checks are implemented against the reviewed IANA snapshot. | CI #103 passed on exact branch head |
| GPUI local-resource loading | Reported TextView and CWD-relative menu-icon patterns are not present in the inspected LeanGet UI path. | No direct exposure identified |
| HTTP redirects | Public origins reject local and blocked targets; every hop is checked before its socket request. | Guarded; CI #103 passed |
| DNS rebinding | DNS answers are validated and the accepted address set is passed to reqwest's connector. | Integration tests exist; Windows CI verification required |
| Native Messaging / Named Pipe | Framing and size limits, JSON object parsing, typed decoding, extension registration allowlisting, pipe ACL and process trust checks exist. | Strong baseline; retain boundary tests |
| Rust unsafe | Project rules confine Win32/COM unsafe code to src/io/ plus the documented standalone-host exception. | Full contract audit still open |
| Dependency advisories | cargo audit gates release and PR CI. | Implemented; verify each PR run |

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

**Verification:** Windows PR-CI run #103 passed on exact branch head `f4d6e0415ad2a7607e52eeaf3131ec9734e95624`: dependency audit, formatting, whitespace, repository hygiene, Clippy, Rust tests, extension/feed-signing tests, and third-party license freshness. The Rust test binaries reported 898 passed and 7 ignored, with zero failures. No live external DNS-rebinding exercise, interactive Windows runtime, or Chromium matrix has been performed. The configured-proxy test covers the proxy-host exemption only; remote destination resolution remains outside LeanGet's local control. Verify CI metadata against the exact branch head before treating tests as verified.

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

The repository's coding rules keep Win32/COM unsafe blocks inside src/io/, with a documented exception for the small standalone Native Messaging host. That containment is useful, but it does not prove every unsafe contract is correct.

A complete follow-up audit should enumerate every unsafe block and record invariants for pointer validity, alignment, aliasing, ownership, lifetime, and OS handle validity. Apply Miri only to suitable platform-independent code. Fuzz parser boundaries such as archive metadata and persisted/IPC deserialization where a stable, bounded harness can be built.

No claim of a completed unsafe audit, Miri run, or fuzz campaign is made here.

## SEC-SUPPLY-01 — Dependency advisory checks

The repository has a RustSec audit job in .github/workflows/release.yml and documented exceptions in .cargo/audit.toml. PR CI also installs pinned cargo-audit 0.23.0 and runs cargo audit.

Do not remove advisory exceptions without checking whether the dependency path and affected API remain present. Evaluate cargo-deny separately once license, source, and duplicate-dependency policies are defined.

## Verification record

- Static source review and the documented address-policy implementation review completed for the paths cited above. This is not a claim that the separate unsafe-code audit, Miri, or fuzzing work is complete.
- CI run #94 historically failed at the tracked-file whitespace check; that documentation issue was corrected. CI #95 passed the corrected documentation commit, and CI #103 passed the exact IP-policy implementation head with all jobs green.
- Windows interactive runtime, Chromium matrix, Miri, fuzzing, live external DNS rebinding, and an end-to-end configured-proxy integration test have not been performed.

## Remaining verification

1. Add an end-to-end configured-proxy test or explicitly defer it with a documented rationale. Local DNS pinning does not validate target resolution performed remotely by a trusted proxy.
2. Perform a controlled live external DNS-rebinding exercise against the pinned connector path.
3. Verify interactive Windows runtime behavior and the supported Chromium browser matrix.
4. Run the separate unsafe-code audit, Miri where applicable, and fuzz campaigns for parser and metadata boundaries.
5. Keep all follow-up results tied to an exact commit; do not infer runtime coverage from the passing static and injected-resolver tests.

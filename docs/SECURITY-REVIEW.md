# Security Review — Network, UI, IPC, and Rust

_Last reviewed: 2026-12-30_  
_Scope: static review of the current LeanGet tree; no code execution or Windows runtime verification in this review._

This document records confirmed controls, residual risks, and the next implementation gates. It is intentionally not a claim that every security property has been fully audited.

## Executive status

| Area | Finding | Status |
|---|---|---|
| GPUI local-resource loading | The reported TextView and CWD-relative menu-icon patterns are not present in the inspected LeanGet UI path. | No direct exposure identified |
| HTTP redirects | Scheme downgrade/foreign schemes and public-to-private literal/local redirect targets are rejected. | Existing protection |
| DNS rebinding | Hostnames are not resolved and pinned by LeanGet before the connection. | Open residual risk |
| Native Messaging / Named Pipe | Message framing and size limits, JSON object parsing, typed command decoding, extension registration allowlisting, pipe ACL and process trust checks exist. | Strong baseline; retain boundary tests |
| Rust unsafe | Project rules confine Win32/COM unsafe code to `src/io/` plus the documented standalone-host exception. | Full contract audit still open |
| Dependency advisories | `cargo audit` already gates release builds. | This phase adds it to PR CI |

## Findings

### SEC-NET-01 — DNS rebinding is not prevented for hostname targets

**Severity:** Medium residual risk; prioritize before claiming SSRF resistance.

The current `is_private_or_linklocal_host()` helper classifies IP literals and local names (`localhost`, `*.localhost`, `*.local`). It deliberately does not resolve ordinary hostnames. The code comment in `src/core/http.rs` explicitly records that a public hostname resolving or rebinding to a private address is not detected because reqwest performs DNS resolution internally.

The manual redirect loop does provide meaningful protection: it rejects unsupported schemes, HTTPS-to-HTTP downgrades, and redirects from an originally public URL to private/link-local IP literals or local hostnames. That check does not close the initial-host DNS gap, nor does it pin a validated DNS answer to the socket connection.

**Impact:** A public-looking URL can resolve to a loopback, private, link-local, or otherwise non-public address. A desktop download manager is not a general-purpose server-side proxy, but browser-triggered or otherwise untrusted URLs can still cause requests to local network services.

**Required design before implementation:**

1. Resolve each hostname under a controlled resolver path immediately before connection establishment.
2. Reject a hostname classified as public if any candidate address is in a blocked/non-public range; do not validate one answer and let reqwest independently resolve another.
3. Bind the exact validated address set to the connection resolver for that request/host, preserving the original hostname for HTTP Host, TLS SNI, and certificate validation.
4. Repeat the policy for every manually followed redirect hop.
5. Define the explicit-proxy trust boundary. When a proxy resolves the destination remotely, local DNS pinning cannot validate the proxy's target resolution; the configured proxy must either be treated as trusted or have a separately enforceable policy.
6. Preserve intentional direct LAN downloads. Do not globally reject private IP literals or local hostnames supplied as the original destination without a deliberate product decision.

**Required regression cases:** public hostname resolving only to private addresses; mixed public/private answers; answer changes between validation and connect; IPv4 and IPv6 special ranges; IPv4-mapped IPv6; redirects to private literals and hostnames; direct user-entered LAN destinations; explicit proxy behavior. Use a deterministic injected resolver rather than public DNS.

No DNS-pinning change is included in this phase. A preflight lookup without connection pinning would create a false sense of security and leave the TOCTOU flaw intact.

### SEC-UI-01 — GPUI ecosystem resource-loading reports

The inspected application depends directly on `gpui = 0.2.2`, not `gpui-kit` or a GPUI component library. The inspected UI does not render untrusted Markdown/HTML through a TextView-like component. UI SVGs are served by `src/ui/assets.rs` through an explicit `include_bytes!` allowlist; unknown asset paths return `None`.

Therefore, the reported TextView local-file image-loading issue and CWD-relative native menu-icon shadowing issue do not currently map to an identified LeanGet call path. They are useful upstream security lessons, not confirmed LeanGet vulnerabilities.

**Guardrails for future UI work:**

- Do not render untrusted Markdown/HTML with implicit local-file or filesystem resource resolution.
- Any future remote image resolver must use an explicit scheme/host policy and must not read `file://` or arbitrary absolute paths by default.
- Keep shipped UI assets embedded or loaded from explicit trusted absolute paths; do not resolve relative asset names from the process CWD.
- Re-check the upstream fixes and the actual dependency path before adopting a GPUI component that introduces rich text, images, or native menus.

Changing the process CWD is not proposed as a substitute for safe asset resolution.

### SEC-IPC-01 — Browser bridge validation

The current bridge has several independent controls: Native Messaging length framing and a 256 KiB message cap in `leanget_host.exe`, rejection of line breaks and non-object JSON before forwarding, typed command decoding in `src/io/ipc.rs`, a bounded batch size, extension-ID registration allowlisting, and per-user Named Pipe ACL/process trust checks.

Keep these as separate trust boundaries. A syntactically valid JSON object is not authenticated merely because it parses. Future IPC commands must be added to the typed decoder with explicit field, enum, URL, and resource-limit validation; unknown commands and protocol versions must fail closed.

A Tauri iframe/AES-GCM isolation layer is not directly applicable to Chromium Native Messaging plus a Windows Named Pipe and is not recommended here.

### SEC-RUST-01 — Unsafe contracts and parser fuzzing

The repository's coding rules keep Win32/COM unsafe blocks inside `src/io/`, with a documented exception for the small standalone Native Messaging host. That containment is useful, but it is not itself a proof that every unsafe contract is correct.

A complete follow-up audit should enumerate every unsafe block and record the invariants for pointer validity, alignment, aliasing, ownership, lifetime, and OS handle validity. Apply Miri only to suitable platform-independent code; Windows API calls cannot be meaningfully validated by simply running the Windows-specific binary under Miri. Fuzz parser boundaries such as archive metadata and persisted/IPC deserialization where a stable, bounded harness can be built.

No claim of a completed unsafe audit, Miri run, or fuzz campaign is made in this review.

### SEC-SUPPLY-01 — Dependency advisory checks

The repository already has a RustSec audit job in `.github/workflows/release.yml`, and `.cargo/audit.toml` contains documented advisory exceptions tied to specific dependency paths and unused APIs. This phase adds a separate PR-CI gate using pinned `cargo-audit 0.23.0`, so new advisories are detected before release.

Do not remove existing advisory exceptions without checking whether the dependency path and affected API are still present. Evaluate `cargo-deny` separately once the project has explicit license, source, and duplicate-dependency policy decisions; adding a tool without a maintained policy would create noise rather than security.

## Verification record

- Static source review: completed for the paths cited above.
- RustSec PR-CI job: added, not executed in this session.
- Unit/Node test suites: not executed in this session.
- Windows runtime, Chromium matrix, Miri, and fuzzing: not executed.
- DNS-rebinding protection: remains open and must not be described as implemented.

## Next implementation gate

Implement DNS resolution and connection pinning behind a testable resolver abstraction, then prove the policy with deterministic resolver tests before enabling it for all download, update, and Remote ZIP requests. Preserve explicit LAN and proxy semantics as first-class test cases.

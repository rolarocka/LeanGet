# LeanGet Technical Roadmap

_Last reviewed: 2026-12-30_

## Purpose

This roadmap prioritizes reliability, security, measurable performance, and maintainability without destabilizing LeanGet's existing architecture. It is an engineering plan, not a commitment to implement every item regardless of evidence.

The current codebase already contains substantial safeguards and automated verification. Before adding mechanisms, inspect the existing implementation and tests, then close demonstrated gaps.

## Priority overview

| Priority | Workstream | Intended outcome |
|---|---|---|
| P0 | Browser extension permissions and data handling | Minimize privilege while preserving authenticated downloads |
| P0 | Download integrity and recovery | Demonstrate correct behavior under hostile and unreliable HTTP conditions |
| P1 | Filesystem, archive, and IPC security | Strengthen boundary and resource-exhaustion guarantees |
| P1 | Network egress and DNS integrity | Prevent public hostnames from reaching private addresses through DNS rebinding |
| P1 | Reproducible performance benchmarks | Measure throughput and resource use before optimizing |
| P2 | Maintainability and dependency hygiene | Reduce change risk without unnecessary abstraction |
| P2 | Diagnostics and UX | Make failures easier to understand and report safely |

P0 items should be addressed before spending significant effort on new features. P1 and P2 work can be scheduled according to findings and available time.

---

## P0 — Browser extension permissions and data handling

### Why

The current Manifest V3 manifest declares broad HTTP/HTTPS host permissions and the `cookies` permission. These permissions support interception and authenticated downloads, but they deserve a deliberate least-privilege review.

### Tasks

- [ ] Map every manifest permission to the exact API call and user-facing feature that requires it.
- [ ] Determine whether broad host access can be replaced with `optional_host_permissions` and explicit per-site grants.
- [ ] Review whether content-script injection on every HTTP/HTTPS page is necessary, or whether narrower injection and event-driven approaches can preserve behavior.
- [ ] Ensure cookie access occurs only for a download the user has chosen to hand off to LeanGet.
- [ ] Review the lifetime and storage of cookies, referrers, user-agent values, signed URLs, and other request metadata across extension, IPC, logs, and persisted state.
- [ ] Document permission behavior and explain any unavoidable broad permission clearly in the extension UI or listing.

### Acceptance criteria

- Every retained permission has a documented feature-level justification.
- The extension still supports normal interception, context-menu handoff, Alt+Click bypass, batch collection, and authenticated downloads.
- Permission changes are tested in Chrome, Edge, and Brave where practical.
- No credentials or sensitive request data are added to logs or diagnostics.

### Implementation note

Do not blindly replace host permissions with optional permissions. First verify the browser API behavior and the user experience for download interception, content scripts, and cookie retrieval. A permission reduction that silently breaks authenticated downloads is not an improvement.

---

## P0 — Download integrity and recovery

### Why

The download engine is LeanGet's core reliability boundary. Correctness under partial failures matters more than maximizing parallelism in ideal network conditions.

### Tasks

- [ ] Inventory existing tests for range probing, segment scheduling, work-stealing, retries, validators, resume metadata, and finalization.
- [ ] Add or extend deterministic local HTTP test servers for malformed and adversarial responses.
- [ ] Cover servers that ignore Range, return malformed or inconsistent Content-Range values, change validators, truncate bodies, or close connections mid-stream.
- [ ] Test retry behavior for 429/503, including Retry-After and per-host backoff.
- [ ] Test resume after process interruption at multiple points: during transfer, metadata persistence, and final rename.
- [ ] Test cancellation and retry races, including cleanup of temporary files and metadata.
- [ ] Verify that successful completion implies the final file has the expected byte length and content.
- [ ] Add property-based tests for range partitioning and segment boundary calculations if they provide useful coverage beyond the existing deterministic tests.

### Acceptance criteria

- No malformed or validator-incompatible response can produce a silently corrupted completed file.
- Resume either continues from compatible data or safely restarts; it never appends incompatible bytes.
- Failure and cancellation paths leave a recoverable or clean state.
- Tests are deterministic and do not depend on public internet services.

---

## P1 — Filesystem, archive, and IPC security

### Why

LeanGet processes untrusted network responses, archive metadata, filesystem paths, and local IPC messages. Existing protections should be validated against boundary cases rather than replaced wholesale.

### Tasks

- [ ] Audit path validation and file creation for time-of-check/time-of-use gaps.
- [ ] Exercise Windows reparse points, junctions, symlinks, reserved names, alternate data streams, and path normalization edge cases.
- [ ] Review archive extraction limits: entry count, total expanded bytes, per-entry size, compression ratio, nesting, and processing time.
- [ ] Add ZIP-bomb and decompression-resource-exhaustion tests using small deterministic fixtures.
- [ ] Verify that extraction never escapes its destination and never overwrites existing user data.
- [ ] Exercise IPC request-size limits, malformed JSON, slow clients, disconnects, concurrent clients, and shutdown races.
- [ ] Confirm that authentication checks and per-user pipe ACLs remain effective across process restarts and stale discovery state.
- [ ] Review error messages and logs for accidental disclosure of URLs, tokens, cookies, or local paths.

### Acceptance criteria

- Untrusted archive input is bounded by explicit, documented resource limits.
- Filesystem and IPC boundary tests pass on Windows.
- No test can write outside its designated temporary directory.
- Existing Mark of the Web and atomic-write invariants remain intact.

---

## P1 — Network egress and DNS integrity

### Why

The HTTP layer already rejects unsafe redirect schemes and public-to-private redirect targets expressed as IP literals or local hostnames. It does not resolve ordinary hostnames itself, so a public hostname that resolves or rebinds to a private address can bypass that host-level classification. See [SECURITY-REVIEW.md](SECURITY-REVIEW.md).

### Tasks

- [ ] Introduce a controlled resolver abstraction for all outbound HTTP paths (downloads, probes, updates, and Remote ZIP).
- [ ] Reject non-public DNS answers for public hostnames, including mixed answer sets; do not allow a second independent DNS lookup between validation and connection.
- [ ] Pin the validated socket addresses to the actual connection while preserving hostname-based TLS SNI and certificate validation.
- [ ] Apply the same validation to every manually followed redirect hop.
- [ ] Define and document how explicitly configured proxies are trusted, since a proxy may resolve the destination remotely.
- [ ] Preserve deliberate direct downloads from LAN hosts and add deterministic tests for those cases.
- [ ] Cover IPv4/IPv6 special ranges, mapped/translated IPv4 forms, rebinding between lookup and connect, and redirect chains with an injected resolver.

### Acceptance criteria

- The address set used by the socket connection is exactly the set that passed policy validation.
- A public hostname cannot connect to loopback, private, link-local, CGNAT, multicast, or other explicitly blocked special-purpose ranges.
- Direct user-entered LAN destinations continue to work according to the documented policy.
- Proxy behavior is explicit and covered by tests; no claim is made that local DNS pinning protects destinations resolved remotely by a trusted proxy.
- Tests use deterministic local resolver/server fixtures and never depend on public DNS.

---

## P1 — Reproducible performance benchmarks

### Why

Performance claims should be backed by repeatable measurements. Optimization should follow observed bottlenecks, not assumptions.

### Tasks

- [ ] Audit and extend the existing local benchmark harness (`scripts/benchmark.ps1`), which already provides a controlled Range-capable HTTP server; add bandwidth/latency/response-shaping controls only where the current harness lacks them.
- [ ] Compare single-stream and multi-segment downloads across representative file sizes and network profiles.
- [ ] Measure work-stealing under deliberately uneven segment speeds.
- [ ] Record CPU and memory use at idle, during one download, and under multiple concurrent downloads.
- [ ] Measure disk throughput and UI responsiveness while downloads are active.
- [ ] Record benchmark environment, build profile, test parameters, and results so future comparisons are meaningful.
- [ ] Keep performance benchmarks separate from correctness gates unless they can run reliably within CI.

### Acceptance criteria

- Benchmarks are reproducible and use local controlled infrastructure.
- Results include environment and workload details.
- Any performance change is compared against a recorded baseline.
- No optimization is merged solely on the basis of an unverified theoretical benefit.

### Documentation consistency

Keep README descriptions aligned with the actual engine configuration. Distinguish initial segment count, active workers, and any dynamic segment limit; do not describe them interchangeably. Update the wording only after confirming the current implementation and its configuration.

---

## P2 — Maintainability and dependency hygiene

### Why

The repository already has a detailed module map, runbook, and verification workflow. The goal is to preserve that clarity and reduce risk, not to split files or add abstractions for their own sake.

### Tasks

- [ ] Identify modules with high change frequency, broad responsibilities, or difficult-to-test boundaries.
- [ ] Refactor only where a concrete maintenance or correctness problem is demonstrated.
- [ ] Preserve stable interfaces and existing lifecycle, threading, and filesystem invariants.
- [ ] Review dependency updates for security, license, binary-size, and compatibility impact.
- [x] Run `cargo audit` in both PR CI and release CI; keep advisory exceptions documented in `.cargo/audit.toml`.
- [ ] Evaluate `cargo-deny` only after defining explicit license, source, and duplicate-dependency policies.
- [ ] Keep GPUI upgrades deliberate and verify the Windows-specific behavior documented in AGENTS.md before adopting a new version.
- [ ] Keep documentation changes in the same commit as behavior or process changes.

### Acceptance criteria

- Refactors have a stated problem and measurable or testable benefit.
- No new dependency is introduced for trivial functionality.
- CI remains green with the repository's existing verification commands.
- Windows-specific invariants are preserved.

---

## P2 — Diagnostics and user experience

### Why

Clear diagnostics reduce support effort and make failures actionable without exposing private request data.

### Tasks

- [ ] Improve failure explanations by distinguishing network, HTTP, authentication, disk, permission, and integrity errors.
- [ ] Consider showing the active transfer mode (range, single stream, or resume) where it helps users understand behavior.
- [ ] Review whether retry state and server backoff can be explained without overwhelming the download list.
- [ ] Design an opt-in diagnostic report with explicit redaction of credentials, signed query parameters, cookies, referrers, and personal paths.
- [ ] Test keyboard navigation, focus behavior, scaling, and accessibility across the main, mini, and settings views when UI changes are made.

### Acceptance criteria

- Error messages tell users what happened and what they can reasonably do next.
- Diagnostic export is opt-in and redaction is covered by tests.
- New UI behavior remains keyboard-operable and consistent across supported views.

---

## Non-goals

The following are explicitly out of scope unless new evidence changes the trade-off:

- Rewriting the download engine.
- Replacing GPUI solely to adopt a different UI framework.
- Adding abstraction layers without a demonstrated maintenance benefit.
- Optimizing code paths before measuring them.
- Adding telemetry or background network activity.
- Weakening authenticated-download behavior in the name of reducing permissions.
- Replacing a working release pipeline without a concrete operational reason.

## Execution and change policy

1. Start each workstream with a short audit of the current implementation and tests.
2. Convert confirmed gaps into small, independently reviewable changes.
3. Add regression tests alongside each behavior change.
4. Run the narrow relevant tests first, then the repository verification workflow.
5. Record what was actually tested; do not claim Windows runtime verification when only static inspection or non-Windows tests were performed.
6. Update this roadmap when priorities or acceptance criteria materially change.

Follow the repository's existing rules in [AGENTS.md](../AGENTS.md) and [docs/RUNBOOK.md](RUNBOOK.md). In particular, stage explicit paths only, keep internal handoffs and personal data out of the public repository, and ask before starting GitHub Actions or publishing a release.

## Recommended first implementation slice

Begin with a permission-to-feature audit of `extension/manifest.json`, `extension/background.js`, and `extension/content.js`. Produce a concise matrix of permission, call site, user-visible purpose, and feasible alternative. Do not change permissions until the compatibility impact is understood.

In parallel, inventory the existing download-engine tests and add only the highest-value missing adversarial HTTP cases. This provides a concrete reliability improvement without broad refactoring.

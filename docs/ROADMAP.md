# Roadmap

## P0 — Release and security invariants

Keep release-critical behavior correct, reproducible, and reviewable. Current release and verification commands are documented in [RUNBOOK.md](RUNBOOK.md).

## P1 — Network egress and DNS integrity

### Why

The HTTP layer has a guarded resolver that validates DNS answers and returns the accepted address set to reqwest's connector. The branch implements the reviewed IPv4/IPv6 registry policy, checks initial IP literals before socket use, exercises configured-proxy routing, and tests transition-format handling. Windows PR-CI run #130 passed on exact head `4925b281dd4613bd7d670cee68b1bef37a3a9f95` (902 passed, 8 ignored); the same run passed the headless Chrome for Testing and Edge extension smoke tests. See [IP-ADDRESS-POLICY.md](IP-ADDRESS-POLICY.md) and [SECURITY-REVIEW.md](SECURITY-REVIEW.md).

### Tasks

- [x] Introduce a controlled resolver abstraction for outbound HTTP clients and pin validated socket addresses to the connector.
- [x] Reject mixed DNS answer sets when any address is classified as non-public.
- [x] Apply guarded DNS resolution to manually followed redirect hops.
- [x] Preserve explicitly local initial destinations and reject public-origin redirects to LAN/single-label targets.
- [x] Document the configured-proxy trust boundary and disable ambient system proxies.
- [x] Replace ad-hoc address checks with the explicit Public / ExplicitLan / Blocked policy and prefix matching in IP-ADDRESS-POLICY.md.
- [x] Cover the reviewed IPv4 and IPv6 special-purpose registry rows, including more-specific exceptions.
- [x] Handle IPv4-mapped, IPv4-translated/SIIT, and NAT64 WKP formats; block NAT64 Local-Use, Teredo, and 6to4 according to the documented policy.
- [x] Add table-driven IPv4/IPv6 prefix-edge and exception tests, including public exceptions within 192.0.0.0/24 and 2001::/23.
- [x] Add an end-to-end configured-proxy test that proves proxy endpoint resolution and documents the remote-target DNS boundary (Windows PR-CI #105; current branch remains green in #115).
- [x] Verify the resolver, redirect, and configured-proxy tests on the Windows PR runner (CI #105 and historical exact-head CI #130); current PR head also passes the full Windows verification gate in CI #182.
- [ ] Run the opt-in live external DNS-rebinding job; it was skipped in PR-CI #182.
- [ ] Run the opt-in live external DNS-rebinding workflow against `rbndr.us`.
- [ ] Verify interactive installation and native-host behavior in existing Chrome, Edge, and Brave user profiles; headless CI smoke tests are not equivalent.
- [ ] Run Miri on suitable platform-independent code and a dedicated fuzz campaign for parser and metadata boundaries.

### Acceptance criteria

- The address set used by the socket connection is exactly the set that passed policy validation.
- Public hostnames cannot reach blocked non-global, local, multicast, reserved, or documentation destinations.
- More-specific IANA exceptions are evaluated before broader blocked prefixes.
- Direct user-entered LAN destinations continue to work under the documented initial-URL policy.
- Every reviewed registry row has first/last prefix-edge tests; transition-format tests cover both allowed IPv4-decoding forms and blocked full-prefix forms.
- Proxy behavior is explicit; no claim is made that local DNS pinning protects destinations resolved remotely by a trusted proxy.
- CI verification refers to the exact commit containing the tests and policy implementation.

## P1 — Browser extension runtime verification

### Current verification status

- [x] Headless Chrome for Testing runtime smoke test passed on current PR head `2b980b6cdc141c0492c238db85901109aed66599` in Windows PR-CI #182 (service worker, host permission, content script, popup, and storage).
- [x] Historical headless Chrome for Testing and Edge smoke tests passed in exact-head CI #130.
- [ ] Interactive user-profile installation and the supported browser-version matrix remain open.

## P1 — Unsafe boundary contracts and FFI ownership

### Targeted fixes completed

- [x] Give `FILE_RENAME_INFO` and token-information buffers storage with the alignment their native structures and embedded SID pointers require.
- [x] Bound DACL ACE parsing by both `AclBytesInUse` and the ACL header's `AclSize`; validate fixed-record/SID lengths and DWORD alignment.
- [x] Encapsulate process and token HANDLE owners behind private fields and explicit unsafe ownership-transfer constructors.
- [x] Verify the current targeted fixes on the Windows PR runner (CI #115; 899 Rust tests passed, 7 ignored).

### Remaining

- [ ] Complete a contract-by-contract review of all production unsafe blocks, including pointer validity, aliasing, lifetime, and thread/handle ownership.
- [ ] Run Miri on portable modules if they can be separated from Win32/GPUI dependencies.
- [ ] Extend the existing deterministic mutated-corpus tests or add dedicated fuzzing for security-sensitive parsers; do not treat the existing seed-mutation harness as a completed fuzz campaign.

See [SECURITY-REVIEW.md](SECURITY-REVIEW.md), section SEC-RUST-01.

## P1 — Archive extraction and filesystem boundaries

- [ ] Review archive extraction limits: entry count, total expanded bytes, per-entry size, compression ratio, nesting, and processing time (processing time: documented as a known `1.2.0` residual limit; no blanket wall-clock timeout added to avoid aborting legitimate large archives on slow drives/AV scans).
- [ ] Add ZIP-bomb and decompression-resource-exhaustion tests using small deterministic fixtures.
- [ ] Verify extraction never escapes its destination and never overwrites existing user data.
- [ ] Exercise IPC request-size limits, malformed JSON, slow clients, disconnects, concurrent clients, and shutdown races.
- [ ] Confirm authentication checks and per-user pipe ACLs remain effective across process restarts and stale discovery state.
- [ ] Review error messages and logs for accidental disclosure of URLs, tokens, cookies, or local paths.

## P1 — Reproducible performance benchmarks

- [ ] Audit and extend the existing local benchmark harness only where it lacks required workload controls.
- [ ] Compare single-stream and multi-segment downloads across representative file sizes and network profiles.
- [ ] Measure work-stealing under deliberately uneven segment speeds.
- [ ] Record CPU, memory, disk throughput, and UI responsiveness under representative workloads.

## P2 — Maintainability and dependency hygiene

- [x] Run cargo audit in PR CI and release CI; keep advisory exceptions documented in .cargo/audit.toml.
- [ ] Evaluate cargo-deny only after defining explicit license, source, and duplicate-dependency policies.
- [ ] Refactor only where a concrete maintenance or correctness problem is demonstrated.
- [ ] Keep GPUI upgrades deliberate and verify Windows-specific behavior before adopting a new version.

## Execution and change policy

1. Start each workstream with a short audit of the current implementation and tests.
2. Convert confirmed gaps into small, independently reviewable changes.
3. Add regression tests alongside each behavior change.
4. Run focused tests first, then the repository verification workflow.
5. Record what was actually tested; do not claim Windows runtime verification when only static inspection or non-Windows testing was performed.
6. Update this roadmap when priorities or acceptance criteria materially change.

Follow [AGENTS.md](../AGENTS.md) and [RUNBOOK.md](RUNBOOK.md). Stage explicit paths only, keep personal data out of the public repository, and ask before starting GitHub Actions or publishing a release.

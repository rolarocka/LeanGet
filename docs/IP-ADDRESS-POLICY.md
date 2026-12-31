# IP Address Policy

_Status: implemented on `audit/browser-permissions-phase-1`; Windows PR-CI run #103 passed on commit `f4d6e0415ad2a7607e52eeaf3131ec9734e95624`._
_Registry snapshots reviewed 2026-12-30: IPv4 last updated 2026-12-08; IPv6 last updated 2025-10-09._

## Purpose and decision model

LeanGet accepts user-supplied HTTP(S) URLs. For public hostnames, every DNS answer must be evaluated before connection, and the exact accepted socket-address set must be passed to reqwest's connector. This is an application egress policy, not a guarantee of reachability on every network.

IANA records distinct properties: Source, Destination, Forwardable, Globally Reachable, and Reserved-by-Protocol. Do not treat these fields as synonyms. IANA also notes that registry entries do not guarantee routability in a particular local or global context.

### Ordered rules

1. Allow globally reachable public IP literals and preserve explicit user-entered LAN destinations for the initial URL: RFC 1918, IPv6 ULA, loopback, and link-local literals; single-label names except the bare name local; and .local, .localhost, and .home.arpa names. A literal in a reserved, documentation, multicast, benchmarking, or otherwise blocked special-purpose range is never made safe merely because it was typed directly.
2. Do not extend that initial-URL exception to redirects from a public origin. Public-origin redirects to private literals, explicit local namespaces, or single-label names are rejected.
3. Normalize IPv4-mapped IPv6 addresses to their embedded IPv4 address and apply the IPv4 policy.
4. Decode only standardized formats with defined extraction rules: NAT64 WKP 64:ff9b::/96 and IPv4-translated SIIT ::ffff:0:0:0/96. Apply the IPv4 policy to SIIT; for NAT64 WKP, block any embedded address that is not globally reachable because RFC 6052 forbids using the WKP for non-global IPv4 destinations.
5. For IANA special-purpose entries, use longest-prefix match. A more-specific entry overrides a containing entry. Block entries with Destination=False or Globally Reachable=False. Also block deprecated entries with blank properties and entries whose Globally Reachable value is N/A, unless a more-specific entry explicitly defines a supported exception.
6. Explicitly allow more-specific entries whose Destination and Globally Reachable values are both True, even inside a broader blocked prefix.
7. Block other non-public classes, including IPv4 multicast/reserved/broadcast and IPv6 multicast, loopback, unspecified, link-local and unique-local. Do not equate absence from the special-purpose registry with safety.
8. Reject malformed or unknown address formats; never guess where an embedded IPv4 address might be.

A configured proxy remains a separately documented, user-selected trust boundary. LeanGet can validate and pin the proxy endpoint, but cannot validate or pin a destination resolved remotely by the proxy.

## IPv4 Special-Purpose Address Space

Every row in the IANA IPv4 Special-Purpose Address Space snapshot is represented below. “More-specific exception” rows must be evaluated before their parent prefix.

| Prefix | IANA designation | Relevant registry property | LeanGet policy |
|---|---|---|---|
| 0.0.0.0/8 | This network | Destination=False; Global=False | Block |
| 0.0.0.0/32 | This host on this network | Destination=False; Global=False | Block |
| 10.0.0.0/8 | Private-Use | Global=False | Block |
| 100.64.0.0/10 | Shared Address Space | Global=False | Block |
| 127.0.0.0/8 | Loopback | Destination=False; Global=False | Block |
| 169.254.0.0/16 | Link Local | Global=False | Block |
| 172.16.0.0/12 | Private-Use | Global=False | Block |
| 192.0.0.0/24 | IETF Protocol Assignments | Destination=False; Global=False | Block by default |
| 192.0.0.0/29 | IPv4 Service Continuity | Global=False | Block |
| 192.0.0.8/32 | IPv4 dummy address | Destination=False; Global=False | Block |
| 192.0.0.9/32 | PCP Anycast | Destination=True; Global=True | Allow |
| 192.0.0.10/32 | TURN Anycast | Destination=True; Global=True | Allow |
| 192.0.0.170/32, 192.0.0.171/32 | NAT64/DNS64 Discovery | Destination=False; Global=False | Block |
| 192.0.2.0/24 | TEST-NET-1 | Destination=False; Global=False | Block |
| 192.31.196.0/24 | AS112-v4 | Destination=True; Global=True | Allow |
| 192.52.193.0/24 | AMT | Destination=True; Global=True | Allow |
| 192.88.99.0/24 | Deprecated 6to4 Relay Anycast | Terminated; properties blank | Block |
| 192.88.99.2/32 | 6a44 relay anycast | Global=False | Block |
| 192.168.0.0/16 | Private-Use | Global=False | Block |
| 192.175.48.0/24 | AS112 Direct Delegation | Destination=True; Global=True | Allow |
| 198.18.0.0/15 | Benchmarking | Global=False | Block |
| 198.51.100.0/24 | TEST-NET-2 | Destination=False; Global=False | Block |
| 203.0.113.0/24 | TEST-NET-3 | Destination=False; Global=False | Block |
| 240.0.0.0/4 | Reserved | Destination=False; Global=False | Block |
| 255.255.255.255/32 | Limited Broadcast | Global=False | Block |

Also block IPv4 multicast 224.0.0.0/4. It is maintained in the IANA multicast registry, not the special-purpose table.

## IPv6 Special-Purpose Address Space

Every row in the IANA IPv6 Special-Purpose Address Space snapshot is represented below.

| Prefix | IANA designation | Relevant registry property | LeanGet policy |
|---|---|---|---|
| ::1/128 | Loopback | Destination=False; Global=False | Block |
| ::/128 | Unspecified | Destination=False; Global=False | Block |
| ::ffff:0:0/96 | IPv4-mapped | Destination=False; Global=False | Normalize embedded IPv4, then apply IPv4 policy |
| 64:ff9b::/96 | NAT64 Well-Known Prefix | Destination=True; Global=True | Decode defined IPv4 field; allow only globally reachable embedded IPv4 values (RFC 6052) |
| 64:ff9b:1::/48 | Local-Use IPv4/IPv6 Translation | Global=False | Block entire prefix; no IPv4 extraction |
| 100::/64 | Discard-Only | Global=False | Block |
| 100:0:0:1::/64 | Dummy IPv6 Prefix | Destination=False; Global=False | Block |
| 2001::/23 | IETF Protocol Assignments | Destination=False; Global=False | Block by default; apply specific entries below |
| 2001::/32 | Teredo | Global=N/A | Block; do not use the Teredo server IPv4 field as the destination verdict |
| 2001:1::1/128 | PCP Anycast | Destination=True; Global=True | Allow |
| 2001:1::2/128 | TURN Anycast | Destination=True; Global=True | Allow |
| 2001:1::3/128 | DNS-SD Service Registration Anycast | Destination=True; Global=True | Allow |
| 2001:2::/48 | Benchmarking | Global=False | Block |
| 2001:3::/32 | AMT | Destination=True; Global=True | Allow |
| 2001:4:112::/48 | AS112-v6 | Destination=True; Global=True | Allow |
| 2001:10::/28 | Deprecated ORCHID | Terminated; properties blank | Block |
| 2001:20::/28 | ORCHIDv2 | Destination=True; Global=True | Allow |
| 2001:30::/28 | Drone Remote ID DETs | Destination=True; Global=True | Allow |
| 2001:db8::/32 | Documentation | Destination=False; Global=False | Block |
| 2002::/16 | 6to4 | Global=N/A | Block entire prefix |
| 2620:4f:8000::/48 | AS112 Direct Delegation | Destination=True; Global=True | Allow |
| 3fff::/20 | Documentation | Destination=False; Global=False | Block |
| 5f00::/16 | SRv6 SIDs | Global=False | Block |
| fc00::/7 | Unique-Local | Global=False | Block for public-origin requests; preserve explicit user-entered LAN destinations |
| fe80::/10 | Link-Local Unicast | Global=False | Block for public-origin requests; preserve explicit user-entered LAN destinations |

Also block IPv6 multicast ff00::/8, which is not listed in this special-purpose registry table.

### Longest-prefix exceptions

The broad 2001::/23 reservation must not be implemented as a flat supernet deny. The more-specific entries above take precedence. In particular, 2001:20::/28 is globally reachable and must be allowed. The same rule applies to 192.0.0.0/24: allow only the explicitly globally reachable more-specific anycast assignments; block the remainder.

## IPv4-in-IPv6 formats

| Format | Defined prefix / format | Handling |
|---|---|---|
| IPv4-mapped | ::ffff:0:0/96 | Decode final 32 bits; apply IPv4 policy |
| IPv4-translated (SIIT) | ::ffff:0:0:0/96 | Decode only according to RFC 2765; apply IPv4 policy |
| NAT64 Well-Known Prefix | 64:ff9b::/96 | Decode final 32 bits; apply IPv4 policy |
| NAT64 Local-Use | 64:ff9b:1::/48 | Block entire prefix; RFC 8215 forbids assumptions about embedded IPv4 syntax or position |
| Teredo | 2001::/32 | Block entire prefix; server IPv4 is not the ultimate destination |
| 6to4 | 2002::/16 | Block entire prefix; tunnel semantics are not equivalent to a direct IPv4 destination |
| IPv4-compatible | Deprecated ::/96 forms | Block deprecated compatible forms; do not blanket-block 0000::/8 because it also covers defined special-purpose formats such as NAT64 |

Do not infer network-specific RFC 6052 translation prefixes: LeanGet has no reliable knowledge of an operator's local prefix configuration. Do not decode fields from 64:ff9b:1::/48.

## Hostname, redirect, and proxy behavior

- Explicit local namespaces remain an initial-destination exception: .local, .localhost, .home.arpa, and single-label names (except bare local). Explicit IP literals must be classified before the first socket connection: allow intentional LAN ranges (RFC 1918, ULA, loopback, link-local), but reject blocked special-purpose, documentation, multicast, benchmarking, and reserved ranges.
- Public-origin redirects to private literals, local namespaces, or single-label names are rejected.
- Redirects originating from an explicit LAN URL currently retain permissive LAN behavior. This is a separate security/product trade-off and requires dedicated regression tests; do not silently change it during address-table work.
- Evaluate every DNS answer. Reject mixed public/private answer sets as a whole.
- Return the validated address set to reqwest's connector; a preflight-only DNS check is insufficient.
- A configured proxy is trusted by explicit user choice. LeanGet validates the proxy endpoint but cannot pin a destination resolved remotely by the proxy.

## Required regression matrix

1. Every registry row, including parent prefixes and all more-specific exceptions.
2. First, representative, and last addresses inside each prefix, plus immediately adjacent addresses outside each prefix.
3. Precedence tests for 192.0.0.0/24 and 2001::/23.
4. IPv4-mapped, IPv4-translated/SIIT, NAT64 WKP, NAT64 Local-Use, Teredo, 6to4, and deprecated IPv4-compatible formats.
5. Public and private embedded IPv4 values for formats where extraction is defined.
6. Empty, public-only, private-only, and mixed DNS answer sets; prove rejected answers never reach a listener.
7. Redirect chains from public and explicit LAN origins, including public-to-LAN after an intermediate public hop.
8. End-to-end configured-proxy test with a local mock proxy; assert proxy endpoint resolution and document remote-target DNS boundary.

## Sources and update procedure

- IANA IPv4 Special-Purpose Address Space: https://www.iana.org/assignments/iana-ipv4-special-registry (last updated 2026-12-08).
- IANA IPv6 Special-Purpose Address Space: https://www.iana.org/assignments/iana-ipv6-special-registry (last updated 2025-10-09).
- RFC 6052: https://www.rfc-editor.org/rfc/rfc6052.html
- RFC 8215: https://www.rfc-editor.org/rfc/rfc8215.html
- RFC 2765: https://www.rfc-editor.org/rfc/rfc2765.html
- RFC 9637: https://www.rfc-editor.org/rfc/rfc9637.html

Re-check both registry snapshots before future policy changes. Record the registry's last-updated date, review every added/removed/changed row, and update table-driven tests in the same change. This is a reviewed policy snapshot, not an automatically refreshed runtime feed.

## Implementation status

The branch implementation uses explicit Public / ExplicitLan / Blocked classifications and prefix matching against the reviewed registry snapshot. More-specific globally reachable exceptions are evaluated before broader blocked prefixes. IPv4-mapped and IPv4-translated SIIT addresses, plus the NAT64 Well-Known Prefix, use only their standardized 32-bit IPv4 fields. NAT64 WKP additionally rejects non-global embedded IPv4 values as required by RFC 6052. NAT64 Local-Use, Teredo, and 6to4 are blocked as complete prefixes; deprecated IPv4-compatible forms and IPv6 addresses outside global-unicast space are blocked.

The same classification is applied to initial IP-literal URLs before any socket request. Explicit LAN literals remain allowed; blocked special-purpose literals are rejected. DNS answer sets continue to be validated and pinned to reqwest's connector. The table-driven registry and transition-format tests passed on Windows PR-CI run #103 (commit `f4d6e0415ad2a7607e52eeaf3131ec9734e95624`). Configured-proxy integration passed on Windows PR-CI #105 (commit `acb564909e9ea5796f9f3d0e0bf69be79abce28c`) and a controlled live external DNS-rebinding probe passed in CI run `52833106053` on `d9b92ee` (see SECURITY-REVIEW.md for the exact-commit record; later commits do not inherit that live result automatically). Interactive Windows/Chromium behavior remains a separate follow-up check.

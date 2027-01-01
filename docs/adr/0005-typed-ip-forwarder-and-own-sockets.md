# ADR 0005: Typed-IP Forwarder (`198.18.0.0/15`) and `own` Socket Registry

- **Status:** Accepted
- **Date:** 2026-12

## Context

Games without a lobby SDK let players enter a host's IP address directly and communicate over plain UDP or TCP sockets. Over the internet, remote peers must stay unreachable by their real IP address (privacy and NAT traversal), yet the game expects routable-looking IPv4 addresses and normal socket semantics. At the same time, PeerParty opens its own listeners and UDP sockets inside the game process (mesh listener, tunnel ends, local stand-in services), so checking only process ownership in OS socket tables would allow a remote peer to reach PeerParty's own loopback listener and be trusted as a local player.

## Decision

1. **Stand-in addressing and forwarding (`crates/core/core/src/fwd/mod.rs`):** Assign every remote peer a deterministic stand-in IPv4 address from `198.18.0.0/15` (RFC 2544 benchmarking range, never routed on the public internet) via `redact::stand_in` (or `10.240.0.0/12` in virtual LAN mode). Rewrite UDP traffic through per-peer local alias sockets carrying `[dst, src]` port headers, and carry TCP streams over reliable mesh channels (`peerparty-ip:t:<port>:<n>`) with a 1 MiB flow-control window.
2. **Process-owned socket exclusion (`crates/core/base/src/own.rs`):** Every listening TCP socket and bound UDP socket opened by PeerParty inside the game process must hold an `own::tcp(port)` or `own::udp(port)` guard for its lifetime (enforced by `tools/hygiene_check.py`). The forwarder refuses to deliver peer traffic to any held port (`Refused::Own`) and also blocks `Trust::Public` peers from reaching loopback-only game ports (`Refused::LoopbackOnly`).
3. **Stand-in collision precedence:** When two peers hash to the same 17-bit stand-in address, `Lan::peers_by_standing` prioritizes trust level and tenure so a public peer cannot hijack a friend's or LAN peer's address.

## Consequences

- Typed-IP games work across the internet without exposing real peer addresses or modifying game files.
- Any new PeerParty listener or UDP socket in `crates/hooks/hook*/src/` or `crates/core/core/src/` must register with `own::{tcp, udp}` or fail CI hygiene checks.
- Inbound unsolicited UDP and TCP counts from `Trust::Public` peers remain strictly capped and rate-limited against resource exhaustion.

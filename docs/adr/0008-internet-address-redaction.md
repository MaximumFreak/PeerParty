# ADR 0008: Internet Address Redaction and Log PII Scrubbing

- **Status:** Accepted
- **Date:** 2026-12

## Context

In room-code and public-session internet play, exposing another player's real IP address in game data, UI overlays, or uploaded diagnostic logs (such as secret GitHub Gists) creates a privacy risk. Conversely, stripping peer identifiers completely makes troubleshooting connection or NAT issues across a single log impossible.

## Decision

Centralize all address redaction and PII scrubbing in `crates/core/base/src/redact.rs` and enforce its use via `tools/hygiene_check.py`:

1. **Per-run keyed peer tags:** Format external peer addresses and IPs as `peer-<6 hex>` using `mac16` with a random 32-byte key generated once per process run. Lines about the same peer correlate within a single log, while tags cannot be reversed or correlated across runs or PCs. Our own public socket formats as `<hidden>:<port>` to preserve NAT-type port diagnostics.
2. **Type-safe wrappers:** Provide `#[repr(transparent)]` wrappers (`RedactedIp`, `RedactedAddr`, `RedactedOwnAddr`, `RedactedLanAddr`) whose `Display` and `Debug` impls always redact unless `PEERPARTY_INET_DEBUG=1` is explicitly set. `RedactedLanAddr` prints local/private/CGNAT/stand-in addresses verbatim and tags everything else.
3. **Game-data & log scrubbing:** Provide `scrub` / `scrub_int` to replace embedded IPv4/IPv6 addresses (including full-width/non-ASCII digits) in game metadata with the peer's `198.18.0.0/15` `stand_in` address while leaving version-like keys alone. Always run `redact::log_line` on logs written to disk to strip usernames, home paths, hostnames, emails, and Windows SIDs—even when `PEERPARTY_INET_DEBUG=1`.
4. **Short-name redaction trade-off (`len() >= 3`):** In `crates/core/base/src/redact/log_pii.rs`, OS usernames and hostnames (including the short label before `.`) are only added to word-boundary scrubbing lists when `len() >= 3`. Excluding 1–2 character tokens avoids false-positive redaction of common short strings in diagnostic logs (flags, abbreviations, initials, units, and two-character hex/status codes). Full home/profile directory paths containing shorter usernames are still scrubbed by path-prefix matching.

## Consequences

- New logging or formatting code referencing peer addresses fails CI (`ip-redaction` hygiene check) unless routed through `redact::*`.
- Games receive stable stand-in (`198.18.0.0/15`) or virtual LAN (`10.240.0.0/12`) addresses instead of real internet peer IPs.
- Uploaded logs stay safe to share by default while keeping `PEERPARTY_INET_DEBUG=1` available for opt-in local diagnostics.

# peerparty_hook_bethesda

Local LAN stand-in for Bethesda.net HTTPS/HTTP REST endpoints (`*.bethesda.net`) and RFC 6455 notification WebSockets, extracted from `peerparty_hook`.

## Layout
- `src/lib.rs`: top-level `handle`, `wanted`, `redirect`, and auxiliary non-commerce routes.
- `src/config.rs`: host rules, TLS SAN entries, and deterministic PeerId-backed account/GUID helpers.
- `src/auth.rs`: login, accounts, game-account, legal-document routes, and strict `503` commerce/entitlement refusal.
- `src/social.rs`: presence (`/presence/v1/*`) and LAN-peer friends (`/social/v3/friends/*`).
- `src/ws.rs`: RFC 6455 notification WebSocket upgrade/keepalive loop and `Front::Bethesda` event pump.

## Invariants
- `#![forbid(unsafe_code)]` — pure safe Rust.
- Commerce, entitlement, fulfillment, VCCS, and wallet routes must always return `503` (`LEGAL.md`).
- Never log `X-Access-Token` or `X-Client-API-key` values; log presence booleans only.
- Use `peerparty_base::sync::traced::Mutex` with `LockLevel::SdkState`.

# `hook_bethesda` Subsystem Guide

Local LAN stand-in for Bethesda.net HTTPS/HTTP REST endpoints (`*.bethesda.net`) and RFC 6455 notification WebSockets, extracted from `peerparty_hook`.

## Key Modules
- `crates/hooks/hook_bethesda/src/lib.rs`: thin crate facade re-exporting `handle`, `wanted`, `redirect`, `sdk_config`, and `ws`.
- `crates/hooks/hook_bethesda/src/bethesda/mod.rs`: `handle`, `wanted`, `redirect`, HTTP body parsing, dispatch, and auxiliary non-commerce routes.
- `crates/hooks/hook_bethesda/src/config.rs`: host rules, TLS SAN entries, and deterministic PeerId-backed account/GUID helpers.
- `crates/hooks/hook_bethesda/src/auth.rs`: login, accounts, game-account, legal-document routes, and strict `503` commerce/entitlement refusal.
- `crates/hooks/hook_bethesda/src/social.rs`: presence (`/presence/v1/*`) and LAN-peer friends (`/social/v3/friends/*`).
- `crates/hooks/hook_bethesda/src/ws.rs`: RFC 6455 notification WebSocket upgrade/keepalive loop and `Front::Bethesda` event pump.

## Invariants
- `#![forbid(unsafe_code)]` — pure safe Rust.
- Commerce, entitlement, fulfillment, VCCS, and wallet routes must always return `503` (`LEGAL.md`).
- Never log `X-Access-Token` or `X-Client-API-key` values; log presence booleans only.
- Use `peerparty_base::sync::traced::Mutex` with `LockLevel::SdkState`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_bethesda -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_bethesda`

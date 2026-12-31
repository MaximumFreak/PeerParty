# `hook_colyseus` Subsystem Guide

Colyseus local LAN stand-in (`peerparty_hook_colyseus`).

## Key Modules
- `crates/hooks/hook_colyseus/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`ROOM_NS`, `cert_names`, `sdk_config`, `handle`, `protocol`, `redirect`, `wanted`, `ws`), and `baas_conformance_test!`.
- `crates/hooks/hook_colyseus/src/colyseus/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), and request routing.
- `crates/hooks/hook_colyseus/src/colyseus/protocol.rs`, `rooms.rs`, `ws.rs`: wire protocol codec, room state, and WebSocket handlers.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe Colyseus protocol behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_colyseus -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_colyseus`

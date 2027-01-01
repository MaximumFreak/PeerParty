# `hook_coherence` Subsystem Guide

coherence 2.0 Cloud local LAN stand-in (`peerparty_hook_coherence`).

## Key Modules
- `crates/hooks/hook_coherence/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`LOBBY_NS`, `ROOM_NS`, `WORLD_NS`, `cert_names`, `sdk_config`, `handle`, `redirect`, `wanted`, `ws`), and `baas_conformance_test!`.
- `crates/hooks/hook_coherence/src/coherence/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), and request routing.
- `crates/hooks/hook_coherence/src/coherence/auth.rs`, `rooms.rs`, `storage.rs`, `ws.rs`: authentication, room, storage, and WebSocket handlers.
- `crates/hooks/hook_coherence/src/coherence/lobbies/`: lobby routes (`mod.rs`, `routes.rs`, `tests.rs`).
- `crates/hooks/hook_coherence/src/coherence/rs.rs`, `rs_wire.rs`, `rs_tests.rs`: replication server wire framing and tests.
- `crates/hooks/hook_coherence/src/adversarial_tests.rs`: adversarial input-validation tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe coherence API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_coherence -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_coherence`

# `hook_ugs` Subsystem Guide

Unity Gaming Services (UGS) auth, lobby, relay, Wire, and cloud-save layer (`peerparty_hook_ugs`).

## Key Modules
- `crates/hooks/hook_ugs/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, public re-exports (`UgsHost`, `Request`, `set_host`, `UgsState`, `handle`, `is_host`, `redirect`, `state`, `wanted`, `lobby`, `wire`, `dtls`, `relay`), and `baas_conformance_test!`.
- `crates/hooks/hook_ugs/src/ugs/mod.rs`, `auth.rs`, `data.rs`, `state.rs`: host rules, authentication, cloud-save data, and runtime state.
- `crates/hooks/hook_ugs/src/ugs/lobby.rs` (`lobby/routes.rs`, `lobby/tests.rs`): lobby routes and state.
- `crates/hooks/hook_ugs/src/ugs/relay.rs` (`relay/api.rs`, `relay/tests.rs`): Relay connection data parser and UDP relay handling.
- `crates/hooks/hook_ugs/src/ugs/dtls.rs` (`dtls/client.rs`, `dtls/tests.rs`) & `wire.rs`: DTLS handshake helpers and Wire WebSocket server.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe UGS API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_ugs -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_ugs`

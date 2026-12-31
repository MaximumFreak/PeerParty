# `hook_beamable` Subsystem Guide

Beamable Cloud local LAN stand-in (`peerparty_hook_beamable`).

## Key Modules
- `crates/hooks/hook_beamable/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`LOBBY_NS`, `MATCH_NS`, `PARTY_NS`, `cert_names`, `sdk_config`, `handle`, `redirect`, `wanted`, `ws`), and `baas_conformance_test!`.
- `crates/hooks/hook_beamable/src/beamable/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), and request routing.
- `crates/hooks/hook_beamable/src/beamable/auth.rs` (`auth_tests.rs`), `storage.rs`, `ws.rs`: authentication, storage, and WebSocket signaling.
- `crates/hooks/hook_beamable/src/beamable/lobbies/` (`mod.rs`, `routes.rs`, `tests.rs`) & `social/` (`mod.rs`, `tests.rs`): lobby and social handlers.
- `crates/hooks/hook_beamable/src/adversarial_tests.rs`: adversarial input-validation tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe Beamable API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_beamable -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_beamable`

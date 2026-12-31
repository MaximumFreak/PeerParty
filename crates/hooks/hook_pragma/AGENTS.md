# `hook_pragma` Subsystem Guide

Pragma Engine local LAN stand-in (`peerparty_hook_pragma`).

## Key Modules
- `crates/hooks/hook_pragma/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`GAME_NS`, `INVITE_SOCK`, `PARTY_NS`, `active`, `cert_names`, `sdk_config`, `handle`, `redirect`, `wanted`, `ws`), and `baas_conformance_test!`.
- `crates/hooks/hook_pragma/src/pragma/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`active`, `wanted`, `redirect`), and request routing.
- `crates/hooks/hook_pragma/src/pragma/auth.rs`, `social.rs`, `storage.rs`, `ws.rs`: authentication, social, storage, and WebSocket handlers.
- `crates/hooks/hook_pragma/src/pragma/multiplayer/`: party and game-instance handlers (`mod.rs`, `game_instance.rs`, `party.rs`, `tests.rs`).
- `crates/hooks/hook_pragma/src/adversarial_tests.rs`: adversarial input-validation tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe Pragma Engine API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_pragma -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_pragma`

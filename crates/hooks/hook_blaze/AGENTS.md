# `hook_blaze` Subsystem Guide

EA Blaze / DirtySDK local LAN stand-in (`peerparty_hook_blaze`).

## Key Modules
- `crates/hooks/hook_blaze/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`MSG_SOCK`, `NS`, `cert_names`, `frame`, `handle`, `is_host`, `qos`, `redirect`, `tdf`, `wanted`), and `baas_conformance_test!`.
- `crates/hooks/hook_blaze/src/blaze/mod.rs`: host rules, TLS SANs, layer gating (`wanted`, `is_host`, `redirect`), and request dispatch.
- `crates/hooks/hook_blaze/src/blaze/frame.rs`, `tdf.rs`, `qos.rs`: Blaze framing, TDF codec, and QoS helpers.
- `crates/hooks/hook_blaze/src/blaze/session.rs` & `session/` (`builders.rs`, `components.rs`, `game_manager.rs`): session components and game-manager handlers.
- `crates/hooks/hook_blaze/src/blaze/tests.rs`: unit tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe Blaze / DirtySDK protocol behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_blaze -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_blaze`

# `hook_braincloud` Subsystem Guide

brainCloud local LAN stand-in (`peerparty_hook_braincloud`).

## Key Modules
- `crates/hooks/hook_braincloud/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`LOBBY_NS`, `auth`, `cert_names`, `sdk_config`, `handle`, `lobbies`, `redirect`, `social`, `wanted`, `ws`), and `baas_conformance_test!`.
- `crates/hooks/hook_braincloud/src/braincloud/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), and request routing.
- `crates/hooks/hook_braincloud/src/braincloud/auth.rs`, `lobbies.rs` (`lobbies/ops.rs`, `lobbies/tests.rs`), `social.rs`, `storage.rs`, `ws.rs`: authentication, lobby, social, storage, and WebSocket handlers.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe brainCloud API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_braincloud -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_braincloud`

# `hook_hydra` Subsystem Guide

WB Games Hydra local LAN stand-in (`peerparty_hook_hydra`).

## Key Modules
- `crates/hooks/hook_hydra/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`INVITE_SOCK`, `MATCH_NS`, `PARTY_NS`, `cert_names`, `sdk_config`, `handle`, `redirect`, `wanted`, `ws`), and `baas_conformance_test!`.
- `crates/hooks/hook_hydra/src/hydra/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), and request routing.
- `crates/hooks/hook_hydra/src/hydra/auth.rs`, `codec.rs`, `lobby.rs`, `rollback.rs`, `social.rs`, `ws.rs`: authentication, wire codec, lobby, rollback, social, and WebSocket handlers.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe Hydra API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_hydra -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_hydra`

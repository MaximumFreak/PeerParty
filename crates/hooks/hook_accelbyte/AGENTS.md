# `hook_accelbyte` Subsystem Guide

AccelByte Gaming Services local LAN stand-in (`peerparty_hook_accelbyte`).

## Key Modules
- `crates/hooks/hook_accelbyte/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`GAME_SESSION_NS`, `PARTY_NS`, `cert_names`, `sdk_config`, `handle`, `lobby_ws`, `redirect`, `wanted`), and `baas_conformance_test!`.
- `crates/hooks/hook_accelbyte/src/accelbyte/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), and request routing.
- `crates/hooks/hook_accelbyte/src/accelbyte/auth.rs`, `session.rs` (`session/game_party.rs`, `session/match_friends.rs`), `storage.rs`: authentication, session, and storage handlers.
- `crates/hooks/hook_accelbyte/src/accelbyte/lobby_ws/`: WebSocket lobby server (`mod.rs`, `handlers.rs`, `pump.rs`, `tests.rs`).
- `crates/hooks/hook_accelbyte/src/adversarial_tests.rs`: adversarial input-validation tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe AccelByte API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_accelbyte -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_accelbyte`

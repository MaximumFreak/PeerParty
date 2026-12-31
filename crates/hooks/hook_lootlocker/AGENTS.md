# `hook_lootlocker` Subsystem Guide

LootLocker Game API local LAN stand-in (`peerparty_hook_lootlocker`).

## Key Modules
- `crates/hooks/hook_lootlocker/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`auth`, `cert_names`, `sdk_config`, `handle`, `redirect`, `wanted`), and `baas_conformance_test!`.
- `crates/hooks/hook_lootlocker/src/lootlocker/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), and request routing.
- `crates/hooks/hook_lootlocker/src/lootlocker/auth.rs` & `social.rs`: authentication and social handlers.
- `crates/hooks/hook_lootlocker/src/lootlocker/storage/`: storage and leaderboard handlers (`mod.rs`, `leaderboards.rs`, `tests.rs`).

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe LootLocker API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_lootlocker -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_lootlocker`

# `hook_rallyhere` Subsystem Guide

RallyHere HTTP, session, matchmaking, and config-harvest layer (`peerparty_hook_rallyhere`).

## Key Modules
- `crates/hooks/hook_rallyhere/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `EosBridge`, public re-exports (`Request`, `RallyHereHost`, `set_host`, `handle`, `is_host`, `redirect`, `wanted`, `harvest`, `session`), and `baas_conformance_test!`.
- `crates/hooks/hook_rallyhere/src/rallyhere/mod.rs` & `config.rs`: host rules, layer gating (`wanted`, `is_host`, `redirect`), and request routing.
- `crates/hooks/hook_rallyhere/src/rallyhere/harvest.rs` (`harvest/tests.rs`): config-harvesting helpers.
- `crates/hooks/hook_rallyhere/src/rallyhere/session/` (`mod.rs`, `events.rs`, `routes.rs`, `routes/join.rs`, `routes/browser.rs`, `tests/`): session namespace, routes, and events.
- `crates/hooks/hook_rallyhere/src/rallyhere/files.rs`, `instance.rs`, `inventory.rs`, `notify.rs`, `platform.rs`, `services.rs`, `users.rs`, `voip.rs`: REST service handlers.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content in inventory/entitlement queries; handle gaps cleanly rather than hanging.
- **No game names:** Describe RallyHere API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_rallyhere -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_rallyhere`

# `hook_nakama` Subsystem Guide

Nakama local LAN stand-in (`peerparty_hook_nakama`).

## Key Modules
- `crates/hooks/hook_nakama/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`MATCH_NS`, `PARTY_NS`, `cert_names`, `sdk_config`, `ensure_port_7350`, `handle`, `redirect`, `rt`, `wanted`), and `baas_conformance_test!`.
- `crates/hooks/hook_nakama/src/nakama/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`wanted`, `redirect`), port 7350 setup, and request routing.
- `crates/hooks/hook_nakama/src/nakama/auth.rs` & `storage.rs`: authentication and storage handlers.
- `crates/hooks/hook_nakama/src/nakama/rt/`: realtime WebSocket handlers and LAN sync (`mod.rs`, `handlers.rs`, `lan_sync.rs`, `tests.rs`).
- `crates/hooks/hook_nakama/src/adversarial_tests.rs`: adversarial input-validation tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe Nakama API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_nakama -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_nakama`

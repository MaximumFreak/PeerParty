# `hook_gamespy` Subsystem Guide

GameSpy local LAN stand-in (`peerparty_hook_gamespy`).

## Key Modules
- `crates/hooks/hook_gamespy/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`BUDDY_SOCK`, `NS`, `cert_names`, `crypto`, `gp`, `handle`, `is_host`, `ms`, `natneg`, `qr`, `redirect`, `wanted`), and `baas_conformance_test!`.
- `crates/hooks/hook_gamespy/src/gamespy/mod.rs`: host rules, TLS SANs, layer gating (`wanted`, `is_host`, `redirect`), and service dispatch.
- `crates/hooks/hook_gamespy/src/gamespy/crypto.rs`, `gp.rs`, `ms.rs`, `natneg.rs`, `qr.rs`: crypto helpers, GameSpy Presence (`gp`), Master Server (`ms`), NAT negotiation (`natneg`), and Query & Reporting (`qr`).
- `crates/hooks/hook_gamespy/src/gamespy/tests.rs`: unit tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe GameSpy protocol behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_gamespy -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_gamespy`

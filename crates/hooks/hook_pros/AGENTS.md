# `hook_pros` Subsystem Guide

PROS / Hydra local LAN stand-in (`peerparty_hook_pros`).

## Key Modules
- `crates/hooks/hook_pros/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`CHAT_SOCK`, `INVITE_SOCK`, `PARTY_NS`, `SESSION_NS`, `SIG_SOCK`, `active`, `cert_names`, `sdk_config`, `handle`, `push_ws`, `redirect`, `wanted`), `fuzz_pb`, and `baas_conformance_test!`.
- `crates/hooks/hook_pros/src/pros/mod.rs` & `config.rs`: host rules, TLS SANs, layer gating (`active`, `wanted`, `redirect`), and request routing.
- `crates/hooks/hook_pros/src/pros/auth.rs`, `pb.rs`, `push_ws.rs`, `push_ws_pump.rs`, `push_ws_tests.rs`, `storage.rs`: authentication, Protobuf/gRPC framing codec, push WebSocket (with LAN pump and unit tests), and storage handlers.
- `crates/hooks/hook_pros/src/pros/presence.rs`, `presence_social.rs`, `presence_wire.rs`, `presence_tests.rs`: presence, social, and wire serialization.
- `crates/hooks/hook_pros/src/adversarial_tests.rs`: adversarial input-validation tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Bounded parsing:** Keep `pb.rs` Protobuf/gRPC framing bounded and covered by `fuzz_pb`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe PROS / Hydra API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_pros -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_pros`

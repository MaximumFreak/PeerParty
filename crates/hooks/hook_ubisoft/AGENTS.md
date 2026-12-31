# `hook_ubisoft` Subsystem Guide

Ubisoft Connect, Quazal, and Storm local LAN stand-in (`peerparty_hook_ubisoft`).

## Key Modules
- `crates/hooks/hook_ubisoft/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, `baas_hook_prelude!`, public re-exports (`NS`, `cert_names`, `handle`, `invites`, `is_host`, `prudp`, `quazal`, `redirect`, `rmc`, `storm`, `wanted`, `is_our_certificate`), `fuzz_quazal_classic_unwrap`, `fuzz_agora_bits`, `fuzz_shared_matches`, and `baas_conformance_test!`.
- `crates/hooks/hook_ubisoft/src/ubisoft/mod.rs`, `gameconnect.rs`, `packet_trace.rs`: host rules, layer gating, and packet tracing.
- `crates/hooks/hook_ubisoft/src/ubisoft/prudp.rs`, `rmc.rs`, `storm.rs`: PRUDP, RMC, and Storm protocol handlers.
- `crates/hooks/hook_ubisoft/src/ubisoft/quazal.rs`, `quazal_classic.rs`, `quazal_classic_services.rs`, `quazal_rmc.rs`, `quazal_sessions.rs`: Quazal and classic service handlers.
- `crates/hooks/hook_ubisoft/src/ubisoft/shared_matches.rs`, `quazal_classic_matches.rs`: matches shared through LAN presence, never with the host's addresses, and those the classic Secure server keeps.
- `crates/hooks/hook_ubisoft/src/ubisoft/invites.rs`: classic games' invites, carried as PeerParty invites with the match.
- `crates/hooks/hook_ubisoft/src/ubisoft/agora/`: Agora auth, bit-buffer codec, crypto, lobby, sessions (`auth.rs`, `bits.rs`, `crypto.rs`, `lobby.rs`, `mod.rs`, `sessions.rs`, `tests.rs`).

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Bounded parsing:** Keep Quazal classic unwrap and Agora bit-buffer decoding bounded and covered by `fuzz_quazal_classic_unwrap` / `fuzz_agora_bits`, and what other players share by `fuzz_shared_matches`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe Ubisoft Connect / Quazal / Storm protocol behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_ubisoft -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_ubisoft`

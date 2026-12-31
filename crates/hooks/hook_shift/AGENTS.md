# `hook_shift` Subsystem Guide

Gearbox SHiFT / Spark local LAN stand-in (`peerparty_hook_shift`).

## Key Modules
- `crates/hooks/hook_shift/src/lib.rs`: crate root with `#![forbid(unsafe_code)]`, `#![deny(missing_docs)]`, public re-exports (`HOST_EXACT`, `HOST_EXACT_GBX`, `HOST_SUFFIX`, `HOST_SUFFIX_GBX`, `Subdomain`, `active`, `discovery`, `handle`, `is_host`, `redirect`, `session`, `subdomain_of`, `trace`, `wanted`, `whisper`, `xmpp`), and `baas_conformance_test!`.
- `crates/hooks/hook_shift/src/shift/mod.rs`: host rules, subdomain matching, layer gating (`active`, `wanted`, `is_host`, `redirect`), and request routing.
- `crates/hooks/hook_shift/src/shift/account.rs`, `discovery.rs`, `session.rs`, `trace.rs`, `whisper.rs`: account, discovery, session, trace, and whisper handlers.
- `crates/hooks/hook_shift/src/shift/xmpp.rs`, `xmpp_stanza.rs`, `xmpp_xml.rs`, `xmpp_tests.rs`: XMPP transport, stanza/MUC handlers, XML helpers, and tests.

## Invariants
- **Memory & doc safety:** `#![forbid(unsafe_code)]` and `#![deny(missing_docs)]`.
- **Store & entitlement safety:** Never grant ownership or unlock paid content; handle gaps cleanly rather than hanging.
- **No game names:** Describe SHiFT / Spark API behavior, never specific game titles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_shift -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_shift`

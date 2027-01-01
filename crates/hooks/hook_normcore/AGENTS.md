# `hook_normcore` Subsystem Guide

Normcore Matcher (`*.normcore.io`, port 3000) and native `RealtimeClient` interception layer: region lists, room creation/join, Quickmatch codes, WebSocket signaling, and LAN-backed persistence/RPC relay.

## Key Modules
- `crates/hooks/hook_normcore/src/lib.rs`: crate root exposing `normcore` and adversarial protocol tests.
- `crates/hooks/hook_normcore/src/normcore/mod.rs` & `config.rs`: host rules, TLS SANs, `wanted()` / `redirect()`, and custom host loading.
- `crates/hooks/hook_normcore/src/normcore/matcher.rs` & `ws.rs`: HTTP/HTTPS Matcher endpoints and WebSocket signaling upgrade handler (auto-detecting TLS vs cleartext on port 3000).
- `crates/hooks/hook_normcore/src/normcore/room.rs`: LAN-backed room state (`normcore.room`).
- `crates/hooks/hook_normcore/src/normcore/native.rs`: `Client*` native FFI hooks for `RealtimeClient`.
- `crates/hooks/hook_normcore/src/normcore/client.rs` & `client/wire.rs`: LAN data relay over `normcore:data`, `normcore:sig`, and `normcore:audio` (with reliable history replay for late joiners).

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Commerce refusal:** Commerce, billing, store, payment, and entitlement endpoints must strictly return `403` (`LEGAL.md`).
- **Bounded untrusted input:** Enforce size and count bounds on Matcher and `client/wire.rs` payloads (`adversarial_tests.rs`).
- **FFI & lock safety:** Wrap all `extern` entry points in `native.rs` with `ffi_fn!` and use `traced::Mutex` with `LockLevel::SdkState`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_normcore -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_normcore`

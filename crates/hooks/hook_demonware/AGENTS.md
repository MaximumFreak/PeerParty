# `hook_demonware` Subsystem Guide

Demonware online service interception layer (`*.demonware.net`): auth3 JSON HTTPS sign-in, TCP 3074 encrypted lobby/matchmaking protocol, UDP 3074 STUN address check, storage tasks, and SChannel manual-validation twin support.

## Key Modules
- `crates/hooks/hook_demonware/src/lib.rs`: crate root exposing the `demonware` module.
- `crates/hooks/hook_demonware/src/demonware/mod.rs` & `state.rs`: host rules, listener lifecycle, and traced session state.
- `crates/hooks/hook_demonware/src/demonware/auth.rs`: auth3 HTTPS sign-in handler.
- `crates/hooks/hook_demonware/src/demonware/crypto.rs`: Demonware handshake and encrypted framing helpers.
- `crates/hooks/hook_demonware/src/demonware/lobby.rs` & `mm.rs`: TCP 3074 lobby server, server time, and LAN-presence matchmaking.
- `crates/hooks/hook_demonware/src/demonware/stun.rs`: UDP 3074 address-check responder.
- `crates/hooks/hook_demonware/src/demonware/schannel.rs`: manual-validation credential twin for SChannel clients connecting to Demonware hosts only.
- `crates/hooks/hook_demonware/src/demonware/storage.rs`, `storage/tasks.rs`, `storage/harvest.rs`: local title/user storage task handlers.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **SChannel scoping:** Only Demonware hostnames receive the manual-validation credential twin; every other TLS destination validates normally.
- **Own socket registration:** Hold `own::tcp` / `own::udp` guards for local TCP/UDP 3074 listeners so the typed-IP forwarder does not misroute them.
- **Clean-room wire format:** Implement from documented wire format facts only; never copy third-party client code.
- **FFI & lock safety:** Wrap all `extern` entry points in `ffi_fn!` and use `traced::Mutex` with `LockLevel::SdkState`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_demonware -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_demonware`

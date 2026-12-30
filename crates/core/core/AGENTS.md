# `core` Subsystem Guide

Pure LAN and internet multiplayer engine with zero game or SDK code.

## Key Modules
- `crates/core/core/src/mesh/`: UDP beacon discovery, same-PC peer board, TCP reliable transport, UDP unreliable datagrams.
- `crates/core/core/src/lan/`: lobbies, presence, invites, channels, session policy, and relay coordination.
- `crates/core/core/src/inet/`: room codes, STUN, DHT discovery, hole punching, port mapping, encrypted tunnel, public sessions.
- `crates/core/core/src/fwd/`: typed-IP forwarder mapping `198.18.0.0/15` stand-in addresses through the mesh.
- `crates/core/core/src/sys/`: OS-specific helpers (`windows.rs`, `unix.rs`, `procfs.rs`) for data directories, exclusive file locks, process checks, IPv4 network/gateway/socket enumeration, TCP keepalive, shared UDP binding, and `poll_tcp_pair`.
- `crates/core/core/src/wire.rs`, `crates/core/core/src/link.rs`, `crates/core/core/src/id.rs`, `crates/core/core/src/lobby.rs`: wire framing, resume/ack tracking, Ed25519 peer identities, signed lobby state.
- `crates/core/core/src/crypto.rs`, `crates/core/core/src/identity_key.rs`, `crates/core/core/src/sha1.rs`: X25519/HKDF/ChaCha20-Poly1305 tunnel crypto and replay window, long-term Ed25519 identity key storage and proofs, SHA-1 re-export from `peerparty_base`.
- `crates/core/core/src/hello.rs`, `crates/core/core/src/proptest_wire.rs`, `crates/core/core/src/test_ports.rs`: initial `Hello` frame rewriter for relayed/tunneled mesh connections, proptest wire-framing generators/tests, cross-process test port/turn allocator.

## Invariants
- **Untrusted peers are hostile:** Bound size, count, and rate on every decoded packet, advert, and lobby update. Add new wire parsers to `crates/core/core/src/fuzz_tests.rs` and hostile coverage in `crates/core/core/tests/integration/public.rs`.
- **Recursive parsers:** Enforce an explicit nesting depth limit and test with a small stack.
- **Address redaction:** Never expose raw internet peer addresses outside `crates/core/base/src/redact.rs` helpers.
- **Membership checks:** Private lobbies and rooms must gate access with `Lan::knows` before admitting or relaying state.
- **Own sockets:** Hold `base::own::{tcp, udp}` guards for every listening/bound socket created by `core`.
- **Docs & safety:** `peerparty_core` enforces `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` in non-test code and is checked with `RUSTDOCFLAGS="-D warnings"` in CI; avoid unescaped `<tags>` or `[brackets]` in doc comments.

## Verification
- `cargo nextest run --profile ci --locked -p peerparty_core`
- `cargo test --locked -p peerparty_core --test integration public::`
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps -p peerparty_core`

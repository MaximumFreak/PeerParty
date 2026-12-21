# `core` Subsystem Guide

Pure LAN and internet multiplayer engine with zero game or SDK code.

## Key Modules
- `core/src/mesh/`: UDP beacon discovery, same-PC peer board, TCP reliable transport, UDP unreliable datagrams.
- `core/src/lan/`: lobbies, presence, invites, channels, session policy, and relay coordination.
- `core/src/inet/`: room codes, STUN, DHT discovery, hole punching, port mapping, encrypted tunnel, public sessions.
- `core/src/fwd/`: typed-IP forwarder mapping `198.18.0.0/15` stand-in addresses through the mesh.
- `core/src/wire.rs`, `core/src/link.rs`, `core/src/id.rs`, `core/src/lobby.rs`: wire framing, resume/ack tracking, Ed25519 peer identities, signed lobby state.

## Invariants
- **Untrusted peers are hostile:** Bound size, count, and rate on every decoded packet, advert, and lobby update. Add new wire parsers to `core/src/fuzz_tests.rs` and hostile coverage in `core/tests/integration/public.rs`.
- **Recursive parsers:** Enforce an explicit nesting depth limit and test with a small stack.
- **Address redaction:** Never expose raw internet peer addresses outside `base/src/redact.rs` helpers.
- **Membership checks:** Private lobbies and rooms must gate access with `Lan::knows` before admitting or relaying state.
- **Own sockets:** Hold `base::own::{tcp, udp}` guards for every listening/bound socket created by `core`.
- **Docs & safety:** `peerparty_core` is checked with `RUSTDOCFLAGS="-D warnings"` in CI; avoid unescaped `<tags>` or `[brackets]` in doc comments.

## Verification
- `cargo nextest run --locked -p peerparty_core`
- `cargo test --locked -p peerparty_core --test integration public::`
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps -p peerparty_core`

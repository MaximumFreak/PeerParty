# `hook_photon` Subsystem Guide

Photon Realtime, PUN, Chat, Voice, Bolt, Fusion, and Quantum LAN server layer (ENet, GpBinary v1.6/v1.8, WebSocket/WSS, SQL lobbies).

## Key Modules
- `crates/hooks/hook_photon/src/lib.rs`: enforces `#![forbid(unsafe_code)]`; re-exports `RoomView`, `wss`, and test-util modules.
- `crates/hooks/hook_photon/src/photon/mod.rs`: host election (`photon=host` presence, LAN before room before public), `redirect`, `is_server_target`, `LOCAL_ROOMS`/`ROOMS` tracking, and `lock_sdk` (`LockLevel::SdkState`).
- `crates/hooks/hook_photon/src/photon/`: `enet.rs`/`enet/`, `gp16.rs`, `gp18.rs`, `gp_common.rs`, `message.rs`, `value.rs`, `crypto.rs` (DH/AuthOnce payload encryption).
- `crates/hooks/hook_photon/src/photon/`: `host.rs`/`host/`, `server/`, `chat.rs`/`chat/`, `fusion.rs`/`fusion/`, `shared.rs`/`shared/`, `quantum.rs`/`quantum/`, `sql.rs`, `ws.rs`, `wss.rs`/`wss/`.
- `crates/hooks/hook_photon/src/photon/LICENSE-Luxon`: BSD-3-Clause notice for ported Luxon / Luxon Server code (keep intact).

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Pure safe Rust:** `#![forbid(unsafe_code)]` is enforced crate-wide; do not introduce `unsafe`.
- **Host election & trust:** Yield host presence only to non-public (LAN or room) peers with a lower `PeerId`; never yield to a public stranger.
- **Address routing & privacy:** Distinguish local loopback clients from `ipfwd`/virtual-LAN forwarded peers (`from_this_pc`, `peer_at`). Keep peer addresses redacted and register listeners with `own`.
- **Voice room isolation:** Prefer non-voice gameplay rooms over `*_voice` secondary rooms in `pick_local_room` and `select_hosted_room`, keyed by `(app_id, room_name, actor_nr)`.
- **Third-party licence:** Preserve `crates/hooks/hook_photon/src/photon/LICENSE-Luxon` alongside the ported Photon codec/server code.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_photon -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_photon --target i686-pc-windows-msvc -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_photon`

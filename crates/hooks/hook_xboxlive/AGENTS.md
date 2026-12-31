# `hook_xboxlive` Subsystem Guide

Xbox Live / Microsoft Store (GDK) interception layer: social/profile/presence/privacy, Multiplayer Session Directory (MPSD Contract 107), Real-Time Activity (RTA) WebSocket notifications, Multiplayer Activity (MPA), and GDK networking/user/UI helpers.

## Key Modules
- `crates/hooks/hook_xboxlive/src/lib.rs`: crate root exposing the `xboxlive` module.
- `crates/hooks/hook_xboxlive/src/xboxlive/mod.rs` & `state.rs`: host rules, XUID clash handling, and traced session state.
- `crates/hooks/hook_xboxlive/src/xboxlive/api.rs` & `winhttp.rs`: HTTPS/HTTP REST router and WinHTTP interception hooks.
- `crates/hooks/hook_xboxlive/src/xboxlive/mpsd.rs`, `mpsd/crud.rs`, `mpsd/handles.rs`, `mpsd/render.rs`, `mpsd/token_tests.rs`: MPSD session/handle management mapped onto LAN lobbies.
- `crates/hooks/hook_xboxlive/src/xboxlive/rta.rs`: `wss://rta.xboxlive.com/connect` (`rta.xboxlive.com.V2`) subscriptions and MPSD shoulder taps.
- `crates/hooks/hook_xboxlive/src/xboxlive/mpa.rs`: Multiplayer Activity and invites mapped onto LAN presence.
- `crates/hooks/hook_xboxlive/src/xboxlive/real.rs`: strict-TLS pass-through to the real Xbox Live privacy service (stricter answer wins; disabled by `PEERPARTY_XBL_REAL=0`).
- `crates/hooks/hook_xboxlive/src/xboxlive/gdk_net.rs`, `gdk_user.rs`, `ui.rs`: `XNetworkingVerifyServerCertificate` pin check, GDK user identity, and Xbox invite screen redirect to PeerParty's overlay.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Privacy checks stay strict:** Real privacy, block, mute, and child-account limits from `real.rs` win over LAN defaults when reachable (`LEGAL.md`).
- **Store & achievements untouched:** Achievements, stats, title storage, and license/purchase endpoints resolve normally or stay offline.
- **Certificate pin scoping:** `XNetworkingVerifyServerCertificate` passes only for PeerParty's exact local certificate bytes.
- **FFI & lock safety:** Wrap all `extern` entry points in `ffi_fn!`, use `traced::Mutex` with `LockLevel::SdkState`, and never log auth tokens unredacted.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_xboxlive -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_xboxlive`

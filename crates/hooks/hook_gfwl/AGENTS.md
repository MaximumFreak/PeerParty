# `hook_gfwl` Subsystem Guide

Games for Windows Live (`xlive.dll`) legacy ordinal interception layer: local identity, XNet session addressing, session enumeration, and basic online presence over PeerParty's LAN engine.

## Key Modules
- `crates/hooks/hook_gfwl/src/lib.rs`: crate root exposing the `gfwl` module.
- `crates/hooks/hook_gfwl/src/gfwl/mod.rs`: top-level `xlive.dll` export/ordinal dispatch wiring.
- `crates/hooks/hook_gfwl/src/gfwl/ordinals.rs`, `ordinals/xlive.rs`, `ordinals/online.rs`: ordinal-mapped Win32/XLive FFI entry points and online stubs.
- `crates/hooks/hook_gfwl/src/gfwl/state.rs`, `state/enum_session.rs`, `state/xnet.rs`: traced session/XUID state, session enumeration, and XNet address mapping.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **FFI safety & calling convention:** Every ordinal entry point must be wrapped in `ffi_fn!` with the exact ABI expected by `xlive.dll` callers (especially on `i686-pc-windows-msvc`).
- **No unowned grants:** Marketplace, purchase, DLC, and license checks stay offline/empty (`LEGAL.md`).
- **Lock ordering:** Use `peerparty_base::sync::traced::Mutex` with `LockLevel::SdkState` and never hold locks across game callbacks or blocking I/O.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_gfwl -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_gfwl --target i686-pc-windows-msvc -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_gfwl`

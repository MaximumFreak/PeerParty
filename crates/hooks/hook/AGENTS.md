# `hook` Composition Root Guide

Injected DLL (`peerparty_hook.dll`, x64 and x86) wiring `hook_rt` and all extracted `hook_*` crates together.

## Key Modules
- `hook/src/host.rs`: zero-sized `HookHost` implementing `peerparty_hook_rt::host` capability traits.
- `hook/src/hub/`: static dispatch tables (`DNS`, `HTTPS`, `SCHANNEL`, `INVITES`, `OTHER_LOBBIES`, `OVERLAY`) and `accounts.rs`.
- `hook/src/watch/`: PEB walk, `LdrRegisterDllNotification`, and export-based SDK detection (`watch/sdk.rs`).
- `hook/src/sys/`: import-table `GetProcAddress` swap (`swap.rs`) and exit logging (`exitlog.rs`).
- `hook/src/child/`, `hook/src/curl/`, `hook/src/https/`, `hook/src/net/`, `hook/src/ipc.rs`, `hook/src/invite/`: process following, libcurl TLS hooks, local HTTPS server, DNS/VLAN/ipfwd, host pipe IPC, and invite routing.

## Invariants
- **FFI panic boundary:** Wrap every production `extern` entry point in `ffi_fn!` (enforced by `tools/hygiene_check.py`; Rust 2024 `nounwind` aborts the game on unwind).
- **Detours & errors:** Arm all inline detours through `DetourSlot` (`hook_rt::sys::detour`) and protect `GetLastError()` with `LastErrorGuard` (`hook_rt::sys::win`).
- **Locks:** Use `traced::Mutex` in strictly ascending `LockLevel` order (`DetourRegistry=1`, `HookArena=2`, `SwappedTable=3`, `Video=4`, `Input=5`, `Window=6`, `SdkState=7`, `Net=8`). Never hold internal locks across callbacks, detour arming, or OS/COM callouts.
- **Anti-cheat stop:** Never weaken detection or termination when anti-cheat modules load.
- **No brittle unwraps & centralized env:** CI bans `.unwrap()` on fallible lookups and raw `"PEERPARTY_..."` literals outside `protocol/src/env.rs`.
- **Adding a layer:** Scaffold new BaaS hook crates with `python3 tools/new_sdk.py --name <slug> --display "<Name>"` (supports `--dry-run`) and keep `protocol/src/catalog.rs`, `protocol/src/env.rs`, `hook/src/hub/mod.rs`, `hook/src/watch/`, `scan/src/compat.rs`, and `docs/design.md` in sync.

## Verification
- `cargo clippy --locked --no-deps --lib -p peerparty_hook -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook --target i686-pc-windows-msvc -- -D warnings`
- `cargo nextest run --locked -p peerparty_hook`

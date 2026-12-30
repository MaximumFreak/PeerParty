# `hook` Composition Root Guide

Injected DLL (`peerparty_hook.dll`, x64 and x86) wiring `hook_rt` and all extracted `hook_*` crates together.

## Key Modules
- `crates/hooks/hook/src/host.rs`: zero-sized `HookHost` implementing `peerparty_hook_rt::host` capability traits.
- `crates/hooks/hook/src/hub/`: static dispatch tables (`DNS`, `HTTPS`, `SCHANNEL`, `INVITES`, `OTHER_LOBBIES`, `OVERLAY`) and `accounts.rs`.
- `crates/hooks/hook/src/watch/`: PEB walk, `LdrRegisterDllNotification`, and export-based SDK detection (`watch/sdk.rs`).
- `crates/hooks/hook/src/sys/`: import-table `GetProcAddress` swap (`swap.rs`) and exit logging (`exitlog.rs`).
- `crates/hooks/hook/src/child/`, `crates/hooks/hook/src/curl/`, `crates/hooks/hook/src/https/`, `crates/hooks/hook/src/net/`, `crates/hooks/hook/src/ipc.rs`, `crates/hooks/hook/src/invite/`: process following, libcurl TLS hooks, local HTTPS server, DNS/VLAN/ipfwd, host pipe IPC, and invite routing.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Anti-cheat stop:** Never weaken detection or termination when anti-cheat modules load.
- **Adding a layer:** Scaffold new BaaS hook crates with `python3 tools/new_sdk.py --name <slug> --display "<Name>" --wire` (or `just new-sdk <slug> "<Name>" --wire`; supports `--dry-run`) and keep `crates/core/protocol/src/catalog.rs`, `crates/core/protocol/src/env.rs`, `crates/hooks/hook/src/hub/mod.rs`, `crates/hooks/hook/src/watch/`, `crates/app/scan/src/compat.rs`, and `docs/design/front-ends/*.md` in sync.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook --target i686-pc-windows-msvc -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook`

# `hook_saves` Subsystem Guide

Save-file isolation, VFS path redirection, registry isolation, and screen-preference redirection layer inside the game process.

## Key Modules
- `crates/hooks/hook_saves/src/lib.rs`: enforces `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`; defines `DemonwareStorageBridge`, `GfwlBridge`, `PlayFabBridge`, and `SteamBridge`.
- `crates/hooks/hook_saves/src/saves/vfs/`: virtual filesystem path redirection and per-instance save routing.
- `crates/hooks/hook_saves/src/saves/hooks/`: Win32 file/path API detours.
- `crates/hooks/hook_saves/src/saves/registry/`: per-instance registry redirection.
- `crates/hooks/hook_saves/src/saves/`: `adopt.rs`, `copy.rs`, `screen_ini.rs`, `screen_learn/`.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Game files stay untouched:** Never mutate original save or game files in place; redirect writes into PeerParty's isolated slot directories.
- **Cross-SDK bridges:** Query Steam/GFWL/PlayFab/Demonware state only via the bridges wired in `crates/hooks/hook_saves/src/lib.rs` (with safe fallbacks for unit tests).
- **x64 & x86 parity:** Keep changes clean on both `x86_64-pc-windows-msvc` and `i686-pc-windows-msvc`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_saves -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_saves --target i686-pc-windows-msvc -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_saves`

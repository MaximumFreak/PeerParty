# `hook_rt` Subsystem Guide

Shared runtime infrastructure for PeerParty's injected hook crates: configuration, logging, host capability bridge, Windows/PE/detour/vtable plumbing, and protocol/HTTP/WebSocket utilities.

## Key Modules
- `crates/hooks/hook_rt/src/lib.rs`: enforces `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]` and `#![cfg_attr(not(test), deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable))]`.
- `crates/hooks/hook_rt/src/config/`: hook configuration (`mod.rs`, `settings.rs`, `hooks.rs`).
- `crates/hooks/hook_rt/src/host/`: capability bridge decoupling extracted `hook_*` crates from `hook` (`traits.rs`, `types.rs`, `facade.rs` + `facade/{https,hub_group,net,process,saves,sdk,window_input}.rs`, `noop.rs`, `tests.rs`).
- `crates/hooks/hook_rt/src/sys/`: low-level primitives (`ffi.rs`, `detour.rs`, `linux_mem.rs`, `lock_order.rs`, `win.rs`, `com.rs`, `pe/`, `hook/`, `vtable.rs`, `read.rs`, `scan.rs`, `wine.rs`).
- `crates/hooks/hook_rt/src/util/`: shared BaaS/HTTP helpers (`baas.rs`, `crypto.rs`, `encoding.rs`, `http.rs`, `json.rs`, `lobbychat.rs`, `local_store.rs`, `time.rs`, `ws.rs`).
- `crates/hooks/hook_rt/src/log.rs` & `crates/hooks/hook_rt/src/conformance.rs` (test/test-util only).

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Sole home for raw detours:** `crates/hooks/hook_rt/src/sys/detour.rs` is the only file allowed to hold raw detour primitives.
- **Documentation & safety:** Keep all public items documented and every `unsafe` block/fn backed by a `// SAFETY:` or `# Safety` note.
- **Lock hierarchy runtime checks:** Debug/test builds panic on same-or-lower `LockLevel` acquisition via `lock_ordered`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_rt -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_rt --target i686-pc-windows-msvc -- -D warnings -D dead_code -D unused_imports`
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps -p peerparty_hook_rt`
- `cargo nextest run --profile ci --locked -p peerparty_hook_rt`

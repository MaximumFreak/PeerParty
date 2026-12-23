# `hook_rt` Subsystem Guide

Shared runtime infrastructure for PeerParty's injected hook crates: configuration, logging, host capability bridge, Windows/PE/detour/vtable plumbing, and protocol/HTTP/WebSocket utilities.

## Key Modules
- `crates/hooks/hook_rt/src/lib.rs`: enforces `#![deny(missing_docs, clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`.
- `crates/hooks/hook_rt/src/config/`: hook configuration (`mod.rs`, `settings.rs`, `hooks.rs`).
- `crates/hooks/hook_rt/src/host/`: capability bridge decoupling extracted `hook_*` crates from `hook` (`traits.rs`, `types.rs`, `facade.rs`, `noop.rs`, `tests.rs`).
- `crates/hooks/hook_rt/src/sys/`: low-level hook primitives:
  - `ffi.rs`: `ffi_fn!` macro, `catch_ffi`, and `FfiDefault`.
  - `detour.rs`: `DetourSlot` serialized patching wrapper.
  - `lock_order.rs`: `LockLevel` hierarchy (`DetourRegistry = 1`, `HookArena = 2`, `SwappedTable = 3`, `Video = 4`, `Input = 5`, `Window = 6`, `SdkState = 7`, `Net = 8`), `lock_ordered`, and `assert_no_locks_held`.
  - `win.rs` (`LastErrorGuard`), `com.rs`, `pe/`, `hook/`, `vtable.rs`, `read.rs`, `scan.rs`, `wine.rs`.
- `crates/hooks/hook_rt/src/util/`: shared BaaS/HTTP helpers (`baas.rs`, `crypto.rs`, `encoding.rs`, `http.rs`, `json.rs`, `lobbychat.rs`, `local_store.rs`, `time.rs`, `ws.rs`).
- `crates/hooks/hook_rt/src/log.rs` & `conformance.rs` (test/test-util only).

## Invariants
- **FFI panic safety:** All production `extern` entry points across `hook*/src/` must wrap bodies in `ffi_fn!` so Rust 2024 `nounwind` ABIs never abort the host game.
- **Detour & error safety:** `hook_rt/src/sys/detour.rs` is the sole home for raw detour primitives; callers must arm detours via `DetourSlot` and preserve `GetLastError()` with `LastErrorGuard`.
- **Lock hierarchy:** Debug/test builds panic on same-or-lower `LockLevel` acquisition (`lock_ordered`). Never hold locks across detour arming, OS/loader calls, or reentrant callbacks (`assert_no_locks_held`).
- **No brittle `.unwrap()`:** Production code avoids `.unwrap()` on fallible lookups (`.get()`, `.remove()`, `.take()`, `.pop()`, `.first()`, `.last()`, etc.).
- **Documentation & safety:** Keep all public items documented and every `unsafe` block/fn backed by a `// SAFETY:` or `# Safety` note.
- **Test isolation:** Use thread-local host overrides (`with_test_host` / `without_test_host` + `NoopHost`) instead of mutating shared globals.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_rt -- -D warnings`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_rt --target i686-pc-windows-msvc -- -D warnings`
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps -p peerparty_hook_rt`
- `cargo nextest run --locked -p peerparty_hook_rt`

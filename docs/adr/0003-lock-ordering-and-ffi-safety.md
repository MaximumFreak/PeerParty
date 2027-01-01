# ADR 0003: Strict Lock Ordering and FFI Panic Boundaries

- **Status:** Accepted
- **Date:** 2026-12

## Context

`peerparty_hook` runs inside foreign game processes on arbitrary threads, often re-entering PeerParty code via OS/COM callbacks, window procedures, or hooked SDK functions. In Rust 2024, an uncaught panic unwinding across an `extern` FFI boundary aborts the game process immediately (`nounwind`), and unordered mutex acquisition across hook subsystems risks silent deadlocks.

## Decision

Enforce two mechanical invariants (checked by CI and `tools/hygiene_check.py`):

1. **FFI panic boundaries:** Across production `crates/*/*/src/` (all workspace members, with OS/platform callback exceptions in `FFI_ALLOWLIST`), wrap every production `extern` entry point in `ffi_fn!` (`hook_rt::sys::ffi` / `vk_layer::ffi`) so panics are caught, logged, and converted to safe fallback values rather than aborting the host game.
2. **Traced locks in strict ascending `LockLevel` order:** Across production `crates/hooks/hook*/src/` outside `crates/hooks/hook_rt/src/`, disallow raw `std::sync::Mutex` and untraced `Mutex` (as well as raw detour types outside `hook_rt/src/` and immediately dropped `LastErrorGuard` temporaries across `crates/hooks/hook*/src/`). Require `base::sync::traced::Mutex` acquired via `lock_ordered` in ascending order:
   - `DetourRegistry` (1) -> `HookArena` (2) -> `SwappedTable` (3) -> `Video` (4) -> `Input` (5) -> `Window` (6) -> `SdkState` (7) -> `Net` (8).
   - Never acquire a same-or-lower level while holding a lock, and never hold an internal lock across reentrant callbacks, detour arming, or OS/COM callouts (`assert_no_locks_held`).

## Consequences

- Deadlock cycles and lock inversions surface deterministically during tests and development instead of hanging inside a game.
- Game threads remain protected against unexpected panics inside hook handlers and brittle `.unwrap()` / `.expect()` calls (also denied by workspace Clippy lints).
- New hook crates must import `traced::Mutex` and wrap every FFI boundary from day one (automated by `tools/new_sdk.py`).

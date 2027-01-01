# `hook_window` Subsystem Guide

Per-instance window containment, virtual viewport/display spoofing, focus spoofing, message hooks, and mouse-in-pointer translation (`peerparty_hook_window`).

## Key Modules
- `crates/hooks/hook_window/src/lib.rs`: public API re-exports and `WindowBridge` for save-slot / screen-preference callbacks wired by `peerparty_hook`.
- `crates/hooks/hook_window/src/window/arm.rs` & `crates/hooks/hook_window/src/window/mod.rs`: `attach_user32` detour arming, env initialization, and window lifecycle coordination.
- `crates/hooks/hook_window/src/window/placement.rs` & `crates/hooks/hook_window/src/window/zorder.rs`: pane bounds containment, `sync_window_size`, and z-order management.
- `crates/hooks/hook_window/src/window/display.rs` & `crates/hooks/hook_window/src/window/focus.rs`: virtual monitor/display mode spoofing and spoofed foreground/focus queries.
- `crates/hooks/hook_window/src/window/messages.rs` & `crates/hooks/hook_window/src/window/device.rs`: Win32 message rewriting (`post_forwarded_input`) and `WM_DEVICECHANGE` delivery.
- `crates/hooks/hook_window/src/msghook.rs` & `crates/hooks/hook_window/src/pointer.rs`: window procedure subclassing/hooks and mouse-in-pointer translation.

## Invariants
- **FFI & lock discipline:** `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`. Wrap every `extern` entry point in `ffi_fn!`, arm detours via `DetourSlot`, preserve `LastErrorGuard`, and use `traced::Mutex` in ascending `LockLevel` order (`Window = 6`).
- **No locks across Win32 callouts:** Never hold an internal mutex when calling `SendMessage`, `PostMessage`, original window procedures, or detour arming.
- **No brittle `.unwrap()`:** Production code avoids `.unwrap()` on fallible lookups or handles.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_window -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_window`

# `display` Subsystem Guide

Display, windowing, overlay window, and Linux presentation backends (`peerparty_display`).

## Key Modules
- `crates/app/display/src/desktop.rs` & `crates/app/display/src/lifecycle.rs`: cross-platform desktop geometry (`Rect`) and display/window lifecycle helpers.
- `crates/app/display/src/window.rs` & `crates/app/display/src/win_dwm.rs`: Windows layered overlay window (`Layered`) and DWM thumbnail/border helpers (`#[cfg(windows)]`).
- `crates/app/display/src/x11/`: Linux X11/Gamescope windowing, focus management, input, event loop, and swapchain (`mod.rs`, `ffi.rs`, `focus.rs`, `gamescope.rs`, `input.rs`, `event_loop.rs`, `swapchain.rs`).
- `crates/app/display/src/wayland.rs`, `crates/app/display/src/wayland/`, `crates/app/display/src/wayland_curtain.rs`: native Wayland surface and curtain windows (`dispatch.rs`, `imp.rs`).
- `crates/app/display/src/linux_present.rs` & `crates/app/display/src/linux_present/pacing.rs`: Linux Vulkan presentation and frame pacing (`#[cfg(unix)]`).
- `crates/app/display/src/unix.rs`: Unix overlay input/window shims.

## Invariants
- **Safety documentation:** `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`; document every `unsafe` block and FFI invariant.
- **Platform gating:** Keep Win32 APIs behind `#[cfg(windows)]` and X11/Wayland/Vulkan presentation behind `#[cfg(unix)]`.
- **No app-folder DLL loads:** Any dynamically loaded system libraries must be resolved from System32 on Windows.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_display -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_display`

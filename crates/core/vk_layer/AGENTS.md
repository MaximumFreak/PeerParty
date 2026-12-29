# `vk_layer` Subsystem Guide

Native Linux Vulkan implicit capture layer (`libpeerparty_vk_layer.so`) for zero-copy DMA-BUF split-screen capture.

## Key Modules
- `crates/core/vk_layer/src/lib.rs`: layer exports and lifecycle entry points.
- `crates/core/vk_layer/src/ffi.rs`: `ffi_fn!` panic boundary macro for Vulkan C ABI entry points.
- `crates/core/vk_layer/src/capture.rs`, `virtual_swapchain.rs`, `pace.rs`, `vram.rs`, `ipc.rs`: capture ring, virtual swapchain, pacing, VRAM budget clamping, and `SCM_RIGHTS` Unix socket IPC.
- `crates/core/vk_layer/src/linux/`: Vulkan dispatch hooks (`dispatch.rs`), lifecycle (`lifecycle.rs`), and swapchain management (`swapchain.rs`).
- `crates/core/vk_layer/src/gl/`: OpenGL interop capture path.

## Invariants
- **FFI panic boundaries:** Wrap every exported Vulkan/GL C entry point in `ffi_fn!` (`crates/core/vk_layer/src/ffi.rs`), verified by `tools/hygiene_check.py`.
- **Bound C strings & counts:** Validate pointer nullness and bound all `CStr`/extension-count reads from host apps before slicing or copying; `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` is enforced crate-wide.
- **No `hook*` dependency:** Keep `vk_layer` self-contained over `protocol` and `vk_proto` (Linux CI tests `vk_layer_closure` directly).
- **Fail open:** Any missing socket, unsupported modifier, or import error must cleanly fall back without crashing the game process.
- **Evict destroyed handles:** Clean up per-surface and per-swapchain maps on `vkDestroySurfaceKHR` / `vkDestroySwapchainKHR` so reused handles never inherit stale flags.

## Verification
- Linux CI builds and runs `tests/linux_runtime_probe.py --vk-layer target/debug/libpeerparty_vk_layer.so` under Lavapipe.
- `cargo clippy --locked --no-deps --all-targets -p peerparty_vk_layer -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --locked -p peerparty_vk_layer`

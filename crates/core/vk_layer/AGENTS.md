# `vk_layer` Subsystem Guide

Native Linux Vulkan implicit capture layer (`libpeerparty_vk_layer.so`) for zero-copy DMA-BUF split-screen capture.

## Key Modules
- `crates/core/vk_layer/src/lib.rs`: layer exports (`is_layer_enabled`, Linux Vulkan/GL C ABI re-exports), active swapchain tracking, and internal allocation guard.
- Cross-platform modules:
  - `crates/core/vk_layer/src/ffi.rs`: `ffi_fn!` panic boundary macro for Vulkan/GL C ABI entry points.
  - `crates/core/vk_layer/src/vk.rs`: Vulkan C ABI constants, types, and loader negotiation structs.
  - `crates/core/vk_layer/src/vram.rs`: VRAM budget clamping helpers.
  - `crates/core/vk_layer/src/gl/`: OpenGL interop capture path (`mod.rs`, `tests.rs`, `tests_sync_relay.rs`, and `imp/` containing `capture.rs`, `capture_ops.rs`, `export.rs`, `hooks.rs`, `surface.rs`, `symbols.rs`, `sys.rs`, `vk_alloc.rs`, `vk_alloc_init.rs`).
- Linux-gated modules (`#[cfg(target_os = "linux")]`):
  - `crates/core/vk_layer/src/capture.rs`, `capture_alloc.rs`, `capture_tests.rs`: DMA-BUF capture ring allocation and frame copy.
  - `crates/core/vk_layer/src/virtual_swapchain.rs`, `virtual_swapchain_tests.rs`: virtual swapchain implementation.
  - `crates/core/vk_layer/src/pace.rs`: frame pacing.
  - `crates/core/vk_layer/src/sync.rs`: synchronization helpers.
  - `crates/core/vk_layer/src/ipc.rs`, `ipc_tests.rs`: `SCM_RIGHTS` Unix domain socket IPC.
  - `crates/core/vk_layer/src/linux/`: Vulkan dispatch hooks (`dispatch.rs`), DRM format modifiers (`drm_modifiers.rs`), lifecycle (`lifecycle.rs`), swapchain management (`swapchain.rs`, `swapchain_ext.rs`, `swapchain_present.rs`), and virtual hook tests (`virtual_hook_tests*.rs`).

## Invariants
- **FFI panic boundaries:** Wrap every exported Vulkan/GL C entry point in `ffi_fn!` (`crates/core/vk_layer/src/ffi.rs`), verified by `tools/hygiene_check.py`.
- **Bound C strings & counts:** Validate pointer nullness and bound all `CStr`/extension-count reads from host apps before slicing or copying; `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` is enforced crate-wide.
- **No `hook*` dependency:** Keep `vk_layer` self-contained over `protocol` and `vk_proto` (Linux CI tests `vk_layer_closure` directly).
- **Fail open:** Any missing socket, unsupported modifier, or import error must cleanly fall back without crashing the game process.
- **Evict destroyed handles:** Clean up per-surface and per-swapchain maps on `vkDestroySurfaceKHR` / `vkDestroySwapchainKHR` so reused handles never inherit stale flags.

## Verification
- Linux CI builds and runs `tests/linux_runtime_probe.py --vk-layer target/debug/libpeerparty_vk_layer.so` under Lavapipe.
- `cargo clippy --locked --no-deps --all-targets -p peerparty_vk_layer -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_vk_layer`

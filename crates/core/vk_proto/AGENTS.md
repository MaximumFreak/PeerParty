# `vk_proto` Subsystem Guide

Dependency-free Vulkan and Linux DMA-BUF wire types, frame pacing, lock-free dispatch tables, virtual swapchain helpers, and VRAM budgeting shared by `vk_layer`, `hook_video`, and `gfx` (`peerparty_vk_proto`).

## Key Modules
- `crates/core/vk_proto/src/dmabuf.rs`: binary Unix-socket wire protocol (`SCM_RIGHTS`) for zero-copy Linux DMA-BUF frame handoff.
- `crates/core/vk_proto/src/pace.rs`: platform-independent frame-pacing math, timeouts, and lock-free pacing state machine.
- `crates/core/vk_proto/src/vk_dispatch/`: lock-free inline handle, dispatch, and per-queue submit tables with non-poisoning overflow fallback.
- `crates/core/vk_proto/src/vk_ffi.rs`: shared `#[repr(C)]` Vulkan types, constants, PFN aliases, and compact raw structs.
- `crates/core/vk_proto/src/swapchain_lifecycle/` & `crates/core/vk_proto/src/vk_swapchain/`: platform-independent virtual Vulkan swapchain state machine and image/barrier/format helpers.
- `crates/core/vk_proto/src/vram.rs`: fair-share VRAM budgeting and `VK_EXT_memory_budget` `pNext`-chain clamping.

## Invariants
- **Tier 0 foundation:** Zero third-party dependencies and no OS calls; may depend only on `peerparty_protocol` so it builds for x64/x86 hooks and Linux alike.
- **Strict docs & unsafe policy:** `#![deny(missing_docs, clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]` and `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` apply to the crate.
- **ABI stability:** Keep `#[repr(C)]` structs and wire framing backwards-compatible across `vk_layer`, `hook_video`, and `gfx`.

## Verification
- `PEERPARTY_HOOKS=none cargo clippy --locked --no-deps --all-targets -p peerparty_vk_proto -- -D warnings -D dead_code -D unused_imports`
- `PEERPARTY_HOOKS=none cargo nextest run --profile ci --locked -p peerparty_vk_proto`

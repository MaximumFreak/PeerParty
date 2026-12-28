# ADR 0007: Linux DMA-BUF `PPDB` Protocol and Implicit Vulkan Capture Layer

- **Status:** Accepted
- **Date:** 2026-12

## Context

On Linux and SteamOS split-screen sessions, copying every rendered frame back through CPU shared memory wastes memory bandwidth and adds frame-time latency. Windows uses shared DXGI textures directly, while Linux games run either natively or through Vulkan translation layers (DXVK/vkd3d/Zink) inside separate processes from the host compositor.

## Decision

1. **Binary wire protocol (`crates/core/vk_proto/src/dmabuf.rs`):** Exchange little-endian messages over a Unix domain socket (`PEERPARTY_DMABUF_SOCK`) with a fixed 12-byte header (`PPDB` magic, `VERSION`, 1-byte tag, 3 zero-reserved bytes) and `SCM_RIGHTS` file-descriptor passing. Message tags cover `Hello` (0 fds), `Surface` (`slot_count` exported DMA-BUF fds), `Frame` (optional sync fd), `Release` (0 fds), `HostCaps` (compositor GPU UUIDs and importable DRM format modifiers), `SurfaceReject` (optional `force_linear` fallback), and `PaceRing` (1 shared-memory fd for cross-process futex VBlank pacing).
2. **Implicit capture layer (`crates/core/vk_layer/src/lib.rs`):** Build `libpeerparty_vk_layer.so` as a Tier 1 crate exporting standard Vulkan loader negotiation (`peerparty_vkNegotiateLoaderLayerInterfaceVersion`, `peerparty_vkGetInstanceProcAddr`, `peerparty_vkGetDeviceProcAddr`) plus optional OpenGL `LD_PRELOAD` capture hooks (`glX*`/`egl*`). Activation requires both `PEERPARTY_VK_LAYER=1` and a non-empty `PEERPARTY_DMABUF_SOCK`. Active Vulkan capture swapchains increment `VK_ACTIVE_SWAPCHAINS` so GL hooks pass through automatically and avoid double-capturing GL-over-Vulkan drivers.
3. **Fail-open safety:** Wrap all C FFI entry points in `vk_layer::ffi::ffi_fn!`, validate all wire dimensions, plane counts, strides, and tags on decode, and fall back to linear modifiers or transparent pass-through on any error.

## Consequences

- Linux split-screen sessions achieve zero-copy GPU-to-compositor frame sharing with negotiated DRM format modifiers and explicit sync-fd handoff.
- `peerparty_vk_proto` stays Tier 0 and zero-unsafe so both the capture layer and host compositor share identical bounds-checked framing logic.
- Changes to message layout or tags require bumping `VERSION` in `crates/core/vk_proto/src/dmabuf.rs` and keeping layer and compositor in lockstep.

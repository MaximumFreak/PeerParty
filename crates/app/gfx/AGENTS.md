# `gfx` Subsystem Guide

D3D11/Vulkan split-screen compositing, DMA-BUF and shared-memory frame rings, HDR tone mapping, pane geometry, and GPU/software egui rendering.

## Key Modules
- `crates/app/gfx/src/lib.rs`: enforces `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`.
- `crates/app/gfx/src/gpu/` (Windows only, `#[cfg(windows)]`): D3D11 compositor, leaf shared types/state, display output, draw pass, renderer, and per-monitor render loop (`display.rs`, `draw.rs`, `mod.rs`, `pane.rs`, `render_loop.rs`, `renderer.rs`, `types.rs`).
- `crates/app/gfx/src/vkblit/`: Linux/Vulkan compositor blitter (`cpu.rs`, `dmabuf_import.rs`, `egui.rs`, `ffi.rs`, `gfx.rs`, `init.rs`, `render.rs`).
- `crates/app/gfx/src/dmabuf.rs` & `dmabuf/wire.rs`: zero-copy Linux DMA-BUF receiver and wire framing.
- `crates/app/gfx/src/gpu_egui.rs` & `gpu_egui/d3d11.rs`: hardware-accelerated egui renderer.
- `crates/app/gfx/src/glsl/` & `vkblit_shaders.rs`: GLSL sources (`compositor.{vert,frag}`, `egui.{vert,frag}`) and compiled SPIR-V constants.
- `crates/app/gfx/src/frame.rs`, `frame_plan.rs`, `geometry.rs`, `raster.rs`, `render.rs`, `ring.rs`, `tonemap.rs`: platform-shared frame/pane math, ring wrappers, software rasterizer, and HDR tone mapping.
- `crates/app/gfx/tests/`: `lavapipe_vulkan_smoke.rs` (Linux headless Vulkan) and `warp_d3d11_smoke.rs` (Windows WARP D3D11).

## Invariants
- **Shader regeneration:** After editing any file under `crates/app/gfx/src/glsl/`, run `python3 tools/vk_shaders.py` to regenerate `crates/app/gfx/src/vkblit_shaders.rs`.
- **Platform separation:** Keep D3D11 modules gated behind `#[cfg(windows)]` and preserve fail-open fallback to the CPU SHM `PixelFrames` path when DMA-BUF import is unavailable on Linux.
- **Zero-stall compositing:** Synchronize frame slots with GPU fences / `sync_fd` rather than CPU cross-process blocking; clear `FLAG_COMPOSITOR_LIVE` and wake waiting copies when panes hide or stop.
- **Documented unsafe:** Every `unsafe` block/fn requires a `// SAFETY:` or `# Safety` note.

## Verification
- Windows: `PEERPARTY_HOOKS=none cargo clippy --locked --no-deps --all-targets -p peerparty_gfx -- -D warnings -D dead_code -D unused_imports` and `PEERPARTY_HOOKS=none cargo nextest run --profile ci --locked -p peerparty_gfx`
- Linux (with Lavapipe ICD): `VK_ICD_FILENAMES=/usr/share/vulkan/icd.d/lvp_icd.x86_64.json PEERPARTY_HOOKS=none cargo nextest run --profile ci --locked -p peerparty_gfx`
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps -p peerparty_gfx`

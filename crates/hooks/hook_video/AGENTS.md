# `hook_video` Subsystem Guide

Graphics API interception, overlay blitting, fullscreen containment, VRAM budgeting, and split-screen frame capture.

## Key Modules
- `hook_video/src/video/dxgi.rs`, `d3d11.rs`, `d3d12.rs`, `d3d9.rs`, `gl.rs`, `vulkan/`: API hooks and capture bridges.
- `hook_video/src/video/capture/`: shared-memory ring handoff, GPU fences, and frame pacing (`RingHeader`).
- `hook_video/src/video/virtual_swapchain/`: virtual swapchain lifecycle and COM wrappers.
- `hook_video/src/video/fullscreen/`: mode list spoofing, display-change synthesis, and borderless scaling.
- `hook_video/src/video/glsl/` and `vkshaders.rs`: GLSL sources and compiled SPIR-V constants.
- `hook_video/src/video/vram.rs`: fair-share `IDXGIAdapter3` and `VK_EXT_memory_budget` clamping.

## Invariants
- **COM RAII:** Use `ComPtr<T>` and `ComRef<'a, T>` (`base::com`) instead of manual `AddRef`/`Release`.
- **Lock ordering:** Stay at `LockLevel::Video` (`4`); release internal locks before calling real `Present`, COM methods, or Vulkan drivers.
- **No CPU cross-process stalls:** Coordinate shared ring slots strictly with GPU fences and non-blocking `pace()` checks; honor `FLAG_COMPOSITOR_LIVE` so copies never hang when panes hide.
- **Shader regeneration:** After editing any file under `hook_video/src/video/glsl/`, run `python tools/vk_shaders.py` to regenerate `hook_video/src/video/vkshaders.rs`.
- **x64 & x86 parity:** Every hook change must stay clean on both `x86_64-pc-windows-msvc` and `i686-pc-windows-msvc`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_video -- -D warnings`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_video --target i686-pc-windows-msvc -- -D warnings`
- `cargo nextest run --locked -p peerparty_hook_video`

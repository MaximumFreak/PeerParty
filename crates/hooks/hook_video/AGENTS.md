# `hook_video` Subsystem Guide

Graphics API interception, overlay blitting, fullscreen containment, VRAM budgeting, and split-screen frame capture.

## Key Modules
- `crates/hooks/hook_video/src/video/`: `dxgi.rs`, `d3d11.rs`, `d3d12.rs`, `d3d9.rs`, `gl.rs`, `vulkan/` (API hooks and capture bridges).
- `crates/hooks/hook_video/src/video/capture/`: shared-memory ring handoff, GPU fences, and frame pacing (`RingHeader`).
- `crates/hooks/hook_video/src/video/virtual_swapchain/`: virtual swapchain lifecycle and COM wrappers.
- `crates/hooks/hook_video/src/video/fullscreen/`: mode list spoofing, display-change synthesis, and borderless scaling.
- `crates/hooks/hook_video/src/video/glsl/` and `crates/hooks/hook_video/src/video/vkshaders.rs`: GLSL sources and compiled SPIR-V constants.
- `crates/hooks/hook_video/src/video/vram.rs`: fair-share `IDXGIAdapter3` and `VK_EXT_memory_budget` clamping.

## Invariants
- See root `AGENTS.md` § Architecture & Hook Invariants.
- **Lock ordering:** Stay at `LockLevel::Video` (`4`); release internal locks before calling real `Present`, COM methods, or Vulkan drivers.
- **No CPU cross-process stalls:** Coordinate shared ring slots strictly with GPU fences and non-blocking `pace()` checks; honor `FLAG_COMPOSITOR_LIVE` so copies never hang when panes hide.
- **Shader regeneration:** After editing any file under `crates/hooks/hook_video/src/video/glsl/`, run `python3 tools/vk_shaders.py` to regenerate `crates/hooks/hook_video/src/video/vkshaders.rs`.
- **x64 & x86 parity:** Every hook change must stay clean on both `x86_64-pc-windows-msvc` and `i686-pc-windows-msvc`.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_video -- -D warnings -D dead_code -D unused_imports`
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_video --target i686-pc-windows-msvc -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_video`

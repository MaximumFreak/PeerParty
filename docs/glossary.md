# PeerParty Glossary

Concise reference for recurring PeerParty domain terms and their canonical source locations.

- **BaaS stand-in**: A local in-process replacement for a Backend-as-a-Service HTTP/WebSocket SDK (e.g., lobbies, matchmaking, parties, cloud saves) built on shared helpers in `crates/hooks/hook_rt/src/util/baas.rs` and scaffolded via `tools/new_sdk.py`.
- **DetourSlot**: Serialized inline-detour wrapper in `crates/hooks/hook_rt/src/sys/detour.rs`. All production detours arm through `DetourSlot` under `hook_lock` so calling the original function never panics.
- **DMA-BUF PPDB**: The little-endian 12-byte-header (`PPDB` magic) IPC wire protocol in `crates/core/vk_proto/src/dmabuf.rs` used between the Linux Vulkan capture layer (`crates/core/vk_layer/src/`) and the host compositor (`crates/app/gfx/src/dmabuf.rs`) for zero-copy `SCM_RIGHTS` frame handoff.
- **`ffi_fn!`**: Macro in `crates/hooks/hook_rt/src/sys/ffi.rs` (and `crates/core/vk_layer/src/ffi.rs`) that wraps production `extern` entry points so Rust 2024 `nounwind` ABIs catch panics instead of aborting the host game.
- **Host capability bridge**: Trait-and-bridge layer in `crates/hooks/hook_rt/src/host/` that decouples extracted `hook_*` crates from the composition root (`crates/hooks/hook/src/host.rs`) and enables isolated parallel unit tests via `with_test_host` / `NoopHost`.
- **`LastErrorGuard`**: RAII guard in `crates/hooks/hook_rt/src/sys/win.rs` that saves and restores the game thread's Win32 `GetLastError()` across internal hook work.
- **`LockLevel`**: Strict ascending lock hierarchy in `crates/hooks/hook_rt/src/sys/lock_order.rs` (`DetourRegistry=1`, `HookArena=2`, `SwappedTable=3`, `Video=4`, `Input=5`, `Window=6`, `SdkState=7`, `Net=8`), enforced in debug/test builds by `lock_ordered`.
- **PeerBoard**: Same-PC peer discovery board in `crates/core/core/src/mesh/board.rs` used alongside UDP beacons so multiple local copies find each other without external networking.
- **Redaction (`redact`)**: Address-hiding helpers in `crates/core/base/src/redact.rs` ensuring internet peers' IP addresses never reach the game, overlay, names, or logs (emits short tags unless debug logging is enabled).
- **Split-screen host / compositor**: The session orchestrator in `crates/app/host/src/session_host.rs` and `crates/app/host/src/compositor/` that launches game copies, reads captured frame rings, composites panes, and serves the in-game overlay and IPC pipe (`crates/app/host/src/session_ipc.rs`).
- **Typed-IP forwarder (`fwd`)**: TCP/UDP forwarder in `crates/core/core/src/fwd/` that delivers peer traffic to game-owned ports on the process while skipping PeerParty's own sockets registered with `crates/core/base/src/own.rs`.
- **Virtual swapchain**: Per-copy swapchain abstraction in `crates/hooks/hook_video/src/video/virtual_swapchain/` and `crates/core/vk_proto/src/vk_swapchain/` that redirects game presentation into shared-memory or DMA-BUF frame rings without blocking hidden panes.

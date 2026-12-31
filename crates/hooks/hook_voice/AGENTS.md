# `hook_voice` Subsystem Guide

Shared voice chat engine (WASAPI capture/playback, AEC, Opus codec, device watcher) and voice SDK interception layers (`peerparty_hook_voice`).

## Key Modules
- `crates/hooks/hook_voice/src/lib.rs`: public API re-exports, `UgsBridge` hook-host bridge, and `test-util` exports (`AUDIO`, `OPUS`, `Opus`, `decode_audio`).
- `crates/hooks/hook_voice/src/voice/mod.rs`: room lifecycle (`join`, `leave`, `pump`), mic/mute/pan/volume controls, and `RoomEvent` dispatch.
- `crates/hooks/hook_voice/src/voice/aec.rs`, `opus.rs`, `com.rs`, `devices.rs`, `endpoints.rs`: echo cancellation, pure-Rust Opus (`rusty-opus`), WASAPI COM, and device enumeration/watching.
- `crates/hooks/hook_voice/src/voice/vivox/` (`mod.rs`, `x64.rs`): Vivox SDK interception layer.
- `crates/hooks/hook_voice/src/voice/odin/` (`mod.rs`, `abi_v1.rs`, `abi_v2.rs`, `state.rs`) & `crates/hooks/hook_voice/src/voice/agora/` (`mod.rs`, `api.rs`, `iris.rs`, `state.rs`): Odin and Agora voice SDK layers.

## Invariants
- **FFI & safety:** `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`. Wrap every `extern` entry point in `ffi_fn!`, arm detours via `DetourSlot`, preserve `LastErrorGuard`, and use `traced::Mutex` in ascending `LockLevel` order.
- **Untrusted audio inputs:** Bound frame sizes, channel counts, and sample rates before passing network data to the Opus decoder; check room membership before admitting voice/data packets.
- **Pure-Rust codec:** Keep `rusty-opus` so the hook DLL needs no external C toolchain or codec DLL.
- **No brittle `.unwrap()`:** Production code avoids `.unwrap()` on fallible lookups/channels.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_hook_voice -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_hook_voice`
- `cargo nextest run --profile ci --locked -p peerparty_hook_voice --features test-util`

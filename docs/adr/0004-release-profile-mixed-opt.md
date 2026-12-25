# ADR 0004: Mixed Optimization Release Profile (`opt-level = "s"` + Hot `3`)

- **Status:** Accepted
- **Date:** 2026-12

## Context

`peerparty.exe` embeds both the x64 and x86 hook DLLs (`include_bytes!`). Compiling all 54 workspace crates—most of which are cold SDK control-plane/HTTP stand-ins and UI code—with `opt-level = 3` inflates the embedded DLLs and final binary size, hurts instruction-cache locality inside injected games, and slows release LTO builds. Conversely, compiling video capture, input polling, voice/Opus codecs, networking, or cryptography with `opt-level = "s"` risks frame-time spikes and audio glitches.

## Decision

Configure `[profile.release]` in `Cargo.toml` for size (`opt-level = "s"`, `lto = true`, `codegen-units = 1`, `strip = true`), and selectively override hot crates to `opt-level = 3`:

- **Hot workspace crates:** `peerparty_core`, `peerparty_base`, `peerparty_gfx`, `peerparty_companion`, `peerparty_hook_video`, `peerparty_vk_layer`, `peerparty_hook_input`, `peerparty_hook_voice`.
- **Hot crypto & audio codec crates:** `chacha20poly1305`, `chacha20`, `poly1305`, `curve25519-dalek`, `x25519-dalek`, `sha2`, `rusty-opus`.

A separate `[profile.testexe]` inherits `release` (preserving the hot `opt-level = 3` overrides) while setting `lto = false`, `codegen-units = 16`, `incremental = true`, and `strip = false` for fast SDK test-suite iteration.

## Consequences

- Smaller embedded hook DLLs and better icache locality on cold SDK paths with full throughput on frame capture, input, voice, mesh networking, and encryption.
- Adding a new latency-sensitive crate requires an explicit `[profile.release.package.<name>]` override in `Cargo.toml`.
- `[profile.dev]` keeps `debug = "line-tables-only"` and `opt-level = 2` for dependencies so local test builds stay fast and bounded in disk usage.

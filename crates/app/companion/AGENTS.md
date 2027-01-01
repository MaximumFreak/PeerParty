# `companion` Subsystem Guide

Ultra-low-latency Companion Screen streaming server, hardware/tile video encoders, TLS 1.3 + HTTP/WebSocket transport, VR-inspired ABR pacer, and zero-install WebGPU/WebCodecs/WebGL2 browser receiver (`peerparty_companion`).

## Key Modules
- `crates/app/companion/src/lib.rs`: `CompanionServer` lifecycle, pane frame tap wiring, virtual display sizing events, and public status snapshots.
- `crates/app/companion/src/config.rs`: `CompanionConfig`, `QualityPreset`, `CompanionStatus`, `CompanionTelemetry`, and pairing token / 6-character PIN generation.
- `crates/app/companion/src/net.rs`: LAN and USB-C IPv4 interface discovery (excluding loopback, APIPA, and PeerParty's `10.240.0.0/12` virtual LAN).
- `crates/app/companion/src/tls/`: zero-dependency RFC 8446 TLS 1.3 server (`X25519` + `TLS_CHACHA20_POLY1305_SHA256` + pure-Rust NIST P-256 `ecdsa_secp256r1_sha256` X.509 v3 cert with dynamic validity) with single-port HTTP/HTTPS auto-multiplexing and split reader/writer streams.
- `crates/app/companion/src/server/`: single-port HTTP/HTTPS/WS/WSS streaming server, pairing auth, session loop, and per-session codec selector.
- `crates/app/companion/src/http.rs` & `ws.rs`: hardened HTTP/1.1 + RFC 6455 WebSocket server with constant-time pairing token/PIN auth, brute-force rate limiting, and `TCP_NODELAY`.
- `crates/app/companion/src/protocol.rs`: compact binary `PPCS` v1 wire protocol (video, fMP4, delta tiles, NTP clock sync, telemetry, PLI, gamepad/mouse/keyboard input, rumble).
- `crates/app/companion/src/abr.rs`: VR-inspired AIMD + queueing-delay-gradient Adaptive Bitrate and latest-frame-only congestion pacer.
- `crates/app/companion/src/encoder/`: tiered encoders (`mf_win/` Windows Media Foundation Async MFT HW H.264/HEVC, `fmp4.rs` low-latency ISO BMFF muxer, `jpeg_tiles.rs` dirty-tile/coalesced baseline JPEG fallback with rolling intra-refresh).
- `crates/app/companion/src/input.rs`: thread-safe remote gamepad, virtual touch pad, keyboard, and mouse state bridged into `InputHub`.
- `crates/app/companion/src/web/`: embedded gzip-compressed PWA client featuring WebGPU + WGSL FidelityFX CAS, WebGL2 + GLSL CAS, WebCodecs realtime `VideoDecoder`, MSE low-latency fMP4, multi-touch virtual gamepad, Gamepad API + rumble, Pointer Lock, Wake Lock, and live glass-to-glass frame-time HUD.

## Invariants
- **Documented unsafe & bounds checking:** `#![deny(clippy::undocumented_unsafe_blocks)]` (required by the workspace unsafe-policy check) and `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` are enforced in `src/lib.rs`; `clippy::missing_safety_doc` and `missing_docs` are inherited from `[workspace.lints]` in root `Cargo.toml`.
- **No app-folder DLL loads:** All Windows Media Foundation / D3D11 / DXGI DLLs load dynamically via `LOAD_LIBRARY_SEARCH_SYSTEM32`.
- **Own socket registration:** Register every `TcpListener::bind` and `UdpSocket::bind` via `peerparty_base::own::{tcp,udp}`.
- **Address redaction:** Never log raw remote client addresses; route any client endpoint logs through `peerparty_base::redact`.
- **Bounded untrusted input:** Enforce strict maximum payload sizes, handshake timeouts, and auth attempt rate limits on all client messages.

## Verification
- `PEERPARTY_HOOKS=none cargo clippy --locked --no-deps --all-targets -p peerparty_companion -- -D warnings -D dead_code -D unused_imports`
- `PEERPARTY_HOOKS=none cargo nextest run --profile ci --locked -p peerparty_companion`

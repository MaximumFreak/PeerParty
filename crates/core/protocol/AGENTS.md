# `protocol` Subsystem Guide

Shared dependency-free contract between `app`, `hook`, and `core` (no OS calls, compiles on Windows x64/x86 and Linux).

## Key Modules
- `crates/core/protocol/src/lib.rs`: enforces `#![deny(clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]` and `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]`.
- `crates/core/protocol/src/env.rs`: centralized `PEERPARTY_*` environment variable constants and parsers (`SdkMode`, `env_bool`, `parse_bool`, `parse_list`, `parse_mode`).
- `crates/core/protocol/src/catalog.rs` & `catalog/`: SDK/layer/front-end catalog (`SDKS`, `LAYERS`, `FRONTS`, `ANTICHEAT_PATTERNS`, `is_anticheat_name`).
- `crates/core/protocol/src/detect.rs`: static multiplayer SDK filename classification (`DetectedSdk`, `CompatInfo`, `classify_sdk_filename`).
- `crates/core/protocol/src/ipc.rs` & `ipc/`: JSON-line IPC framing (`HookMsg`, `HostMsg`, `InviteBlock`, `Notice`, `NoticeCode`, `SurfaceMsg`, `read_line_capped`).
- `crates/core/protocol/src/json.rs`: exact-64-bit-ID JSON parser/writer used across IPC and REST layers.
- `crates/core/protocol/src/shm.rs`, `frame_ring.rs`, `input_shm/`: shared-memory overlay, split-screen frame ring (`RingHeader`), and virtual input blocks (`InputHeader`, `InputSnapshot`, cursor, fast-path).
- `crates/core/protocol/src/session.rs`, `saves.rs`, `transport.rs`, `icon_art.rs`: split-screen layout presets/specs, save-zone classification, pipe/TCP/SHM transport descriptors, and procedural brand icon.

## Invariants
- **Zero dependencies & OS-free:** Never add external dependencies or OS calls; this crate builds identically for x64/x86 hooks and Linux.
- **Single source for env names:** Production code outside `crates/core/protocol/src/env.rs` must reference `peerparty_protocol::env::*` constants instead of raw `"PEERPARTY_..."` string literals (enforced by CI).
- **Exact 64-bit IDs & capped reads:** Keep IPC/JSON framing bounded (`read_line_capped`) and preserve exact 64-bit integer IDs.
- **Catalog parity:** Every `DetectedSdk` variant in `detect.rs` must have a non-empty label and a matching entry in `catalog::LAYERS` (verified by unit tests).
- **Documented unsafe:** Any `unsafe` block/fn (e.g., SHM header access) requires a `// SAFETY:` or `# Safety` note.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_protocol -- -D warnings -D dead_code -D unused_imports`
- `RUSTDOCFLAGS="-D warnings" cargo doc --locked --no-deps -p peerparty_protocol`
- `cargo nextest run --profile ci --locked -p peerparty_protocol`
- `cargo test --doc --locked -p peerparty_protocol`

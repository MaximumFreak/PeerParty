# `rt` Subsystem Guide

Shared app runtime, persistent settings, localization, OS primitives, display discovery, and logging modularized from `app`.

## Key Modules
- `crates/app/rt/src/lib.rs`: enforces `#![deny(missing_docs, clippy::undocumented_unsafe_blocks, clippy::missing_safety_doc)]`.
- `crates/app/rt/src/store/`: settings store (`mod.rs`, `options.rs`, `tests.rs`) including `UpdateChannel` and `take_resettable`.
- `crates/app/rt/src/i18n.rs`: localization loader across all 15 `crates/app/rt/locales/*.txt` files.
- `crates/app/rt/src/display.rs` & `crates/app/rt/src/linux_display/`: monitor discovery (`drm.rs`, `peerparty_display::wayland_outputs`, `xrandr.rs`, `scale.rs`).
- `crates/app/rt/src/`: `os.rs`, `portable.rs`, `logging.rs`, `logging_crash.rs` (Unix), `logging_tests.rs`, `crash_report.rs`, `game_state.rs`, `launch_types.rs`, `mmap.rs` (Unix), `pin.rs`, `shell_state.rs`, `steamos.rs`.

## Invariants
- Keep all public items documented and every `unsafe` block/fn backed by a `// SAFETY:` or `# Safety` note.
- New user preferences must update `crates/app/rt/src/store/` (including `take_resettable`) and all 15 `crates/app/rt/locales/*.txt` files.
- `peerparty_protocol::icon_art` is re-exported from `crates/app/rt/src/lib.rs`; keep it lightweight with no GUI deps.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_rt -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_rt`

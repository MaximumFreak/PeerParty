# `input` Subsystem Guide

Host-side controller polling, HID/WGI/evdev/Steam Deck hidraw drivers, Windows low-level KBM hooks, and multi-instance Raw Input / SHM routing.

## Key Modules
- `crates/app/input/src/lib.rs`: enforces `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]` (inherits `missing_docs`, `clippy::undocumented_unsafe_blocks`, and `clippy::missing_safety_doc` from `[workspace.lints]`).
- `crates/app/input/src/input_hub/`: per-copy routing (`mod.rs`, `direct.rs`, `raw.rs`, `raw_enum.rs`, `routing.rs`, `session.rs`, `shm.rs`, `linux_raw.rs`).
- `crates/app/input/src/pad/`: controller polling and seat assignment (`mod.rs`, `hid.rs`, `hid_parse.rs`, `hid_win.rs`, `polling.rs`, `seats.rs`, `types.rs`, `worker.rs`).
- `crates/app/input/src/`: `input.rs` (Windows), `wake.rs` (Windows), `wgi_pads.rs`, `linux_pads.rs` (+ `_device`/`_open`), `steamdeck_hid.rs`, `stage.rs`.

## Invariants
- Every `unsafe` block/fn must carry a `// SAFETY:` or `# Safety` note.
- Keep platform-specific modules gated (`#[cfg(windows)]` / `#[cfg(unix)]`) so both Windows and Linux builds stay warning-free.
- Input ring layouts shared with `crates/hooks/hook_input` live in `crates/core/protocol`; update both sides together.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_input -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_input`

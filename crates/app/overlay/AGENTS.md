# `overlay` Subsystem Guide

Compact in-game overlay state machine, controller-first navigation rows, toasts, and egui rendering (`peerparty_overlay`).

## Key Modules
- `crates/app/overlay/src/lib.rs`: `Overlay`, `Page`, `Nav`, `Cmd`, `Seats`, `PlayerSeat`, `PlayersMode`, `Toast`, `BlockState`.
- `crates/app/overlay/src/rows.rs` & `crates/app/overlay/src/rows/pages.rs`: row builders for Split Screen, Players, Network, Profile, and Details pages.
- `crates/app/overlay/src/render.rs`, `crates/app/overlay/src/render/chrome.rs`, `crates/app/overlay/src/render/rows.rs`: egui panel layout, background chrome, and row drawing.
- `crates/app/overlay/src/tests_state.rs`, `crates/app/overlay/src/tests_state/more.rs`, `crates/app/overlay/src/tests_render.rs`: state-machine and software-render regression tests.

## Invariants
- **Safe Rust only:** `#![forbid(unsafe_code)]`; emit `Cmd` values back to `peerparty_host` instead of touching IPC, OS windows, or audio directly.
- **Stable selection keys:** Preserve selection across live state updates via `Row::key()` / `id` (never action indices), and respect `MOVED_HOLD` when a selected row disappears.
- **Two-step destructive actions:** Player blocking must go through `BlockState::Armed` (`BLOCK_ARMED`) before blocking, with undo via `BlockState::Blocked` (`BLOCK_UNDO`).
- **Controller-first navigation:** Keep every interactive control reachable via `Nav` edges (up/down/left/right/select/second/third/back/tabs).

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_overlay -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_overlay`

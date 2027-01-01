# `layout` Subsystem Guide

Interactive split-screen Layout Studio editor, pane geometry, pad navigation, and live drawing (`peerparty_layout`).

## Key Modules
- `crates/app/layout/src/lib.rs`: `LayoutStudio` state machine, `PLAYER_COLORS`, `StudioInfo`, `StudioPad`, `StudioAction`, `StudioSync`, `tick`/`tick_gpu`.
- `crates/app/layout/src/geometry.rs` & `crates/app/layout/src/geometry/dividers.rs`: pane rects, snapping, divider dragging, swapping, and multi-monitor helpers (`move_pane_to_monitor`, `slot_monitor`).
- `crates/app/layout/src/controls.rs` & `crates/app/layout/src/pad_nav.rs`: mouse/keyboard drag/edge controls and controller navigation (`Browse`, `Toolbar`, `Adjust`).
- `crates/app/layout/src/draw.rs`, `crates/app/layout/src/draw/overlay.rs`, `crates/app/layout/src/draw/pills.rs`: egui rendering for pane outlines, dividers, pills, and toolbar.
- `crates/app/layout/src/tick.rs`: per-frame update loop wiring inputs, dirty tracking, and actions.

## Invariants
- **Safe Rust only:** `#![forbid(unsafe_code)]`; keep OS/windowing calls in `peerparty_display` and input polling in `peerparty_input`.
- **Normalized coordinates:** Store pane geometry in `0..=NORM_SCALE` (`NormRect`) rather than raw screen pixels so layouts survive resolution changes.
- **No `HostMsg::Instance` spam:** Emit `StudioAction::Preview` during active drags and `StudioAction::Commit` only when settled.
- **Overlay upload gating (Linux):** Only rebuild/upload `overlay_rgba` when `overlay_dirty` is set to avoid per-tick CPU swizzling while idle.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_layout -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_layout`

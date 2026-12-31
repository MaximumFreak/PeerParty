# `shell_ui` Subsystem Guide

Unified out-of-game and in-game zoom-out top-tab shell UI built on `egui` and `peerparty_ui_kit`.

## Key Modules
- `crates/app/shell_ui/src/lib.rs`: shell state machine, phase transitions, drag-and-drop input state, and public view types.
- `crates/app/shell_ui/src/tick.rs`: frame step, keyboard/pointer/gamepad dispatch, clipboard and URL commands.
- `crates/app/shell_ui/src/chrome.rs`, `desktop_slot.rs`, `geometry.rs`, `idle.rs`, `idle_bars.rs`, `idle_types.rs`, `types.rs`: chrome layout, `DesktopSlot` ownership wrapper, stage rect math, idle lifecycle/bars/types, and shared types.
- `crates/app/shell_ui/src/players.rs`, `inputs.rs`, `inputs_stage.rs`, `perf.rs`, `perf_stage.rs`: in-game tabs.
- `crates/app/shell_ui/src/desktop/`: embedded Library, Game Details, Saves, Settings, Play Together, Welcome, and Input Stage views.

## Invariants
- **Production `unsafe` forbidden & indexing denied:** `crates/app/shell_ui/src/lib.rs` enforces `#![cfg_attr(not(test), forbid(unsafe_code))]` and `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]`. Route clipboard, URL opening, and Win32 keyboard translation through `peerparty_sys::desktop_os`.
- **Controller-first parity:** Every interactive screen must remain reachable with D-pad/stick, restore saved focus on modal close, and respect `pad_mode` glyph styles (`ui_kit`).
- **Localization:** Add every new user-visible string key to all 15 locale files under `crates/app/rt/locales/`.
- **Idle discipline:** Do not request continuous repaints when animations and transitions have settled.

## Verification
- `cargo clippy --locked --no-deps --all-targets -p peerparty_shell_ui -- -D warnings -D dead_code -D unused_imports`
- `cargo nextest run --profile ci --locked -p peerparty_shell_ui`

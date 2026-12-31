# `ui_kit` Subsystem Guide

Shared `egui` UI primitives modularized from `app` (`peerparty_ui_kit`): theme tokens, font loading, vector icons, reusable widgets, animations, dialogs/headers, gamepad navigation, and lightweight pattern matching.

## Key Modules
- `crates/app/ui_kit/src/theme.rs`, `sys_fonts.rs`, `icons.rs`, `fx.rs`: color/spacing tokens, system font loading, vector icons, and animation helpers.
- `crates/app/ui_kit/src/widgets.rs`, `shared.rs`, `shell_chrome.rs`, `input_stage.rs`: reusable controls, shared dialogs/headers, shell chrome, and Input Stage drawing primitives.
- `crates/app/ui_kit/src/nav.rs`, `padgate.rs`, `pads.rs`: gamepad navigation helpers, debounce gating, and controller glyph/label helpers.
- `crates/app/ui_kit/src/pattern.rs`: lightweight pattern-matching helpers for UI filtering.

## Invariants
- **Strict safety & docs policy:** `#![forbid(unsafe_code)]`, `#![cfg_attr(not(test), deny(clippy::indexing_slicing))]`, and workspace `missing_docs` apply to the entire crate.
- **No app/host upward dependencies:** Keep `ui_kit` at Tier 2a; do not depend on `layout`, `overlay`, `shell_ui`, `host`, or `app`.
- **Cross-platform UI primitives:** Avoid OS-only assumptions so both desktop UI and in-game shell renderers can share every widget.

## Verification
- `PEERPARTY_HOOKS=none cargo clippy --locked --no-deps --all-targets -p peerparty_ui_kit -- -D warnings -D dead_code -D unused_imports`
- `PEERPARTY_HOOKS=none cargo nextest run --profile ci --locked -p peerparty_ui_kit`

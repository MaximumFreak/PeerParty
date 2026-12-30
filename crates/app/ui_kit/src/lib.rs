//! Shared egui UI primitives modularized from `app`: theme tokens and font loading,
//! vector icons, reusable widgets, animation helpers, shared dialogs/headers, gamepad
//! navigation and debounce gating, and lightweight pattern matching.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

pub mod fx;
pub mod icons;
pub mod input_stage;
pub mod nav;
pub mod padgate;
pub mod pads;
pub mod pattern;
pub mod shared;
pub mod shell_chrome;
pub mod sys_fonts;
pub mod theme;
pub mod widgets;

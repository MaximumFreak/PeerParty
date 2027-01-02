//! Live Compositor Layout Studio ("Edit Mode"): a translucent interactive canvas drawn
//! directly over the live running split-screen game frames.
//!
//! Players drag shared dividers to rebalance panes (e.g. 50/50 -> 65/35), grab corners
//! or edges for free-form resizing and Picture-in-Picture, drag one pane onto another to
//! swap players, cycle per-pane Fit/Fill/Stretch and virtual aspect ratios (Match, 16:9,
//! 16:10, 4:3, 21:9), mute individual copies, expand a player to full screen, and save
//! their custom layout for the game while watching the live game HUDs underneath update
//! in real time. Full controller support with live button prompts is built in alongside
//! mouse and keyboard editing.

#![forbid(unsafe_code)]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

mod controls;
mod draw;
mod geometry;
mod pad_nav;
mod studio;
#[cfg(test)]
mod tests;
mod tick;
mod types;

pub use draw::EmbeddedDrawArgs;
pub use geometry::{move_pane_to_monitor, slot_monitor};
pub use studio::LayoutStudio;
pub(crate) use studio::fill_fixed_res_panes;
#[cfg(test)]
pub(crate) use studio::fixed_res_panes;
pub use types::{
    PLAYER_COLORS, PlayerInfo, StudioAction, StudioInfo, StudioPad, StudioSync, player_accent_rgba,
};

pub(crate) use peerparty_display::desktop::{self, Rect as ScreenRect};
#[cfg(unix)]
pub(crate) use peerparty_display::unix::{input, window};
#[cfg(windows)]
pub(crate) use peerparty_display::window;
#[cfg(windows)]
pub(crate) use peerparty_input::input;
pub(crate) use peerparty_input::pad;
pub(crate) use peerparty_protocol::session::{LayoutPreset, PaneFit, PaneSlot};
pub(crate) use peerparty_rt::t;
pub(crate) use peerparty_ui_kit::shared::{FRAME_GAP, scale_for};
pub(crate) use peerparty_ui_kit::theme;
pub(crate) use types::{
    Axis, BAR_BG, BORDER, BTN_ACTIVE, BTN_BG, BTN_HOV, DragMode, Edges, FIXED_RES_SETTLE,
    PAD_STEP_COARSE, PAD_STEP_FINE, PILL_BG, PadMode, SEAM_TOL, SNAP_RADIUS, SNAP_STOPS,
    SharedDivider,
};

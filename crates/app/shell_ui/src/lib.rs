//! Unified Zoom-Out Top-Tab Shell rendered directly on GPU Layer 2 (Windows D3D11)
//! or Vulkan overlay (Linux/SteamOS).
//!
//! When summoned during a split-screen session (`Shift+Tab`, Guide chord, or `Ctrl+Alt+E`),
//! the live Layer 1 game panes smoothly zoom out into a framed **Live Stage** via
//! `StageTransform` (zero `WM_SIZE` sent to games!) while the unified PeerParty shell glides
//! in with the exact same chrome, Library, Players, and Settings UI as out-of-game:
//! `Library` · `Players` · `Settings` | `Layout` · `Inputs` · `Performance`
//! plus live status pills, bottom hint bar, and `<- Resume`.
#![cfg_attr(not(test), forbid(unsafe_code))]
#![cfg_attr(
    not(test),
    deny(clippy::indexing_slicing, clippy::panic, clippy::unreachable)
)]

#[cfg(test)]
use std::time::Instant;

#[cfg(test)]
use eframe::egui::{self, Rect};
pub use idle_types::{
    IdleBottomBarFocus, IdleBottomBarModals, IdleBottomBarState, IdlePendingLaunch,
    IdleShortcutResult, IdleTopBarOutput, IdleTopBarState,
};
pub use lifecycle::ShellOpenArgs;
#[cfg(all(test, unix))]
use peerparty_display::unix::input;
#[cfg(all(test, windows))]
use peerparty_input::input;
#[cfg(test)]
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
#[cfg(test)]
use peerparty_input::pad::{DeviceInfo, Style};
#[cfg(test)]
use peerparty_input::stage::StageDevice;
#[cfg(test)]
use peerparty_layout::StudioInfo;
#[cfg(test)]
use peerparty_perf::PerfSnapshot;
#[cfg(test)]
use peerparty_rt::launch_types::InstanceInputs;
#[cfg(test)]
use peerparty_ui_kit::shell_chrome::TOP_BAR_H;
pub use tick::{PreparedTick, ShellFinishTickArgs, ShellPrepareTickArgs, ShellTickArgs};

mod app;
pub(crate) use app::{
    INPUT_DRAG_PICKUP_SECS, INPUT_DRAG_THRESHOLD, INPUT_DROP_RIPPLE_SECS, INPUT_SNAP_BACK_SECS,
    ShellFeedback, TAB_TRANSITION_SECS, TOAST_IN_SECS, TOAST_OUT_SECS, TOAST_SHOW_SECS,
};
pub use app::{IdleShellUi, ShellUi};

mod desktop_slot;
pub use desktop_slot::DesktopSlot;

mod state;
pub(crate) use state::{CloseConfirm, DragPhase, InputDrag, PerfNoticesDrawer, SnapBack};

pub mod backend;
mod chrome;
mod chrome_bars;
mod companion_card;
pub mod desktop;
mod geometry;
#[cfg(windows)]
pub use geometry::vk_to_key;
mod idle;
mod idle_app;
mod idle_bars;
mod idle_types;
mod input_widgets;
mod inputs;
mod inputs_stage;
mod inputs_stage_chips;
mod lifecycle;
mod osk;
mod perf;
mod perf_cards;
mod perf_stage;
mod players;
mod players_rows;
mod players_types;
mod shell_impl;
/// Non-poisoning mutex wrapper.
pub mod sync;
#[cfg(test)]
mod tests;
mod tick;
mod tick_input;
/// Shared shell state snapshots, tab definitions, and emitted action types.
pub mod types;

pub use chrome::{paint_stage_bezel, paint_stage_placeholder_card, paint_stage_status_pill};
pub use geometry::map_slot_to_stage;
pub use geometry::{compute_stage_rect, compute_stage_rect_for_aspect};
pub use types::{
    LibraryPanelOutcome, PaneVisualState, ShellAction, ShellChromeView, ShellCompanionView,
    ShellInputView, ShellInviteRow, ShellMode, ShellPerfView, ShellPlayerRow, ShellPlayersView,
    ShellSessionView, ShellTab, SnackTone, SwitchGameRequest, resolve_glyph_style,
};

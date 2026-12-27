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
#![deny(missing_docs)]

use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{self, Rect};

use backend::AppBackend;
use desktop::DesktopSlot;
pub use idle::{
    IdleBottomBarFocus, IdleBottomBarModals, IdleBottomBarState, IdlePendingLaunch,
    IdleShortcutResult, IdleTopBarOutput, IdleTopBarState,
};
pub use lifecycle::ShellOpenArgs;
use peerparty_gfx::render;
#[cfg(test)]
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
#[cfg(test)]
use peerparty_input::pad::{DeviceInfo, Style};
#[cfg(test)]
use peerparty_input::stage::StageDevice;
use peerparty_layout::LayoutStudio;
#[cfg(test)]
use peerparty_layout::StudioInfo;
#[cfg(test)]
use peerparty_perf::PerfSnapshot;
#[cfg(test)]
use peerparty_rt::launch_types::InstanceInputs;
#[cfg(test)]
use peerparty_ui_kit::shell_chrome::TOP_BAR_H;
pub use tick::{PreparedTick, ShellFinishTickArgs, ShellPrepareTickArgs, ShellTickArgs};

#[cfg(unix)]
use peerparty_display::unix::input;
#[cfg(windows)]
use peerparty_input::input;

const ZOOM_OUT_MS: f32 = 190.0;
const ZOOM_IN_MS: f32 = 155.0;
const TAB_TRANSITION_SECS: f32 = 0.13;
const TOAST_SHOW_SECS: f32 = 2.0;
const TOAST_IN_SECS: f32 = 0.16;
const TOAST_OUT_SECS: f32 = 0.24;
const INPUT_DRAG_THRESHOLD: f32 = 4.0;
const INPUT_DRAG_PICKUP_SECS: f32 = 0.12;
const INPUT_DROP_RIPPLE_SECS: f32 = 0.32;
const INPUT_SNAP_BACK_SECS: f32 = 0.18;
/// How long to hold on the framed `Session` tab once all players are live before
/// smoothly zooming into fullscreen gameplay (user can still click to enter immediately).
const AUTO_ZOOM_READY_HOLD_SECS: f32 = 2.0;

mod state;
pub(crate) use state::{
    CloseConfirm, DragPhase, InputDrag, InputState, InputsTabState, PerfNoticesDrawer,
    PerfTabState, PlayersTabState, PointerState, RenderCache, ShellPhase, ShellToast, SnapBack,
};

pub mod backend;
mod chrome;
mod chrome_bars;
mod companion_card;
pub mod desktop;
mod geometry;
#[cfg(windows)]
pub use geometry::vk_to_key;
mod idle;
mod input_widgets;
mod inputs;
mod inputs_stage;
mod inputs_stage_chips;
mod lifecycle;
mod perf;
mod perf_cards;
mod perf_stage;
mod players;
mod players_rows;
mod players_types;
mod shell_impl;
pub(crate) mod sync;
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

/// `Send`-safe Idle-mode [`ShellUi`] without a session [`LayoutStudio`] (which owns
/// platform-specific preview window handles on Windows).
pub type IdleShellUi = ShellUi<()>;

/// Animation and controller-haptic feedback toggles for [`ShellUi`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShellFeedback {
    animations: bool,
    haptics: bool,
}

/// Unified shell UI state shared across Idle launcher and in-game overlay modes.
pub struct ShellUi<S = LayoutStudio> {
    /// Whether the shell overlay is currently open.
    pub active: bool,
    /// Currently selected top-level tab.
    pub tab: ShellTab,
    pub(crate) mode: ShellMode,
    single_copy: bool,
    phase: ShellPhase,
    /// Zoom-out animation progress (`0.0` hidden, `1.0` fully open).
    pub stage_t: f32,
    /// Smoothed logical stage rect so switching between tabs glides the live game panes
    /// fluidly on the GPU instead of snapping in one frame.
    visual_stage: Option<Rect>,
    anim_at: Instant,
    feedback: ShellFeedback,
    /// Layout studio state (or `()` in `IdleShellUi`).
    pub studio: S,
    /// Narrow backend boundary for OS/library/update/SteamOS operations.
    backend: Arc<dyn AppBackend>,
    /// Unified desktop/embedded state (`Owned` in Idle/CLI mode, `Shared` during in-process sessions).
    desktop: DesktopSlot,
    ctx: egui::Context,
    render: render::Renderer,
    fonts: bool,
    ppp: f32,
    pointer: PointerState,
    input: InputState,
    on_steamos: bool,
    focus_panel: bool,
    tab_anim_at: Option<Instant>,
    tab_slide_dir: f32,
    toast: Option<ShellToast>,
    next_wakeup: Option<Instant>,
    perf_tab: PerfTabState,
    gamebar_tip: bool,
    inputs_tab: InputsTabState,
    confirm_close: Option<CloseConfirm>,
    close_hold: peerparty_ui_kit::shared::HoldConfirm,
    players_tab: PlayersTabState,
    /// Timestamp of the last rendered shell frame.
    pub last_frame: Instant,
    cache: RenderCache,
}

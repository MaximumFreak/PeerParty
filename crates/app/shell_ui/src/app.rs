//! Core [`ShellUi`] state struct, [`IdleShellUi`] alias, and animation timing constants
//! extracted from `lib.rs` so shell submodules depend one-way on `app` rather than the crate root.

use std::sync::Arc;
use std::time::Instant;

use eframe::egui::{self, Rect};
use peerparty_gfx::render;
use peerparty_layout::LayoutStudio;

use crate::backend::AppBackend;
use crate::desktop_slot::DesktopSlot;
use crate::state::{
    CloseConfirm, InputState, InputsTabState, PerfTabState, PlayersTabState, PointerState,
    RenderCache, ShellPhase, ShellToast,
};
use crate::types::{ShellMode, ShellTab};

pub(crate) const ZOOM_OUT_MS: f32 = 190.0;
pub(crate) const ZOOM_IN_MS: f32 = 155.0;
pub(crate) const TAB_TRANSITION_SECS: f32 = 0.13;
pub(crate) const TOAST_SHOW_SECS: f32 = 2.0;
pub(crate) const TOAST_IN_SECS: f32 = 0.16;
pub(crate) const TOAST_OUT_SECS: f32 = 0.24;
pub(crate) const INPUT_DRAG_THRESHOLD: f32 = 4.0;
pub(crate) const INPUT_DRAG_PICKUP_SECS: f32 = 0.12;
pub(crate) const INPUT_DROP_RIPPLE_SECS: f32 = 0.32;
pub(crate) const INPUT_SNAP_BACK_SECS: f32 = 0.18;
/// How long to hold on the framed `Session` tab once all players are live before
/// smoothly zooming into fullscreen gameplay (user can still click to enter immediately).
pub(crate) const AUTO_ZOOM_READY_HOLD_SECS: f32 = 2.0;

/// `Send`-safe Idle-mode [`ShellUi`] without a session [`LayoutStudio`] (which owns
/// platform-specific preview window handles on Windows).
pub type IdleShellUi = ShellUi<()>;

/// Animation and controller-haptic feedback toggles for [`ShellUi`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShellFeedback {
    pub(crate) animations: bool,
    pub(crate) haptics: bool,
}

/// Unified shell UI state shared across Idle launcher and in-game overlay modes.
pub struct ShellUi<S = LayoutStudio> {
    /// Whether the shell overlay is currently open.
    pub active: bool,
    /// Currently selected top-level tab.
    pub tab: ShellTab,
    pub(crate) mode: ShellMode,
    pub(crate) single_copy: bool,
    pub(crate) phase: ShellPhase,
    /// Zoom-out animation progress (`0.0` hidden, `1.0` fully open).
    pub stage_t: f32,
    /// Smoothed logical stage rect so switching between tabs glides the live game panes
    /// fluidly on the GPU instead of snapping in one frame.
    pub(crate) visual_stage: Option<Rect>,
    pub(crate) anim_at: Instant,
    pub(crate) feedback: ShellFeedback,
    /// Layout studio state (or `()` in `IdleShellUi`).
    pub studio: S,
    /// Narrow backend boundary for OS/library/update/SteamOS operations.
    pub(crate) backend: Arc<dyn AppBackend>,
    /// Unified desktop/embedded state (`Owned` in Idle/CLI mode, `Shared` during in-process sessions).
    pub(crate) desktop: DesktopSlot,
    pub(crate) ctx: egui::Context,
    pub(crate) render: render::Renderer,
    pub(crate) fonts: bool,
    pub(crate) ppp: f32,
    pub(crate) pointer: PointerState,
    pub(crate) input: InputState,
    pub(crate) on_steamos: bool,
    pub(crate) focus_panel: bool,
    pub(crate) tab_anim_at: Option<Instant>,
    pub(crate) tab_slide_dir: f32,
    pub(crate) toast: Option<ShellToast>,
    pub(crate) next_wakeup: Option<Instant>,
    pub(crate) perf_tab: PerfTabState,
    pub(crate) gamebar_tip: bool,
    pub(crate) inputs_tab: InputsTabState,
    pub(crate) confirm_close: Option<CloseConfirm>,
    pub(crate) close_hold: peerparty_ui_kit::shared::HoldConfirm,
    pub(crate) players_tab: PlayersTabState,
    /// Timestamp of the last rendered shell frame.
    pub last_frame: Instant,
    pub(crate) cache: RenderCache,
}

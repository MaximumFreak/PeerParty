//! Shell UI state structs extracted from the `peerparty_shell_ui` composition root.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Rect};
use peerparty_input::stage::StageDevice;
use peerparty_layout::{StudioInfo, StudioPad};
use peerparty_perf::{IssueKind, PerfIssue, PerfSnapshot};

use crate::backend::AppBackend;
use crate::desktop::DesktopState;
use crate::types::{ShellSessionView, ShellTab};

/// Ownership slot for [`DesktopState`] inside [`crate::ShellUi`].
///
/// Idle mode holds [`DesktopSlot::Owned`]; in-process Windows sessions temporarily borrow a
/// [`DesktopSlot::Shared`] handle so the live desktop state survives across session enter/exit;
/// out-of-process CLI sessions lazily construct [`DesktopSlot::Owned`] on demand.
#[derive(Default)]
pub enum DesktopSlot {
    /// No desktop state attached yet.
    #[default]
    Empty,
    /// Exclusively owned desktop state.
    Owned(Box<DesktopState>),
    /// Shared desktop state borrowed across an in-process session.
    Shared(Arc<Mutex<Option<Box<DesktopState>>>>),
}

impl DesktopSlot {
    pub(crate) fn with_ref<R>(&self, f: impl FnOnce(&DesktopState) -> R) -> Option<R> {
        match self {
            DesktopSlot::Empty => None,
            DesktopSlot::Owned(d) => Some(f(d)),
            DesktopSlot::Shared(slot) => slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref()
                .map(f),
        }
    }

    pub(crate) fn with_mut<R>(&mut self, f: impl FnOnce(&mut DesktopState) -> R) -> Option<R> {
        match self {
            DesktopSlot::Empty => None,
            DesktopSlot::Owned(d) => Some(f(d)),
            DesktopSlot::Shared(slot) => slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref_mut()
                .map(f),
        }
    }

    pub(crate) fn ensure_with<R>(
        &mut self,
        ctx: &egui::Context,
        backend: &Arc<dyn AppBackend>,
        f: impl FnOnce(&mut DesktopState) -> R,
    ) -> R {
        match self {
            DesktopSlot::Empty => {
                let mut d = Box::new(DesktopState::new_embedded(ctx.clone(), Arc::clone(backend)));
                let r = f(&mut d);
                *self = DesktopSlot::Owned(d);
                r
            }
            DesktopSlot::Owned(d) => f(d),
            DesktopSlot::Shared(slot) => {
                let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
                let d = guard.get_or_insert_with(|| {
                    Box::new(DesktopState::new_embedded(ctx.clone(), Arc::clone(backend)))
                });
                f(d)
            }
        }
    }
}

pub(crate) struct ShellToast {
    pub(crate) text: String,
    pub(crate) color: Color32,
    pub(crate) icon: peerparty_ui_kit::icons::Icon,
    pub(crate) at: Instant,
    pub(crate) duration: Option<Duration>,
    pub(crate) dismissible: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum DragPhase {
    Pending,
    Active { picked_at: Instant },
}

pub(crate) struct InputDrag {
    pub(crate) device: StageDevice,
    pub(crate) from_pane: Option<usize>,
    pub(crate) origin: Pos2,
    pub(crate) start_pos: Pos2,
    pub(crate) ghost_pos: Pos2,
    pub(crate) phase: DragPhase,
}

impl InputDrag {
    pub(crate) fn is_active(&self) -> bool {
        matches!(self.phase, DragPhase::Active { .. })
    }

    pub(crate) fn picked_at(&self) -> Option<Instant> {
        match self.phase {
            DragPhase::Pending => None,
            DragPhase::Active { picked_at } => Some(picked_at),
        }
    }
}

pub(crate) struct CloseConfirm {
    pub(crate) focus: bool,
    pub(crate) btn_id: Option<egui::Id>,
}

/// Open state of the expandable Performance Notices drawer: freezes the notice list while
/// open so cards never pop in/out or jump vertically under D-pad/pointer navigation.
pub(crate) struct PerfNoticesDrawer {
    pub(crate) pinned: Vec<PerfIssue>,
    pub(crate) applied: Vec<IssueKind>,
}

pub(crate) struct DropRipple {
    pub(crate) pane: usize,
    pub(crate) center: Pos2,
    pub(crate) color: Color32,
    pub(crate) started_at: Instant,
}

pub(crate) struct SnapBack {
    pub(crate) device: StageDevice,
    pub(crate) from: Pos2,
    pub(crate) to: Pos2,
    pub(crate) started_at: Instant,
}

/// Zoom and launch-auto-zoom lifecycle of the Unified Shell.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) enum ShellPhase {
    #[default]
    Closed,
    /// Zooming out or open; `gliding` tracks smooth tab-to-tab stage rect interpolation.
    Open {
        gliding: bool,
        launch_started: Option<Instant>,
    },
    /// Opened right after a launch: stays framed on `Players` watching copies come alive,
    /// then automatically zooms in once ready (unless the user switches tabs).
    AutoZoom {
        gliding: bool,
        launch_started: Instant,
        ready_since: Option<Instant>,
    },
    /// Zooming back into fullscreen from the captured `from` stage rect.
    Closing { from: Option<Rect> },
}

impl ShellPhase {
    pub(crate) fn is_opening(self) -> bool {
        matches!(self, Self::Open { .. } | Self::AutoZoom { .. })
    }

    pub(crate) fn is_auto_zoom(self) -> bool {
        matches!(self, Self::AutoZoom { .. })
    }

    pub(crate) fn is_gliding(self) -> bool {
        matches!(
            self,
            Self::Open { gliding: true, .. } | Self::AutoZoom { gliding: true, .. }
        )
    }

    pub(crate) fn launch_started(self) -> Option<Instant> {
        match self {
            Self::Open { launch_started, .. } => launch_started,
            Self::AutoZoom { launch_started, .. } => Some(launch_started),
            Self::Closed | Self::Closing { .. } => None,
        }
    }

    pub(crate) fn ready_since(self) -> Option<Instant> {
        match self {
            Self::AutoZoom { ready_since, .. } => ready_since,
            _ => None,
        }
    }

    pub(crate) fn set_gliding(&mut self, val: bool) {
        match self {
            Self::Open { gliding, .. } | Self::AutoZoom { gliding, .. } => *gliding = val,
            Self::Closed | Self::Closing { .. } => {}
        }
    }

    pub(crate) fn cancel_auto_zoom(&mut self) {
        if let Self::AutoZoom {
            gliding,
            launch_started,
            ..
        } = *self
        {
            *self = Self::Open {
                gliding,
                launch_started: Some(launch_started),
            };
        }
    }
}

/// Pointer cursor, visibility, and hardware-cursor tracking for the shell.
pub(crate) struct PointerState {
    pub(crate) cursor: Pos2,
    pub(crate) visible: bool,
    pub(crate) down: bool,
    pub(crate) hw_cursor: bool,
    pub(crate) mon_origin: (i32, i32),
    pub(crate) last_cursor_icon: egui::CursorIcon,
    pub(crate) mouse_logged: bool,
    /// Anchor pointer position used to ignore synthetic startup `Input::Pos` and
    /// sub-threshold jitter while `input.last_nav_was_pad` is active.
    pub(crate) pad_pointer_anchor: Option<Pos2>,
}

/// Tracked keyboard modifier state and OS-seeding flags for shell input.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ModifierState {
    pub(crate) shift_down: bool,
    pub(crate) ctrl_down: bool,
    pub(crate) alt_down: bool,
    /// True when `shift_down` / `ctrl_down` was seeded from OS `GetAsyncKeyState` on open
    /// (pre-capture, e.g. `Shift+Tab`), so it can self-heal if the release happened before
    /// the low-level keyboard hook took over.
    pub(crate) shift_from_os: bool,
    pub(crate) ctrl_from_os: bool,
}

/// Keyboard modifier tracking, controller navigation repeat, and focus haptics.
pub(crate) struct InputState {
    pub(crate) mods: ModifierState,
    pub(crate) tab_armed: bool,
    pub(crate) esc_prev: peerparty_ui_kit::shared::EdgeLatch,
    pub(crate) pad_prev: u32,
    pub(crate) pad_repeat: peerparty_ui_kit::shared::RepeatTimer,
    pub(crate) pad_scroll_y: f32,
    pub(crate) osk_last_at: Option<Instant>,
    pub(crate) last_nav_was_pad: bool,
    pub(crate) nav_haptic_armed: bool,
    pub(crate) nav_prev_focus: Option<egui::Id>,
}

/// Interactive drag-and-drop and controller-assignment state for the Inputs tab.
pub(crate) struct InputsTabState {
    pub(crate) selected_device: Option<StageDevice>,
    pub(crate) pad_target_pane: Option<usize>,
    pub(crate) focused_device: Option<StageDevice>,
    pub(crate) input_drag: Option<InputDrag>,
    pub(crate) drop_ripples: Vec<DropRipple>,
    pub(crate) snap_backs: Vec<SnapBack>,
    pub(crate) pane_rects: Vec<(usize, Rect)>,
    pub(crate) last_tick: Instant,
    pub(crate) any_active: bool,
}

/// Selection and drawer state for the Performance tab.
pub(crate) struct PerfTabState {
    pub(crate) sparkline_focused: bool,
    /// Player pane currently selected/expanded on the Performance tab (clicked in Live View or panel).
    pub(crate) selected_pane: Option<usize>,
    /// True to plot Frametime (ms) instead of FPS in the Performance panel's per-player sparklines.
    pub(crate) graph_frametime: bool,
    /// Open Performance Notices drawer state (frozen notice list + applied fixes).
    pub(crate) notices: Option<PerfNoticesDrawer>,
}

/// Selection, confirmation, and active-copy tracking for the Players tab.
pub(crate) struct PlayersTabState {
    pub(crate) expanded_peer: Option<String>,
    pub(crate) block_armed: Option<(String, Instant)>,
    pub(crate) blocked_undo: Option<(usize, String, String, Instant)>,
    pub(crate) active_copy: usize,
    pub(crate) active_copy_synced: bool,
}

/// Frame-level dirty tracking and cached last-rendered snapshots for the shell compositor.
pub(crate) struct RenderCache {
    pub(crate) dirty: bool,
    /// True while egui requests immediate/short-delay repaints (e.g. smooth wheel scroll or
    /// hover tweens), keeping host tick pacing at 8ms (~125 Hz) until the motion settles.
    pub(crate) egui_fast_anim: bool,
    pub(crate) has_rendered_frame: bool,
    pub(crate) last_tab: ShellTab,
    pub(crate) last_stage_px: Option<[f32; 4]>,
    pub(crate) last_screen_px: (u32, u32),
    pub(crate) last_ppp_bits: u32,
    pub(crate) last_pad: StudioPad,
    pub(crate) last_view: Option<ShellSessionView>,
    pub(crate) last_studio_info: Option<StudioInfo>,
    pub(crate) last_perf: Option<PerfSnapshot>,
    pub(crate) last_view_gen: Option<u64>,
    pub(crate) last_perf_gen: Option<u64>,
    pub(crate) last_accept_input: bool,
    #[cfg(unix)]
    pub(crate) overlay_rgba: Option<std::sync::Arc<peerparty_gfx::vkblit::OverlayPixels>>,
    #[cfg(unix)]
    pub(crate) overlay_dirty: bool,
}

//! Unified Zoom-Out Top-Tab Shell rendered directly on GPU Layer 2 (Windows D3D11)
//! or Vulkan overlay (Linux/SteamOS).
//!
//! When summoned during a split-screen session (`Shift+Tab`, Guide chord, or `Ctrl+Alt+E`),
//! the live Layer 1 game panes smoothly zoom out into a framed **Live Stage** via
//! `StageTransform` (zero `WM_SIZE` sent to games!) while the unified PeerParty shell glides
//! in with the exact same chrome, Library, Players, and Settings UI as out-of-game:
//! `Library` ? `Players` ? `Settings` | `Layout` ? `Inputs` ? `Performance`
//! plus live status pills, bottom hint bar, and `? Resume`.

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Key, Modifiers, Pos2, Rect, pos2, vec2};
use peerparty_protocol::session::PaneSlot;

use backend::{LauncherBackend, NoopLauncherBackend};
use desktop::{DesktopSlot, DesktopState};
pub use idle::{
    IdleBottomBarState, IdlePendingLaunch, IdleShortcutResult, IdleTopBarOutput, IdleTopBarState,
};
use peerparty_launcher_gfx::render;
#[cfg(test)]
use peerparty_launcher_input::input_hub::{KbmDeviceInfo, KbmKind};
#[cfg(test)]
use peerparty_launcher_input::pad::{DeviceInfo, Style};
use peerparty_launcher_input::stage::StageDevice;
use peerparty_launcher_layout::{LayoutStudio, PLAYER_COLORS, StudioInfo, StudioPad, StudioSync};
use peerparty_launcher_perf::{IssueKind, PerfIssue, PerfSnapshot};
#[cfg(test)]
use peerparty_launcher_rt::launch_types::InstanceInputs;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_rt::t;
#[cfg(test)]
use peerparty_launcher_ui_kit::shell_chrome::TOP_BAR_H;
use peerparty_launcher_ui_kit::theme::{self, ACCENT_HI};
use peerparty_launcher_ui_kit::widgets;
pub use tick::PreparedTick;

#[cfg(unix)]
use peerparty_launcher_display::unix::input;
#[cfg(windows)]
use peerparty_launcher_input::input;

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

pub(crate) struct ShellToast {
    pub(crate) text: String,
    pub(crate) color: Color32,
    pub(crate) icon: peerparty_launcher_ui_kit::icons::Icon,
    pub(crate) at: Instant,
    pub(crate) duration: Option<Duration>,
    pub(crate) dismissible: bool,
}

#[derive(Clone, Copy)]
enum DragPhase {
    Pending,
    Active { picked_at: Instant },
}

struct InputDrag {
    device: StageDevice,
    from_pane: Option<usize>,
    origin: Pos2,
    start_pos: Pos2,
    ghost_pos: Pos2,
    phase: DragPhase,
}

impl InputDrag {
    fn is_active(&self) -> bool {
        matches!(self.phase, DragPhase::Active { .. })
    }

    fn picked_at(&self) -> Option<Instant> {
        match self.phase {
            DragPhase::Pending => None,
            DragPhase::Active { picked_at } => Some(picked_at),
        }
    }
}

struct CloseConfirm {
    focus: bool,
    btn_id: Option<egui::Id>,
}

/// Open state of the expandable Performance Notices drawer: freezes the notice list while
/// open so cards never pop in/out or jump vertically under D-pad/pointer navigation.
struct PerfNoticesDrawer {
    pinned: Vec<PerfIssue>,
    applied: Vec<IssueKind>,
}

struct DropRipple {
    pane: usize,
    center: Pos2,
    color: Color32,
    started_at: Instant,
}

struct SnapBack {
    device: StageDevice,
    from: Pos2,
    to: Pos2,
    started_at: Instant,
}

pub mod backend;
mod chrome;
pub mod desktop;
mod geometry;
#[cfg(windows)]
pub use geometry::vk_to_key;
mod idle;
mod input_widgets;
mod inputs;
mod inputs_stage;
mod perf;
mod perf_stage;
mod platform;
mod players;
mod players_rows;
#[cfg(test)]
mod tests;
mod tick;
pub mod types;

pub use chrome::{paint_stage_bezel, paint_stage_placeholder_card, paint_stage_status_pill};
pub use geometry::map_slot_to_stage;
pub use geometry::{compute_stage_rect, compute_stage_rect_for_aspect};
pub use types::{
    LibraryPanelOutcome, PaneVisualState, ShellAction, ShellChromeView, ShellInputView,
    ShellInviteRow, ShellMode, ShellPerfView, ShellPlayerRow, ShellPlayersView, ShellSessionView,
    ShellTab, SnackTone, SwitchGameRequest, resolve_glyph_style,
};

use inputs::{owner_of_device, step_target_pane};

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

/// Interactive Unified Zoom-Out Shell state driving Layer 2 GPU rendering + zoom animation
/// + the full embedded PeerParty `App` (Library, Play Together, Settings).
///
/// Pointer cursor, visibility, and hardware-cursor tracking for the shell.
struct PointerState {
    cursor: Pos2,
    visible: bool,
    down: bool,
    hw_cursor: bool,
    mon_origin: (i32, i32),
    last_cursor_icon: egui::CursorIcon,
    mouse_logged: bool,
    /// Anchor pointer position used to ignore synthetic startup `Input::Pos` and
    /// sub-threshold jitter while `input.last_nav_was_pad` is active.
    pad_pointer_anchor: Option<Pos2>,
}

/// Keyboard modifier tracking, controller navigation repeat, and focus haptics.
#[expect(
    clippy::struct_excessive_bools,
    reason = "orthogonal modifier/edge latches for shell input"
)]
struct InputState {
    shift_down: bool,
    ctrl_down: bool,
    alt_down: bool,
    /// True when `shift_down` / `ctrl_down` was seeded from OS `GetAsyncKeyState` on open
    /// (pre-capture, e.g. `Shift+Tab`), so it can self-heal if the release happened before
    /// the low-level keyboard hook took over.
    shift_from_os: bool,
    ctrl_from_os: bool,
    tab_armed: bool,
    esc_prev: peerparty_launcher_ui_kit::shared::EdgeLatch,
    pad_prev: u32,
    pad_repeat: peerparty_launcher_ui_kit::shared::RepeatTimer,
    pad_scroll_y: f32,
    osk_last_at: Option<Instant>,
    last_nav_was_pad: bool,
    nav_haptic_armed: bool,
    nav_prev_focus: Option<egui::Id>,
}

/// Interactive drag-and-drop and controller-assignment state for the Inputs tab.
struct InputsTabState {
    selected_device: Option<StageDevice>,
    pad_target_pane: Option<usize>,
    focused_device: Option<StageDevice>,
    input_drag: Option<InputDrag>,
    drop_ripples: Vec<DropRipple>,
    snap_backs: Vec<SnapBack>,
    pane_rects: Vec<(usize, Rect)>,
    last_tick: Instant,
    any_active: bool,
}

/// Selection and drawer state for the Performance tab.
struct PerfTabState {
    sparkline_focused: bool,
    /// Player pane currently selected/expanded on the Performance tab (clicked in Live View or panel).
    selected_pane: Option<usize>,
    /// True to plot Frametime (ms) instead of FPS in the Performance panel's per-player sparklines.
    graph_frametime: bool,
    /// Open Performance Notices drawer state (frozen notice list + applied fixes).
    notices: Option<PerfNoticesDrawer>,
}

/// Selection, confirmation, and active-copy tracking for the Players tab.
struct PlayersTabState {
    expanded_peer: Option<String>,
    block_armed: Option<(String, Instant)>,
    blocked_undo: Option<(usize, String, String, Instant)>,
    active_copy: usize,
    active_copy_synced: bool,
}

/// Frame-level dirty tracking and cached last-rendered snapshots for the shell compositor.
struct RenderCache {
    dirty: bool,
    /// True while egui requests immediate/short-delay repaints (e.g. smooth wheel scroll or
    /// hover tweens), keeping host tick pacing at 8ms (~125 Hz) until the motion settles.
    egui_fast_anim: bool,
    has_rendered_frame: bool,
    last_tab: ShellTab,
    last_stage_px: Option<[f32; 4]>,
    last_screen_px: (u32, u32),
    last_ppp_bits: u32,
    last_pad: StudioPad,
    last_view: Option<ShellSessionView>,
    last_studio_info: Option<StudioInfo>,
    last_perf: Option<PerfSnapshot>,
    last_view_gen: Option<u64>,
    last_perf_gen: Option<u64>,
    last_accept_input: bool,
    #[cfg(unix)]
    overlay_rgba: Option<std::sync::Arc<peerparty_launcher_gfx::vkblit::OverlayPixels>>,
    #[cfg(unix)]
    overlay_dirty: bool,
}

/// `Send`-safe Idle-mode [`ShellUi`] without a session [`LayoutStudio`] (which owns
/// platform-specific preview window handles on Windows).
pub type IdleShellUi = ShellUi<()>;

pub struct ShellUi<S = LayoutStudio> {
    pub active: bool,
    pub tab: ShellTab,
    pub(crate) mode: ShellMode,
    phase: ShellPhase,
    pub stage_t: f32,
    /// Smoothed logical stage rect so switching between tabs glides the live game panes
    /// fluidly on the GPU instead of snapping in one frame.
    visual_stage: Option<Rect>,
    anim_at: Instant,
    animations: bool,
    haptics: bool,
    pub studio: S,
    /// Narrow backend boundary for OS/library/update/SteamOS operations.
    backend: Arc<dyn LauncherBackend>,
    /// Unified desktop/embedded state (`Owned` in Idle/CLI mode, `Shared` during in-process sessions).
    desktop: DesktopSlot,
    ctx: egui::Context,
    #[cfg_attr(windows, allow(dead_code))]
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
    close_hold: peerparty_launcher_ui_kit::shared::HoldConfirm,
    players_tab: PlayersTabState,
    pub last_frame: Instant,
    cache: RenderCache,
}

impl<S> Drop for ShellUi<S> {
    fn drop(&mut self) {
        if let DesktopSlot::Shared(slot) = &self.desktop
            && let Some(d) = slot
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref_mut()
        {
            d.detach_embedded();
        }
    }
}

impl Default for ShellUi {
    fn default() -> ShellUi {
        ShellUi::new(true)
    }
}

impl<S> ShellUi<S> {
    pub(crate) fn new_with_studio(studio: S, backend: Arc<dyn LauncherBackend>) -> ShellUi<S> {
        let now = Instant::now();
        ShellUi {
            active: false,
            tab: ShellTab::Players,
            mode: ShellMode::Session,
            phase: ShellPhase::Closed,
            stage_t: 0.0,
            visual_stage: None,
            anim_at: now,
            animations: true,
            haptics: true,
            studio,
            backend,
            desktop: DesktopSlot::Empty,
            ctx: egui::Context::default(),
            render: render::Renderer::transparent(),
            fonts: false,
            ppp: 1.0,
            pointer: PointerState {
                cursor: pos2(400.0, 300.0),
                visible: true,
                down: false,
                hw_cursor: false,
                mon_origin: (0, 0),
                last_cursor_icon: egui::CursorIcon::Default,
                mouse_logged: false,
                pad_pointer_anchor: None,
            },
            input: InputState {
                shift_down: false,
                ctrl_down: false,
                alt_down: false,
                shift_from_os: false,
                ctrl_from_os: false,
                tab_armed: true,
                esc_prev: peerparty_launcher_ui_kit::shared::EdgeLatch::new(false),
                pad_prev: 0,
                pad_repeat: peerparty_launcher_ui_kit::shared::RepeatTimer::default(),
                pad_scroll_y: 0.0,
                osk_last_at: None,
                last_nav_was_pad: false,
                nav_haptic_armed: false,
                nav_prev_focus: None,
            },
            on_steamos: peerparty_launcher_rt::steamos::is_steamos(),
            focus_panel: false,
            tab_anim_at: None,
            tab_slide_dir: 0.0,
            toast: None,
            next_wakeup: None,
            perf_tab: PerfTabState {
                sparkline_focused: false,
                selected_pane: None,
                graph_frametime: false,
                notices: None,
            },
            gamebar_tip: false,
            inputs_tab: InputsTabState {
                selected_device: None,
                pad_target_pane: None,
                focused_device: None,
                input_drag: None,
                drop_ripples: Vec::new(),
                snap_backs: Vec::new(),
                pane_rects: Vec::new(),
                last_tick: now,
                any_active: false,
            },
            confirm_close: None,
            close_hold: peerparty_launcher_ui_kit::shared::HoldConfirm::default(),
            players_tab: PlayersTabState {
                expanded_peer: None,
                block_armed: None,
                blocked_undo: None,
                active_copy: 0,
                active_copy_synced: false,
            },
            last_frame: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            cache: RenderCache {
                dirty: false,
                egui_fast_anim: false,
                has_rendered_frame: false,
                last_tab: ShellTab::Players,
                last_stage_px: None,
                last_screen_px: (0, 0),
                last_ppp_bits: 0,
                last_pad: StudioPad::default(),
                last_view: None,
                last_studio_info: None,
                last_perf: None,
                last_view_gen: None,
                last_perf_gen: None,
                last_accept_input: true,
                #[cfg(unix)]
                overlay_rgba: None,
                #[cfg(unix)]
                overlay_dirty: false,
            },
        }
    }

    fn ensure_fonts(&mut self) {
        if self.fonts {
            return;
        }
        self.backend.install_image_loaders(&self.ctx);
        theme::install_fonts(&self.ctx);
        theme::apply(&self.ctx);
        self.fonts = true;
    }

    pub(crate) fn with_desktop_ref<R>(&self, f: impl FnOnce(&DesktopState) -> R) -> Option<R> {
        self.desktop.with_ref(f)
    }

    pub(crate) fn with_desktop_mut<R>(
        &mut self,
        f: impl FnOnce(&mut DesktopState) -> R,
    ) -> Option<R> {
        self.desktop.with_mut(f)
    }

    pub(crate) fn ensure_desktop_with<R>(&mut self, f: impl FnOnce(&mut DesktopState) -> R) -> R {
        self.ensure_fonts();
        self.desktop.ensure_with(&self.ctx, &self.backend, f)
    }

    fn clear_inputs_interaction(&mut self) {
        self.inputs_tab.selected_device = None;
        self.inputs_tab.pad_target_pane = None;
        self.inputs_tab.focused_device = None;
        self.inputs_tab.input_drag = None;
        self.inputs_tab.drop_ripples.clear();
        self.inputs_tab.snap_backs.clear();
        self.inputs_tab.pane_rects.clear();
        self.inputs_tab.any_active = false;
    }

    fn close_perf_notices(&mut self) {
        self.perf_tab.notices = None;
    }

    /// Switches the active top-level tab with directional cross-fade/slide choreography and
    /// optional panel-first focus (used for gamepad navigation).
    pub fn switch_tab(&mut self, next: ShellTab, focus_panel: bool) {
        if self.mode == ShellMode::Idle && next.is_session_only() {
            return;
        }
        if self.tab == next {
            return;
        }
        let tabs = ShellTab::tabs_for(self.mode);
        let old_idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
        let new_idx = tabs.iter().position(|&t| t == next).unwrap_or(0);
        self.tab_slide_dir = if new_idx >= old_idx { 1.0 } else { -1.0 };
        self.tab_anim_at = Some(Instant::now());
        self.tab = next;
        self.clear_inputs_interaction();
        self.close_perf_notices();
        self.confirm_close = None;
        self.players_tab.expanded_peer = None;
        self.players_tab.block_armed = None;
        self.ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        peerparty_launcher_ui_kit::nav::reset(&self.ctx);
        if focus_panel {
            self.arm_panel_focus();
        } else {
            self.focus_panel = false;
        }
        self.cache.dirty = true;
    }

    /// Arms panel-first focus on the next frame so gamepad navigation lands directly on the
    /// first interactive control inside the active side panel rather than the top bar.
    fn arm_panel_focus(&mut self) {
        if matches!(self.tab, ShellTab::Library | ShellTab::Settings) {
            self.ensure_desktop_with(|d| d.request_embedded_focus());
            self.focus_panel = false;
        } else {
            self.focus_panel = self.tab != ShellTab::Layout;
        }
    }
}

impl ShellUi {
    pub fn new(_has_library: bool) -> ShellUi {
        Self::new_with_studio(LayoutStudio::new(), Arc::new(NoopLauncherBackend))
    }

    pub fn new_with_backend(backend: Arc<dyn LauncherBackend>) -> ShellUi {
        Self::new_with_studio(LayoutStudio::new(), backend)
    }

    /// Attaches a live [`DesktopSlot`] handed in from the desktop GPU shell.
    pub fn set_desktop_slot(&mut self, mut slot: DesktopSlot) {
        self.ensure_fonts();
        let ctx = self.ctx.clone();
        slot.with_mut(|d| d.attach_embedded(ctx, true));
        self.desktop = slot;
        self.cache.has_rendered_frame = false;
    }

    /// Detaches the active [`DesktopSlot`] when the session ends so the desktop shell
    /// resumes with the exact same library, settings, and selection.
    pub fn detach_desktop(&mut self) {
        self.desktop.with_mut(|d| d.detach_embedded());
        self.desktop = DesktopSlot::Empty;
    }

    /// Keeps embedded [`DesktopState`] preferences synchronized when `SessionHost` updates `Prefs`.
    pub fn sync_prefs(&mut self, prefs: &Prefs) {
        self.animations = prefs.effects;
        self.haptics = prefs.haptics;
        self.with_desktop_mut(|d| d.sync_prefs_from_host(prefs));
        self.cache.dirty = true;
    }

    pub(crate) fn emit_haptic(
        &self,
        haptic: peerparty_launcher_input::pad::Haptic,
        actions: &mut Vec<ShellAction>,
    ) {
        if self.haptics {
            actions.push(ShellAction::Haptic(haptic));
        }
    }

    /// True whenever the shell is open OR still animating back into fullscreen.
    pub fn is_visible(&self) -> bool {
        self.active || self.stage_t > 0.001
    }

    /// True while the embedded Library's Input Stage modal is open (needs live `InputHub` devices).
    pub fn input_stage_open(&self) -> bool {
        self.with_desktop_ref(|d| d.has_input_stage_open())
            .unwrap_or(false)
    }

    /// True while the embedded Library's Input Stage modal is open and allows right-stick scrolling.
    pub(crate) fn input_stage_allows_scroll(&self) -> bool {
        self.tab == ShellTab::Library
            && self
                .with_desktop_ref(|d| d.input_stage_allows_scroll())
                .unwrap_or(false)
    }

    /// Configures whether the OS hardware cursor is driving the shell pointer on Windows,
    /// and the virtual-desktop origin `(x, y)` of monitor 0 for `Input::Pos` conversion.
    pub fn set_hardware_cursor(&mut self, hw_cursor: bool, mon_origin: (i32, i32)) {
        self.pointer.hw_cursor = hw_cursor;
        self.pointer.mon_origin = mon_origin;
    }

    /// Whether the shell pointer should be shown (hidden while navigating by controller).
    pub fn pointer_visible(&self) -> bool {
        self.pointer.visible
    }

    /// Last egui cursor shape requested by the shell UI (mapped to native Win32 cursor).
    pub fn cursor_icon(&self) -> egui::CursorIcon {
        self.pointer.last_cursor_icon
    }

    /// True while the launch auto-zoom-in is still armed on the `Players` tab.
    pub fn is_auto_zoom_pending(&self) -> bool {
        self.phase.is_auto_zoom()
    }

    pub(crate) fn is_opening(&self) -> bool {
        self.phase.is_opening()
    }

    /// Smoothly reveals newly-populated live session controls (such as the Room & Settings
    /// stack below Local Players) over 160 ms after `open_launching()` takes over from the
    /// minimal launching bridge, avoiding an abrupt full-panel visual pop.
    pub(crate) fn launch_reveal_alpha(&self) -> f32 {
        if !self.animations {
            return 1.0;
        }
        const LAUNCH_REVEAL_SECS: f32 = 0.16;
        match self.phase.launch_started() {
            Some(at) => {
                let t = (at.elapsed().as_secs_f32() / LAUNCH_REVEAL_SECS).clamp(0.0, 1.0);
                1.0 - (1.0 - t).powi(3)
            }
            None => 1.0,
        }
    }

    /// Cancels any pending launch auto-zoom (e.g. when the user clicks Close Session).
    pub fn cancel_auto_zoom(&mut self) {
        self.phase.cancel_auto_zoom();
    }

    /// True while a smooth high-fps motion animation (zoom easing, stage glide, tab
    /// transition, input-stage ripple, or toast fade) is actively running. Excludes
    /// `AutoZoom` hold so waiting for games to launch doesn't spin the host at 125 Hz.
    pub fn is_fast_animating(&self) -> bool {
        let opening = self.phase.is_opening();
        (opening && self.stage_t < 0.999)
            || (!opening && self.stage_t > 0.001)
            || self.phase.is_gliding()
            || (opening && self.cache.egui_fast_anim)
            || (self.animations
                && opening
                && self
                    .phase
                    .launch_started()
                    .is_some_and(|t| t.elapsed() < Duration::from_millis(180)))
            || (self.animations
                && opening
                && self.tab_anim_at.is_some_and(|t| {
                    t.elapsed() < Duration::from_secs_f32(TAB_TRANSITION_SECS + 0.015)
                }))
            || (opening
                && self.tab == ShellTab::Inputs
                && (self
                    .inputs_tab
                    .input_drag
                    .as_ref()
                    .is_some_and(InputDrag::is_active)
                    || (self.animations
                        && (self.inputs_tab.pad_target_pane.is_some()
                            || self.inputs_tab.selected_device.is_some()
                            || self.inputs_tab.any_active
                            || !self.inputs_tab.drop_ripples.is_empty()
                            || !self.inputs_tab.snap_backs.is_empty()))))
            || (self.animations
                && opening
                && self.toast.as_ref().is_some_and(|t| {
                    let age = t.at.elapsed().as_secs_f32();
                    if age < TOAST_IN_SECS + 0.015 {
                        return true;
                    }
                    t.duration.is_some_and(|d| {
                        let show = d.as_secs_f32();
                        (show - TOAST_OUT_SECS - 0.015..show + 0.015).contains(&age)
                    })
                }))
    }

    /// True while any animation or pending launch auto-zoom is active.
    pub fn is_animating(&self) -> bool {
        self.is_fast_animating() || self.phase.is_auto_zoom()
    }

    /// Next scheduled wakeup (e.g. a toast hold expiry, Players timer, or Layout Studio settle
    /// timer) so long-delay wakeups never stall when the host sleeps between idle shell frames.
    pub fn next_wakeup(&self) -> Option<Instant> {
        let mut due = self.next_wakeup;
        let mut fold = |t: Option<Instant>| {
            if let Some(at) = t {
                due = Some(due.map_or(at, |d| d.min(at)));
            }
        };
        if self.tab == ShellTab::Layout {
            fold(self.studio.notice_due());
        }
        if self.phase.is_opening() && self.tab == ShellTab::Players {
            fold(
                self.players_tab
                    .block_armed
                    .as_ref()
                    .map(|(_, at)| *at + Duration::from_secs(5)),
            );
            fold(
                self.players_tab
                    .blocked_undo
                    .as_ref()
                    .map(|(_, _, _, at)| *at + Duration::from_secs(30)),
            );
        }
        due
    }

    /// True when the shell has pending animations, egui tweens, or held directional repeat.
    pub fn is_dirty(&self) -> bool {
        self.cache.dirty
    }

    /// Last stage rect (physical pixels `[x, y, w, h]`) produced by the shell compositor.
    pub fn last_stage_px(&self) -> Option<[f32; 4]> {
        self.cache.last_stage_px
    }

    pub fn show_toast(&mut self, text: impl Into<String>, color: Color32) {
        self.show_toast_with_icon(text, color, peerparty_launcher_ui_kit::icons::Icon::Check);
    }

    pub fn show_toast_with_icon(
        &mut self,
        text: impl Into<String>,
        color: Color32,
        icon: peerparty_launcher_ui_kit::icons::Icon,
    ) {
        self.toast = Some(ShellToast {
            text: text.into(),
            color,
            icon,
            at: Instant::now(),
            duration: Some(Duration::from_secs_f32(TOAST_SHOW_SECS)),
            dismissible: false,
        });
        self.cache.dirty = true;
    }

    /// Invokes Steam's OSK when explicitly pressing `A` on a focused text field inside `ShellUi`.
    /// Returns `true` when OSK mode is active so callers can suppress `Key::Enter` unfocus.
    fn trigger_osk_now(&mut self) -> bool {
        self.trigger_osk(self.input.last_nav_was_pad)
    }

    fn spawn_drop_ripple(&mut self, pane: usize, center: Option<Pos2>) {
        if !self.animations {
            return;
        }
        let c = center
            .or_else(|| {
                self.inputs_tab
                    .pane_rects
                    .iter()
                    .find(|(i, _)| *i == pane)
                    .map(|(_, r)| r.center())
            })
            .unwrap_or(self.pointer.cursor);
        let color = PLAYER_COLORS[pane % PLAYER_COLORS.len()];
        self.inputs_tab.drop_ripples.push(DropRipple {
            pane,
            center: c,
            color,
            started_at: Instant::now(),
        });
        self.cache.dirty = true;
    }

    fn commit_target_pane_assign(
        &mut self,
        target: usize,
        view: &ShellSessionView,
        actions: &mut Vec<ShellAction>,
    ) {
        if let Some(dev) = self.inputs_tab.selected_device.take() {
            let (_, label) = dev.name_entry();
            let prev_owner = owner_of_device(&view.input.profiles, &dev).map(|(p, _)| p);
            actions.push(ShellAction::AssignInputDevice {
                target,
                device: dev,
            });
            self.spawn_drop_ripple(target, None);
            let msg = if prev_owner.is_some_and(|p| p != target) {
                t!("shell.inputs_toast_moved", dev = label, n = target + 1)
            } else {
                t!("shell.inputs_toast_assigned", dev = label, n = target + 1)
            };
            self.show_toast(msg, PLAYER_COLORS[target % PLAYER_COLORS.len()]);
        }
        self.inputs_tab.pad_target_pane = None;
        self.arm_panel_focus();
        self.cache.dirty = true;
    }

    fn handle_esc_dismiss(
        &mut self,
        esc_handled: &mut bool,
        modal_open: bool,
        popup_open: bool,
        wants_kb: bool,
        push_release: bool,
        events: &mut Vec<egui::Event>,
        close_reason: &mut Option<&'static str>,
    ) {
        if *esc_handled {
            return;
        }
        *esc_handled = true;
        if modal_open {
            self.with_desktop_mut(|d| d.dismiss_embedded_modal());
        } else if popup_open {
            events.push(egui::Event::Key {
                key: Key::Escape,
                physical_key: Some(Key::Escape),
                pressed: true,
                repeat: false,
                modifiers: Modifiers::NONE,
            });
            if push_release {
                events.push(egui::Event::Key {
                    key: Key::Escape,
                    physical_key: Some(Key::Escape),
                    pressed: false,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
            }
        } else if wants_kb {
            if let Some(id) = self.ctx.memory(|m| m.focused()) {
                self.ctx.memory_mut(|m| m.surrender_focus(id));
            }
        } else if self.inputs_tab.input_drag.take().is_some() {
            self.cache.dirty = true;
        } else if self.inputs_tab.pad_target_pane.is_some()
            || self.inputs_tab.selected_device.is_some()
        {
            self.inputs_tab.pad_target_pane = None;
            self.inputs_tab.selected_device = None;
            self.arm_panel_focus();
            self.cache.dirty = true;
        } else if self.confirm_close.take().is_some() {
            self.cache.dirty = true;
        } else if self.tab == ShellTab::Performance && self.perf_tab.notices.is_some() {
            self.close_perf_notices();
            self.arm_panel_focus();
            self.cache.dirty = true;
        } else if self.players_tab.block_armed.take().is_some()
            || self.players_tab.expanded_peer.take().is_some()
        {
            self.cache.dirty = true;
        } else if self.has_error_toast() {
            self.dismiss_toast();
        } else {
            *close_reason = Some("Esc");
        }
    }

    fn handle_inputs_targeting_key(
        &mut self,
        vk: u32,
        view: &ShellSessionView,
        actions: &mut Vec<ShellAction>,
    ) -> bool {
        if self.tab != ShellTab::Inputs
            || self.inputs_tab.pad_target_pane.is_none()
            || self.inputs_tab.selected_device.is_none()
        {
            return false;
        }
        let total_players = view
            .session
            .total_players
            .max(view.session.player_count)
            .max(1);
        let mut cur_pane = self
            .inputs_tab
            .pad_target_pane
            .unwrap_or(0)
            .min(total_players - 1);
        if !self.inputs_tab.pane_rects.is_empty()
            && !self
                .inputs_tab
                .pane_rects
                .iter()
                .any(|(i, _)| *i == cur_pane)
        {
            cur_pane = self.inputs_tab.pane_rects[0].0;
            self.inputs_tab.pad_target_pane = Some(cur_pane);
        }
        let dir = match vk {
            0x25 => Some(peerparty_launcher_input::pad::LEFT),
            0x26 => Some(peerparty_launcher_input::pad::UP),
            0x27 => Some(peerparty_launcher_input::pad::RIGHT),
            0x28 => Some(peerparty_launcher_input::pad::DOWN),
            _ => None,
        };
        if let Some(d) = dir {
            widgets::set_nav_mode(true);
            let next = step_target_pane(cur_pane, d, &self.inputs_tab.pane_rects, total_players);
            self.inputs_tab.pad_target_pane = Some(next);
            self.cache.dirty = true;
            return true;
        }
        if vk == 0x0D || vk == 0x20 {
            self.commit_target_pane_assign(cur_pane, view, actions);
            return true;
        }
        if vk == 0x2E || vk == 0x08 {
            self.commit_target_pane_unassign(view, actions);
            return true;
        }
        false
    }

    fn commit_target_pane_unassign(
        &mut self,
        view: &ShellSessionView,
        actions: &mut Vec<ShellAction>,
    ) {
        if let Some(dev) = self.inputs_tab.selected_device.clone()
            && let Some((owner, _)) = owner_of_device(&view.input.profiles, &dev)
        {
            let (_, label) = dev.name_entry();
            actions.push(ShellAction::UnassignInputDevice {
                target: owner,
                device: dev,
            });
            self.show_toast(
                t!("shell.inputs_toast_unassigned", dev = label, n = owner + 1),
                ACCENT_HI,
            );
            self.inputs_tab.selected_device = None;
            self.inputs_tab.pad_target_pane = None;
            self.arm_panel_focus();
            self.cache.dirty = true;
        }
    }

    /// Opens the unified shell immediately in framed `Players` launch mode (`stage_t = 1.0`,
    /// zero jump from the desktop launching bridge) and arms automatic zoom-in once the
    /// live game panes start rendering.
    pub fn open_launching(
        &mut self,
        slots: Vec<PaneSlot>,
        sync: StudioSync,
        animations: bool,
        screen_px: (u32, u32),
        dpi_scale: f32,
        overlay_scale: f32,
        cursor_rel_px: Option<(i32, i32)>,
        initial_pad: u32,
        show_pointer: bool,
    ) {
        self.open(
            ShellTab::Players,
            slots,
            sync,
            animations,
            screen_px,
            dpi_scale,
            overlay_scale,
            cursor_rel_px,
            initial_pad,
            show_pointer,
        );
        self.stage_t = 1.0;
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let screen = vec2(w as f32 / self.ppp, h as f32 / self.ppp);
        self.visual_stage = Some(compute_stage_rect(screen, ShellTab::Players, 1.0));
        self.phase = ShellPhase::AutoZoom {
            gliding: false,
            launch_started: Instant::now(),
            ready_since: None,
        };
    }

    /// Forces the next `tick()` to redraw even if inputs/view state have not changed
    /// (used by offscreen warm-up passes and the final atomic underlay -> overlay swap).
    pub fn mark_dirty(&mut self) {
        self.cache.dirty = true;
        #[cfg(unix)]
        {
            self.cache.overlay_dirty = true;
        }
    }

    /// Opens the unified shell on `tab` and starts the zoom-out animation.
    pub fn open(
        &mut self,
        tab: ShellTab,
        slots: Vec<PaneSlot>,
        sync: StudioSync,
        animations: bool,
        screen_px: (u32, u32),
        dpi_scale: f32,
        overlay_scale: f32,
        cursor_rel_px: Option<(i32, i32)>,
        initial_pad: u32,
        show_pointer: bool,
    ) {
        self.mode = ShellMode::Session;
        self.tab = tab;
        self.active = true;
        self.phase = ShellPhase::Open {
            gliding: false,
            launch_started: None,
        };
        self.animations = animations;
        self.visual_stage = None;
        self.anim_at = Instant::now();
        if !animations {
            self.stage_t = 1.0;
        }
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let dpi = if dpi_scale.is_finite() {
            dpi_scale.clamp(0.75, 3.0)
        } else {
            1.0
        };
        let ov_scale = if overlay_scale.is_finite() {
            overlay_scale.clamp(0.75, 1.5)
        } else {
            1.0
        };
        let ppp = (dpi * ov_scale).clamp(0.75, 3.0);
        self.ppp = ppp;
        let screen = vec2(w as f32 / ppp, h as f32 / ppp);
        self.pointer.cursor = match cursor_rel_px {
            Some((cx, cy)) if cx >= 0 && cy >= 0 && (cx as u32) < w && (cy as u32) < h => pos2(
                (cx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0)),
                (cy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0)),
            ),
            _ => pos2(screen.x * 0.5, screen.y * 0.5),
        };
        let start_pad = !show_pointer || self.on_steamos;
        self.pointer.visible = !start_pad;
        self.pointer.down = false;
        self.sync_modifiers();
        self.input.pad_prev = initial_pad;
        self.input.pad_repeat.reset();
        self.tab_anim_at = None;
        self.tab_slide_dir = 0.0;
        self.toast = None;
        self.next_wakeup = None;
        self.perf_tab.sparkline_focused = false;
        self.input.last_nav_was_pad = start_pad;
        self.pointer.pad_pointer_anchor = None;
        if start_pad {
            widgets::set_nav_mode(true);
            self.arm_panel_focus();
        } else {
            self.focus_panel = false;
        }
        self.pointer.mouse_logged = false;
        self.confirm_close = None;
        self.players_tab.active_copy_synced = false;
        self.clear_inputs_interaction();
        self.input.esc_prev.set(input::global_esc_down());
        let dummy = peerparty_launcher_display::desktop::Rect {
            left: 0,
            top: 0,
            right: w as i32,
            bottom: h as i32,
        };
        let init_pad = StudioPad {
            connected: start_pad || initial_pad != 0,
            buttons: initial_pad,
            ..StudioPad::default()
        };
        self.studio
            .open(slots, 0, sync, dummy, overlay_scale, init_pad);
        if start_pad {
            self.studio.set_using_pad(true);
        }
        self.cache.has_rendered_frame = false;
        self.cache.last_stage_px = None;
        self.cache.dirty = true;
    }

    /// Syncs held controller buttons while Game Bar or a popup temporarily owns input so
    /// buttons pressed there never fire on the shell once focus returns.
    pub fn sync_pad_held(&mut self, buttons: u32) {
        self.input.pad_prev = buttons;
        self.input.pad_repeat.reset();
        self.input.esc_prev.set(input::global_esc_down());
        self.pointer.down = false;
        self.sync_modifiers();
        self.cache.dirty = true;
    }

    /// Re-syncs tracked modifier/Tab states from OS key state (when global key polling is
    /// allowed) or resets them to unpressed (when monitor-scoped capture is active, so keys
    /// held on another monitor never leak into the shell).
    pub fn sync_modifiers(&mut self) {
        if input::allow_global_key_poll() {
            self.input.shift_down = peerparty_launcher_display::desktop::key_down(0x10);
            self.input.ctrl_down = peerparty_launcher_display::desktop::key_down(0x11);
            self.input.shift_from_os = self.input.shift_down;
            self.input.ctrl_from_os = self.input.ctrl_down;
            self.input.alt_down =
                input::alt_down() || peerparty_launcher_display::desktop::key_down(0x12);
            self.input.tab_armed = !peerparty_launcher_display::desktop::key_down(0x09);
        } else {
            self.input.shift_down = false;
            self.input.ctrl_down = false;
            self.input.shift_from_os = false;
            self.input.ctrl_from_os = false;
            self.input.alt_down = false;
            self.input.tab_armed = true;
        }
    }

    /// Re-syncs the shell's software cursor to the real OS cursor position (relative to
    /// monitor 0 in physical pixels) when foreground returns after a popup closes.
    pub fn sync_cursor_rel(&mut self, screen_px: (u32, u32), cursor_rel_px: Option<(i32, i32)>) {
        let Some((cx, cy)) = cursor_rel_px else {
            return;
        };
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        if cx < 0 || cy < 0 || (cx as u32) >= w || (cy as u32) >= h {
            return;
        }
        let ppp = self.ppp.max(0.75);
        let screen = vec2(w as f32 / ppp, h as f32 / ppp);
        self.pointer.cursor = pos2(
            (cx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0)),
            (cy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0)),
        );
        if self.input.last_nav_was_pad {
            self.pointer.pad_pointer_anchor = Some(self.pointer.cursor);
        }
        self.cache.dirty = true;
    }

    /// Shows a helpful dismissible tip when Xbox Game Bar popped up on the same Guide press.
    pub fn show_gamebar_tip(&mut self) {
        self.gamebar_tip = true;
        self.cache.dirty = true;
    }

    /// Begins zooming back into fullscreen; returns any pending Layout Studio save actions.
    pub fn begin_close(&mut self, info: &StudioInfo) -> Vec<ShellAction> {
        let mut out: Vec<ShellAction> = self
            .studio
            .save_actions(info)
            .into_iter()
            .map(ShellAction::Studio)
            .collect();
        self.phase = ShellPhase::Closing {
            from: self.visual_stage,
        };
        self.confirm_close = None;
        self.players_tab.expanded_peer = None;
        self.players_tab.block_armed = None;
        self.clear_inputs_interaction();
        self.close_perf_notices();
        self.focus_panel = false;
        self.input.pad_repeat.reset();
        self.input.pad_scroll_y = 0.0;
        let pad_mode = self.input.last_nav_was_pad;
        self.with_desktop_mut(|d| {
            d.set_embedded_pad_mode(pad_mode);
            d.set_embedded_pad_scroll(0.0);
        });
        self.anim_at = Instant::now();
        if !self.animations {
            self.stage_t = 0.0;
            self.visual_stage = None;
            self.phase = ShellPhase::Closed;
            self.active = false;
            self.studio.close();
        }
        self.cache.dirty = true;
        out.push(ShellAction::Resume);
        out
    }

    /// Immediately shuts down the shell without animation (e.g. session ending).
    pub fn close_now(&mut self) {
        self.active = false;
        self.phase = ShellPhase::Closed;
        self.stage_t = 0.0;
        self.visual_stage = None;
        self.confirm_close = None;
        self.players_tab.expanded_peer = None;
        self.players_tab.block_armed = None;
        self.players_tab.blocked_undo = None;
        self.clear_inputs_interaction();
        self.close_perf_notices();
        self.focus_panel = false;
        self.toast = None;
        self.next_wakeup = None;
        self.perf_tab.sparkline_focused = false;
        let last_pad_mode = self.input.last_nav_was_pad;
        self.input.last_nav_was_pad = false;
        self.pointer.pad_pointer_anchor = None;
        self.input.shift_from_os = false;
        self.input.ctrl_from_os = false;
        self.cache.egui_fast_anim = false;
        self.cache.has_rendered_frame = false;
        self.cache.last_stage_px = None;
        self.input.pad_repeat.reset();
        self.input.pad_scroll_y = 0.0;
        self.with_desktop_mut(|d| {
            d.set_embedded_pad_mode(last_pad_mode);
            d.set_embedded_pad_scroll(0.0);
        });
        self.studio.close();
    }

    /// Evicts cached images/textures and runs one empty egui pass so `textures_delta.free`
    /// is returned to flush GPU VRAM and CPU mirror RAM in `D3d11Egui` / `EguiTextureCache`.
    pub fn drain_eviction_delta(&mut self) -> Option<egui::TexturesDelta> {
        self.forget_cached_images();
        if !self.fonts {
            return None;
        }
        let out = self.ctx.run_ui(egui::RawInput::default(), |_| {});
        (!out.textures_delta.is_empty()).then_some(out.textures_delta)
    }

    /// Evicts any cached images/textures inside this shell's `egui::Context` so RAM/VRAM
    /// returns to zero the instant gameplay resumes or the user leaves Library.
    pub fn forget_cached_images(&mut self) {
        self.ctx.forget_all_images();
        self.with_desktop_mut(|d| d.clear_cached_textures());
    }

    /// Advances the zoom animation clock and smooth tab-to-tab stage glide, returning
    /// `(stage_rect_pt, stage_rect_px)` for `CompositorWindow::set_stage_transform`,
    /// or `None` once fully zoomed back in.
    fn advance_stage(
        &mut self,
        screen_px: (u32, u32),
        stage_screen_px: (u32, u32),
        ppp: f32,
    ) -> Option<(Rect, [f32; 4])> {
        let now = Instant::now();
        let dt_s = now
            .saturating_duration_since(self.anim_at)
            .as_secs_f32()
            .min(0.1);
        let dt_ms = dt_s * 1000.0;
        self.anim_at = now;
        if self.phase.is_opening() {
            if self.animations {
                self.stage_t = (self.stage_t + dt_ms / ZOOM_OUT_MS).min(1.0);
            } else {
                self.stage_t = 1.0;
            }
        } else {
            if self.animations {
                self.stage_t = (self.stage_t - dt_ms / ZOOM_IN_MS).max(0.0);
            } else {
                self.stage_t = 0.0;
            }
            if self.stage_t <= 0.001 {
                self.stage_t = 0.0;
                self.visual_stage = None;
                self.phase = ShellPhase::Closed;
                self.active = false;
                self.studio.close();
                return None;
            }
        }
        let screen_pt = vec2(
            screen_px.0.max(1) as f32 / ppp,
            screen_px.1.max(1) as f32 / ppp,
        );
        let stage_aspect = if stage_screen_px.0 > 0 && stage_screen_px.1 > 0 {
            stage_screen_px.0 as f32 / stage_screen_px.1 as f32
        } else {
            screen_pt.x / screen_pt.y.max(1.0)
        };
        let full = Rect::from_min_size(Pos2::ZERO, screen_pt);
        let r = if !self.phase.is_opening() {
            // Interpolate directly from the captured `Closing { from }` stage rect to fullscreen
            // so closing mid-glide or from the Library tab never snaps or expands from 1x1.
            let close_from = match self.phase {
                ShellPhase::Closing { from } => from,
                _ => None,
            };
            let from = close_from.unwrap_or_else(|| {
                compute_stage_rect_for_aspect(screen_pt, stage_aspect, ShellTab::Players, 1.0)
            });
            let ease = 1.0 - (1.0 - self.stage_t.clamp(0.0, 1.0)).powi(3);
            let lerp = |a: f32, b: f32| a + (b - a) * ease;
            Rect::from_min_max(
                pos2(lerp(full.left(), from.left()), lerp(full.top(), from.top())),
                pos2(
                    lerp(full.right(), from.right()),
                    lerp(full.bottom(), from.bottom()),
                ),
            )
        } else {
            let target =
                compute_stage_rect_for_aspect(screen_pt, stage_aspect, self.tab, self.stage_t);
            if self.animations && self.stage_t >= 0.999 && self.tab != ShellTab::Library {
                if let Some(cur) = self.visual_stage {
                    let alpha = 1.0 - (-dt_s * 18.0).exp();
                    let lerp = |a: f32, b: f32| a + (b - a) * alpha;
                    let next = Rect::from_min_max(
                        pos2(
                            lerp(cur.left(), target.left()),
                            lerp(cur.top(), target.top()),
                        ),
                        pos2(
                            lerp(cur.right(), target.right()),
                            lerp(cur.bottom(), target.bottom()),
                        ),
                    );
                    let delta = (next.left() - target.left())
                        .abs()
                        .max((next.top() - target.top()).abs())
                        .max((next.right() - target.right()).abs())
                        .max((next.bottom() - target.bottom()).abs());
                    if delta < 0.75 {
                        self.phase.set_gliding(false);
                        target
                    } else {
                        self.phase.set_gliding(true);
                        next
                    }
                } else {
                    self.phase.set_gliding(false);
                    target
                }
            } else {
                self.phase.set_gliding(false);
                target
            }
        };
        if self.phase.is_opening() && self.tab != ShellTab::Library {
            self.visual_stage = Some(r);
        }
        Some((
            r,
            [
                r.left() * ppp,
                r.top() * ppp,
                r.width() * ppp,
                r.height() * ppp,
            ],
        ))
    }

    /// Premultiplied RGBA8 snapshot built from the software fallback canvas (Linux Vulkan overlay).
    #[cfg(unix)]
    pub(crate) fn build_overlay_rgba(
        c: &peerparty_launcher_gfx::raster::Canvas,
    ) -> Option<std::sync::Arc<peerparty_launcher_gfx::vkblit::OverlayPixels>> {
        if c.w == 0 || c.h == 0 || c.px.len() != c.w * c.h {
            return None;
        }
        let mut rgba = vec![0u8; c.px.len() * 4];
        for (dst, &px) in rgba.as_chunks_mut::<4>().0.iter_mut().zip(&c.px) {
            // Canvas stores little-endian BGRA (0xAA_RR_GG_BB); swap R and B in one word op.
            let swizzled =
                (px & 0xFF00_FF00) | ((px & 0x00FF_0000) >> 16) | ((px & 0x0000_00FF) << 16);
            dst.copy_from_slice(&swizzled.to_le_bytes());
        }
        Some(std::sync::Arc::new(
            peerparty_launcher_gfx::vkblit::OverlayPixels {
                width: c.w as u32,
                height: c.h as u32,
                rgba,
            },
        ))
    }

    /// Returns the cached premultiplied RGBA8 overlay pixels only when the software canvas
    /// was redrawn or invalidated since the last call, avoiding per-tick CPU swizzling and
    /// full-screen Vulkan re-uploads while idle on Linux/SteamOS.
    #[cfg(unix)]
    pub fn take_overlay_pixels(
        &mut self,
    ) -> Option<std::sync::Arc<peerparty_launcher_gfx::vkblit::OverlayPixels>> {
        if !self.cache.overlay_dirty {
            return None;
        }
        self.cache.overlay_dirty = false;
        self.cache.overlay_rgba.clone()
    }

    fn current_modifiers(&self) -> Modifiers {
        let global = input::allow_global_key_poll();
        let ctrl =
            self.input.ctrl_down || (global && peerparty_launcher_display::desktop::key_down(0x11));
        let shift = self.input.shift_down
            || (global && peerparty_launcher_display::desktop::key_down(0x10));
        let alt = self.input.alt_down
            || (global
                && (input::alt_down() || peerparty_launcher_display::desktop::key_down(0x12)));
        Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd: false,
            command: ctrl,
        }
    }
}

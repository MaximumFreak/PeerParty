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

mod controls;
mod draw;
mod geometry;
mod pad_nav;
#[cfg(test)]
mod tests;

pub use geometry::{move_pane_to_monitor, slot_monitor};

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use peerparty_protocol::session::{LayoutPreset, NORM_SCALE, NormRect, PaneFit, PaneSlot};

use peerparty_launcher_display::desktop::{self, Rect as ScreenRect};
#[cfg(unix)]
use peerparty_launcher_display::unix::{input, window};
#[cfg(windows)]
use peerparty_launcher_display::window;
use peerparty_launcher_gfx::render;
#[cfg(windows)]
use peerparty_launcher_input::input;
use peerparty_launcher_input::pad;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::shared::{FRAME_GAP, scale_for};
use peerparty_launcher_ui_kit::theme;

const BAR_BG: Color32 = Color32::from_rgba_premultiplied(16, 18, 25, 232);
const PILL_BG: Color32 = Color32::from_rgba_premultiplied(16, 18, 25, 220);
const BTN_BG: Color32 = Color32::from_rgb(32, 36, 48);
const BTN_HOV: Color32 = Color32::from_rgb(46, 52, 68);
const BTN_ACTIVE: Color32 = Color32::from_rgb(52, 88, 172);
const BORDER: Color32 = Color32::from_rgba_premultiplied(255, 255, 255, 34);

/// Distinct accent colors per player slot (scales seamlessly to 16 players).
pub const PLAYER_COLORS: [Color32; 16] = [
    Color32::from_rgb(82, 146, 255),  // P1: blue
    Color32::from_rgb(52, 211, 153),  // P2: emerald
    Color32::from_rgb(251, 191, 36),  // P3: amber
    Color32::from_rgb(167, 139, 250), // P4: violet
    Color32::from_rgb(244, 114, 182), // P5: pink
    Color32::from_rgb(56, 189, 248),  // P6: sky
    Color32::from_rgb(251, 146, 60),  // P7: orange
    Color32::from_rgb(163, 230, 53),  // P8: lime
    Color32::from_rgb(248, 113, 113), // P9: rose
    Color32::from_rgb(45, 212, 191),  // P10: teal
    Color32::from_rgb(192, 132, 252), // P11: purple
    Color32::from_rgb(250, 204, 21),  // P12: yellow
    Color32::from_rgb(129, 140, 248), // P13: indigo
    Color32::from_rgb(74, 222, 128),  // P14: green
    Color32::from_rgb(251, 113, 133), // P15: coral
    Color32::from_rgb(34, 211, 238),  // P16: cyan
];

/// Accent RGBA bytes `[r, g, b, a]` for player `i`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn player_accent_rgba(i: usize) -> [u8; 4] {
    let c = PLAYER_COLORS[i % PLAYER_COLORS.len()];
    [c.r(), c.g(), c.b(), 255]
}

/// Magnetic snap stops in `0..=NORM_SCALE` (edges, quarters, thirds, half).
const SNAP_STOPS: [u16; 7] = [0, 2_500, 3_333, 5_000, 6_667, 7_500, NORM_SCALE];
/// Magnetic snap radius (1.8% of screen dimension).
const SNAP_RADIUS: u16 = 180;
/// Tolerance for considering two pane edges shared along a divider.
const SEAM_TOL: u16 = 80;
/// Controller resize step (5% of screen normally, 1% when holding LT for fine control).
const PAD_STEP_COARSE: i32 = 500;
const PAD_STEP_FINE: i32 = 100;

/// Per-player metadata shown in Layout Studio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerInfo {
    pub name: String,
    pub muted: bool,
    pub starting: bool,
    pub gone: bool,
    /// Compact summary of this player's live input profile (e.g. `"KB + Mouse"`, `"2 Pads"`).
    pub input_summary: String,
}

/// Compositor VSync pacing mode controlled live in Layout Studio.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StudioSync {
    /// Lock copies to the full display refresh (`Present(1, 0)`).
    #[default]
    Full,
    /// Lock copies to half the display refresh (`Present(2, 0)`).
    Half,
    /// Lock copies to a third of the display refresh (`Present(3, 0)`).
    Third,
    /// Compositor VSync pacing off.
    Off,
}

impl StudioSync {
    pub fn is_on(self) -> bool {
        !matches!(self, StudioSync::Off)
    }
}

/// Snapshot of session state passed into Layout Studio each frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StudioInfo {
    pub players: Vec<PlayerInfo>,
    pub screen: (u32, u32),
    /// Number of monitors available in this session (>= 1).
    pub monitor_count: usize,
    pub keyboard: Option<usize>,
    pub zoomed: Option<usize>,
    pub sync: StudioSync,
    /// Each copy's picture: its frames' size, once it has sent any.
    pub pictures: Vec<Option<(u32, u32)>>,
}

/// Combined controller state passed into Layout Studio each frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StudioPad {
    pub buttons: u32,
    pub lt: bool,
    pub rt: bool,
    pub rx: f32,
    pub ry: f32,
    pub style: pad::Style,
    pub connected: bool,
}

/// Actions emitted by Layout Studio back to `SessionHost`.
#[derive(Clone, Debug, PartialEq)]
pub enum StudioAction {
    /// Visual-only update during an active drag (no `HostMsg::Instance` spam).
    Preview(Vec<PaneSlot>),
    /// Commit layout to the game copies (`HostMsg::Instance` + window resize).
    Commit(Vec<PaneSlot>),
    /// Apply a built-in preset (updates layout and commits).
    Preset(LayoutPreset),
    /// Toggle WASAPI mute for copy `i`.
    ToggleMute(usize),
    /// Toggle full-window view ("Full Screen") for copy `i`.
    ToggleZoom(usize),
    /// Change compositor VSync pacing (`Full`, `Half`, `Third`, `Off`) live.
    SetSync(StudioSync),
    /// Persist custom slots for this game in `ui.json`.
    Save(Vec<PaneSlot>),
    /// Exit Layout Studio.
    Close,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
enum PadMode {
    /// Selecting panes and triggering quick actions on the selected pane / toolbar.
    #[default]
    Browse,
    /// Navigating the floating top toolbar (presets, monitors, fit pictures, snap, reset).
    Toolbar { index: usize },
    /// Resizing, moving, or swapping the selected pane with the controller.
    Adjust,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Axis {
    /// Vertical line (slides left/right, edits `x` / `w`).
    Vertical,
    /// Horizontal line (slides up/down, edits `y` / `h`).
    Horizontal,
}

/// A shared interior seam between two groups of adjacent panes.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SharedDivider {
    axis: Axis,
    /// Seam coordinate in `0..=NORM_SCALE`.
    pos: u16,
    /// Span along the perpendicular axis `(min, max)` in `0..=NORM_SCALE`.
    span: (u16, u16),
    /// Panes whose `right()` (or `bottom()`) sits on `pos`.
    neg: Vec<usize>,
    /// Panes whose `x` (or `y`) sits on `pos`.
    pos_panes: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Edges {
    left: bool,
    right: bool,
    top: bool,
    bottom: bool,
}

impl Edges {
    fn any(self) -> bool {
        self.left || self.right || self.top || self.bottom
    }
}

#[derive(Clone, Debug)]
enum DragMode {
    Divider {
        divider: SharedDivider,
        start_slots: Vec<PaneSlot>,
    },
    Resize {
        pane: usize,
        edges: Edges,
        start_rect: NormRect,
        anchor: Pos2,
        /// The picture's shape (width over height, in pixels) the pane keeps: a game
        /// that draws one shape whatever its pane's.
        aspect: Option<f32>,
    },
    Move {
        pane: usize,
        start_rect: NormRect,
        anchor: Pos2,
        swap_target: Option<usize>,
        /// The pane's rect before the drag (`start_rect` is its picture's, when it has
        /// black bars): what a swap gives the other player.
        pane_rect: NormRect,
        /// The pane's `keep_picture` flag before the drag, restored if the drag resolves
        /// into a swap rather than a trimmed move.
        orig_keep_picture: bool,
    },
}

/// Pointer and keyboard edge-detection state for Layout Studio.
#[derive(Default)]
struct StudioKbmState {
    pointer_down: bool,
    alt_down: bool,
    esc_prev: bool,
}

/// Controller navigation, edge detection, and prompt state for Layout Studio.
struct StudioPadState {
    prev: u32,
    lt_prev: bool,
    rt_prev: bool,
    mode: PadMode,
    /// Whether controller prompts are currently shown (switches live between pad and KBM).
    using_pad: bool,
    style: pad::Style,
    connected: bool,
    moving: bool,
    last_move_tick: Instant,
}

impl StudioPadState {
    fn new(now: Instant) -> Self {
        Self {
            prev: 0,
            lt_prev: false,
            rt_prev: false,
            mode: PadMode::Browse,
            using_pad: false,
            style: pad::Style::Xbox,
            connected: false,
            moving: false,
            last_move_tick: now,
        }
    }
}

pub struct LayoutStudio {
    pub active: bool,
    pub slots: Vec<PaneSlot>,
    /// Monitor currently shown and edited in Layout Studio (0-based).
    pub active_monitor: usize,
    /// Initial slots when Studio opened (for Reset and Done auto-save).
    initial: Vec<PaneSlot>,
    pub selected: usize,
    snap: bool,
    drag: Option<DragMode>,
    /// Pointer position in points.
    cursor: Pos2,
    kbm: StudioKbmState,
    pad: StudioPadState,
    repeat: peerparty_launcher_ui_kit::shared::RepeatTimer,
    ctx: egui::Context,
    render: render::Renderer,
    window: Option<window::Layered>,
    fonts: bool,
    ppp: f32,
    last_info: Option<StudioInfo>,
    /// Tracks whether the GPU-drawn Layout Studio cursor was visible on the last frame.
    gpu_pointer_shown: bool,
    /// Last contextual cursor icon requested by egui for software-rendered Studio mode.
    cursor_icon: egui::CursorIcon,
    /// Settle deadline after a layout commit/preset before showing the fixed-resolution notice.
    notice_due: Option<Instant>,
    /// Cached premultiplied RGBA8 snapshot for the Linux Vulkan compositor overlay.
    #[cfg(unix)]
    overlay_rgba: Option<std::sync::Arc<peerparty_launcher_gfx::vkblit::OverlayPixels>>,
    /// Set whenever the software canvas is redrawn or invalidated so `take_overlay_pixels`
    /// only triggers a Vulkan upload on actual changes.
    #[cfg(unix)]
    overlay_dirty: bool,
    pub last_frame: Instant,
    pub dirty: bool,
}

/// How long to wait after committing a pane resize before warning that a game kept its old resolution.
const FIXED_RES_SETTLE: Duration = Duration::from_millis(1200);
/// Pixel tolerance before treating a game's reported picture size as different from its pane target.
const FIXED_RES_TOL_PX: u32 = 16;

/// Panes on `active_monitor` whose live game picture still differs from the virtual
/// resolution PeerParty asked for, once a layout edit has settled. Returns
/// `(pane_index, actual_picture, target_size)`.
fn fixed_res_panes(
    slots: &[PaneSlot],
    info: &StudioInfo,
    active_monitor: usize,
    settled: bool,
) -> Vec<(usize, (u32, u32), (u32, u32))> {
    if !settled || info.screen.0 == 0 || info.screen.1 == 0 {
        return Vec::new();
    }
    let mon_count = info.monitor_count.max(1);
    let active_mon = active_monitor.min(mon_count - 1);
    let mut out = Vec::new();
    for (i, slot) in slots.iter().enumerate() {
        if geometry::slot_monitor(slot, mon_count) != active_mon {
            continue;
        }
        if info.players.get(i).is_some_and(|p| p.starting || p.gone) {
            continue;
        }
        let Some((pw, ph)) = info.pictures.get(i).copied().flatten() else {
            continue;
        };
        let phys = slot.rect.to_pane_rect(info.screen.0, info.screen.1);
        let (vw, vh) = slot
            .aspect
            .size_for(phys, slot.fit, info.screen.0, info.screen.1);
        if pw.abs_diff(vw) > FIXED_RES_TOL_PX || ph.abs_diff(vh) > FIXED_RES_TOL_PX {
            out.push((i, (pw, ph), (vw, vh)));
        }
    }
    out
}

impl LayoutStudio {
    pub fn is_pad_adjusting(&self) -> bool {
        self.pad.mode == PadMode::Adjust
    }

    pub fn is_pad_toolbar(&self) -> bool {
        matches!(self.pad.mode, PadMode::Toolbar { .. })
    }

    pub fn exit_pad_adjust(&mut self) {
        self.pad.mode = PadMode::Browse;
    }

    pub fn set_using_pad(&mut self, using: bool) {
        self.pad.using_pad = using;
    }

    pub fn new() -> LayoutStudio {
        let now = Instant::now();
        LayoutStudio {
            active: false,
            slots: Vec::new(),
            active_monitor: 0,
            initial: Vec::new(),
            selected: 0,
            snap: true,
            drag: None,
            cursor: Pos2::new(640.0, 360.0),
            kbm: StudioKbmState::default(),
            pad: StudioPadState::new(now),
            repeat: peerparty_launcher_ui_kit::shared::RepeatTimer::default(),
            ctx: egui::Context::default(),
            render: render::Renderer::transparent(),
            window: None,
            fonts: false,
            ppp: 1.0,
            last_info: None,
            gpu_pointer_shown: false,
            cursor_icon: egui::CursorIcon::Default,
            notice_due: None,
            #[cfg(unix)]
            overlay_rgba: None,
            #[cfg(unix)]
            overlay_dirty: false,
            last_frame: now,
            dirty: true,
        }
    }

    /// Opens Layout Studio over the live session with `slots`, initial `focus` pane,
    /// current `sync` mode, and initial controller snapshot `pad`.
    pub fn open(
        &mut self,
        slots: Vec<PaneSlot>,
        focus: usize,
        _sync: StudioSync,
        bounds: ScreenRect,
        overlay_scale: f32,
        pad: StudioPad,
    ) {
        self.active = true;
        self.slots = slots.clone();
        self.initial = slots;
        self.selected = focus.min(self.slots.len().saturating_sub(1));
        self.active_monitor = self
            .slots
            .get(self.selected)
            .map_or(0, |s| usize::from(s.monitor));
        self.drag = None;
        self.kbm.pointer_down = false;
        self.kbm.alt_down =
            input::allow_global_key_poll() && (input::alt_down() || desktop::key_down(0x12));
        self.kbm.esc_prev = input::global_esc_down();
        self.pad.prev = pad.buttons;
        self.pad.lt_prev = pad.lt;
        self.pad.rt_prev = pad.rt;
        self.pad.mode = PadMode::Browse;
        // Controller hints when a controller opened it (its button still down: the
        // overlay's Arrange panes pressed with it) or on Steam Deck / couch sessions,
        // else the pointer's (a keyboard shortcut, a click); a controller's first press
        // switches over (`update`).
        self.pad.using_pad = (pad.connected && pad.buttons != 0)
            || peerparty_launcher_rt::shell_state::is_couch_session()
            || peerparty_launcher_rt::steamos::is_steamos();
        self.pad.style = pad.style;
        self.pad.connected = pad.connected;
        self.pad.moving = false;
        self.pad.last_move_tick = Instant::now();
        self.last_info = None;
        self.gpu_pointer_shown = false;
        self.notice_due = None;
        self.repeat.reset();
        let w = (bounds.right - bounds.left).max(1) as usize;
        let h = (bounds.bottom - bounds.top).max(1) as usize;
        let ppp = scale_for(h as f32, overlay_scale);
        self.fit(w, h, ppp);
        self.cursor = pos2(w as f32 / 2.0 / ppp, h as f32 / 2.0 / ppp);
        self.dirty = true;
        #[cfg(unix)]
        {
            self.overlay_rgba = None;
            self.overlay_dirty = false;
        }
        self.render.invalidate();
    }

    /// Syncs held gamepad buttons while paused under a system overlay (Game Bar / SteamOS
    /// menu) so buttons held when dismissing the menu do not fire on resume.
    pub fn sync_pad_held(&mut self, buttons: u32) {
        self.pad.prev = buttons;
        self.repeat.reset();
    }

    /// Closes Layout Studio and hides its layered window.
    pub fn close(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        self.drag = None;
        self.kbm.pointer_down = false;
        self.pad.mode = PadMode::Browse;
        self.pad.moving = false;
        self.notice_due = None;
        #[cfg(unix)]
        {
            self.overlay_rgba = None;
            self.overlay_dirty = false;
        }
        if let Some(w) = self.window.as_mut() {
            w.hide();
        }
    }

    /// Marks Layout Studio dirty so the next tick redraws and re-arms the Linux overlay upload.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
        #[cfg(unix)]
        {
            self.overlay_dirty = true;
        }
    }

    /// Updates `slots` externally (e.g. when a preset is applied).
    pub fn set_slots(&mut self, slots: Vec<PaneSlot>) {
        self.slots = slots;
        self.selected = self.selected.min(self.slots.len().saturating_sub(1));
        self.drag = None;
        self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
        self.dirty = true;
    }

    /// Finalizes any active mouse drag, completing an in-progress swap cleanly (restoring
    /// pre-drag rect and `keep_picture` before swapping) and emitting `Commit`.
    pub(super) fn finish_drag(&mut self, actions: &mut Vec<StudioAction>) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        match drag {
            DragMode::Move {
                pane,
                pane_rect,
                orig_keep_picture,
                swap_target: Some(other),
                ..
            } if other != pane && pane < self.slots.len() && other < self.slots.len() => {
                // Restore dragged pane's pre-drag rect & keep_picture, then swap slots (rect & z) cleanly.
                self.slots[pane].rect = pane_rect;
                self.slots[pane].keep_picture = orig_keep_picture;
                geometry::swap_slot_rects(&mut self.slots, pane, other);
                actions.push(StudioAction::Commit(self.slots.clone()));
            }
            _ => {
                actions.push(StudioAction::Commit(self.slots.clone()));
            }
        }
        self.dirty = true;
        true
    }

    /// Pending settle deadline for the fixed-resolution notice (used by `ShellUi` idle wakeups).
    pub fn notice_due(&self) -> Option<Instant> {
        self.notice_due
    }

    fn ensure_fonts(&mut self) {
        if !self.fonts {
            self.fonts = true;
            theme::install_fonts(&self.ctx);
        }
    }

    fn fit(&mut self, w: usize, h: usize, ppp: f32) {
        if (ppp - self.ppp).abs() > 0.001 || self.render.canvas.w != w || self.render.canvas.h != h
        {
            self.ppp = ppp;
            self.render.resize(w, h);
            self.render.invalidate();
            self.dirty = true;
            #[cfg(unix)]
            {
                self.overlay_rgba = None;
                self.overlay_dirty = false;
            }
        }
    }

    fn screen_points(&self) -> Vec2 {
        vec2(
            self.render.canvas.w as f32 / self.ppp,
            self.render.canvas.h as f32 / self.ppp,
        )
    }

    /// Premultiplied RGBA8 snapshot built from the software canvas (used by
    /// the Linux Vulkan compositor to composite Layout Studio directly onto the swap chain).
    #[cfg(unix)]
    fn build_overlay_rgba(
        c: &peerparty_launcher_gfx::raster::Canvas,
    ) -> Option<std::sync::Arc<peerparty_launcher_gfx::vkblit::OverlayPixels>> {
        if c.w == 0 || c.h == 0 || c.px.len() != c.w * c.h {
            return None;
        }
        let mut rgba = Vec::with_capacity(c.px.len() * 4);
        for &px in &c.px {
            let b = (px & 0xff) as u8;
            let g = ((px >> 8) & 0xff) as u8;
            let r = ((px >> 16) & 0xff) as u8;
            let a = ((px >> 24) & 0xff) as u8;
            rgba.extend_from_slice(&[r, g, b, a]);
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
        if !self.overlay_dirty {
            return None;
        }
        self.overlay_dirty = false;
        self.overlay_rgba.clone()
    }

    /// Runs one interactive tick of Layout Studio. When `gpu_layer` is `Some`, skips CPU
    /// software rasterization and returns the tessellated `EguiLayer` + `TexturesDelta`
    /// for native GPU compositing on the swap chain (Layer 2); when `None`, presents via
    /// the Win32 layered overlay window fallback.
    pub fn tick(
        &mut self,
        bounds: ScreenRect,
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        info: &StudioInfo,
    ) -> Vec<StudioAction> {
        let (actions, _) = self.tick_inner(bounds, overlay_scale, time, pad, info, false);
        actions
    }

    /// GPU-composited Layout Studio tick: tessellates directly to `(EguiLayer, TexturesDelta)`
    /// for zero-copy HDR-aware rendering on the compositor swap chain.
    pub fn tick_gpu(
        &mut self,
        bounds: ScreenRect,
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        info: &StudioInfo,
    ) -> (
        Vec<StudioAction>,
        Option<(
            peerparty_launcher_gfx::gpu_egui::EguiLayer,
            egui::TexturesDelta,
        )>,
    ) {
        self.tick_inner(bounds, overlay_scale, time, pad, info, true)
    }

    fn tick_inner(
        &mut self,
        bounds: ScreenRect,
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        info: &StudioInfo,
        gpu_mode: bool,
    ) -> (
        Vec<StudioAction>,
        Option<(
            peerparty_launcher_gfx::gpu_egui::EguiLayer,
            egui::TexturesDelta,
        )>,
    ) {
        if !self.active {
            return (Vec::new(), None);
        }
        if input::pending() && self.last_frame.elapsed() < FRAME_GAP {
            return (Vec::new(), None);
        }
        self.ensure_fonts();
        let w = (bounds.right - bounds.left).max(1) as usize;
        let h = (bounds.bottom - bounds.top).max(1) as usize;
        let ppp = scale_for(h as f32, overlay_scale);
        self.fit(w, h, ppp);
        let screen = self.screen_points();

        let mut actions = Vec::new();
        let mut events = Vec::new();
        let mut moved = false;
        let mut pressed_now = false;
        let mut released_now = false;
        let mut close_asked = false;

        // Alt is passed through by the Windows low-level keyboard hook (so Alt+Tab still
        // works), so poll its live state when global polling is allowed; otherwise rely on
        // monitor-scoped `Input::Key` events below so another monitor's Alt never leaks in.
        if input::allow_global_key_poll() {
            let alt_now = input::alt_down() || desktop::key_down(0x12);
            if alt_now != self.kbm.alt_down {
                self.kbm.alt_down = alt_now;
                self.dirty = true;
            }
        }
        // Poll Esc rising edge alongside the hook queue (Windows global-hook mode only)
        // so Esc closes Layout Studio even if another low-level hook ahead of ours handled it,
        // without leaking cross-monitor Esc presses on Unix or Windows local fallback.
        let esc_now = input::global_esc_down();
        if esc_now && !self.kbm.esc_prev {
            close_asked = true;
        }
        self.kbm.esc_prev = esc_now;

        for ev in input::take() {
            match ev {
                input::Input::Key {
                    vk: 0x12 | 0xA4 | 0xA5,
                    down,
                } => {
                    if self.kbm.alt_down != down {
                        self.kbm.alt_down = down;
                        self.dirty = true;
                    }
                }
                input::Input::Key { vk, down } => {
                    if !down {
                        continue;
                    }
                    match vk {
                        0x1B => close_asked = true, // Esc
                        0x25 => {
                            self.select_dir(-1, 0, info.monitor_count.max(1));
                        }
                        0x26 => {
                            self.select_dir(0, -1, info.monitor_count.max(1));
                        }
                        0x27 => {
                            self.select_dir(1, 0, info.monitor_count.max(1));
                        }
                        0x28 => {
                            self.select_dir(0, 1, info.monitor_count.max(1));
                        }
                        0x4D => self.move_selected_monitor(info.monitor_count, &mut actions),
                        0x52 => self.rotate_selected(info.monitor_count, &mut actions),
                        _ => {}
                    }
                }
                input::Input::Move { dx, dy } => {
                    self.cursor.x =
                        (self.cursor.x + dx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0));
                    self.cursor.y =
                        (self.cursor.y + dy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0));
                    moved = true;
                    if self.pad.using_pad {
                        self.leave_pad_mode(&mut actions);
                    }
                }
                input::Input::Pos { x, y } => {
                    self.cursor.x =
                        ((x - bounds.left) as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0));
                    self.cursor.y =
                        ((y - bounds.top) as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0));
                    moved = true;
                    if self.pad.using_pad {
                        self.leave_pad_mode(&mut actions);
                    }
                }
                input::Input::Button { left: true, down } => {
                    if self.pad.using_pad {
                        self.leave_pad_mode(&mut actions);
                    }
                    if down && !self.kbm.pointer_down {
                        pressed_now = true;
                    } else if !down && self.kbm.pointer_down {
                        released_now = true;
                    }
                    self.kbm.pointer_down = down;
                    events.push(egui::Event::PointerButton {
                        pos: self.cursor,
                        button: egui::PointerButton::Primary,
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                input::Input::Button { left: false, down } => {
                    if self.pad.using_pad {
                        self.leave_pad_mode(&mut actions);
                    }
                    events.push(egui::Event::PointerButton {
                        pos: self.cursor,
                        button: egui::PointerButton::Secondary,
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                }
                input::Input::Wheel(_) => {}
            }
        }
        if moved || pressed_now || released_now {
            events.insert(0, egui::Event::PointerMoved(self.cursor));
            self.dirty = true;
        }

        if self.handle_pad(pad, info, &mut actions) {
            close_asked = true;
        }

        if close_asked {
            self.finish_drag(&mut actions);
            if self.pad.moving {
                self.pad.moving = false;
                actions.push(StudioAction::Commit(self.slots.clone()));
            }
            if self.slots != self.initial {
                actions.push(StudioAction::Save(self.slots.clone()));
            }
            actions.push(StudioAction::Close);
            return (actions, None);
        }

        if self.last_info.as_ref() != Some(info) {
            self.dirty = true;
        }
        if self.notice_due.is_some_and(|t| Instant::now() >= t) {
            self.notice_due = None;
            self.dirty = true;
        }

        let want_pointer = !self.pad.using_pad;
        let was_pointer = if gpu_mode {
            self.gpu_pointer_shown
        } else {
            self.render.pointer_shown()
        };
        let pointer_changed = moved || want_pointer != was_pointer;
        if !self.dirty && !pointer_changed {
            if actions
                .iter()
                .any(|a| matches!(a, StudioAction::Commit(_) | StudioAction::Preset(_)))
            {
                self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
            }
            return (actions, None);
        }

        self.last_frame = Instant::now();
        if gpu_mode {
            // In GPU Layer 2 mode, re-tessellate on any UI or pointer movement and draw a
            // crisp vector arrow cursor directly in `egui` on top of all studio widgets.
            self.dirty = false;
            self.gpu_pointer_shown = want_pointer;
            self.last_info = Some(info.clone());
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                time: Some(time),
                events,
                ..Default::default()
            };
            let ctx = self.ctx.clone();
            ctx.set_pixels_per_point(self.ppp);
            let cursor_pos = self.cursor;
            let out = ctx.run_ui(raw, |ui| {
                self.draw_ui(ui, screen, info, pressed_now, released_now, &mut actions);
                if want_pointer {
                    let p = ui.ctx().layer_painter(egui::LayerId::new(
                        egui::Order::Tooltip,
                        egui::Id::unique("studio-gpu-cursor"),
                    ));
                    let tip = cursor_pos;
                    let arrow = vec![
                        tip,
                        tip + vec2(0.0, 17.0),
                        tip + vec2(4.5, 13.0),
                        tip + vec2(8.0, 19.5),
                        tip + vec2(10.5, 18.2),
                        tip + vec2(7.0, 11.8),
                        tip + vec2(12.5, 11.8),
                    ];
                    p.add(egui::Shape::convex_polygon(
                        arrow,
                        Color32::WHITE,
                        Stroke::new(1.5, Color32::BLACK),
                    ));
                }
            });
            if out
                .viewport_output
                .values()
                .any(|v| v.repaint_delay < Duration::from_millis(100))
            {
                self.dirty = true;
            }
            if actions
                .iter()
                .any(|a| matches!(a, StudioAction::Commit(_) | StudioAction::Preset(_)))
            {
                self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
            }
            let shapes = ctx.tessellate(out.shapes, self.ppp);
            let layer = peerparty_launcher_gfx::gpu_egui::EguiLayer {
                shapes,
                pixels_per_point: self.ppp,
            };
            return (actions, Some((layer, out.textures_delta)));
        }

        let mut rects: Vec<[i32; 4]> = Vec::new();
        self.render.pointer_off(&mut rects);

        if self.dirty {
            self.dirty = false;
            self.last_info = Some(info.clone());
            let raw = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
                time: Some(time),
                events,
                ..Default::default()
            };
            let ctx = self.ctx.clone();
            ctx.set_pixels_per_point(self.ppp);
            let out = ctx.run_ui(raw, |ui| {
                self.draw_ui(ui, screen, info, pressed_now, released_now, &mut actions);
            });
            self.cursor_icon = out.platform_output.cursor_icon;
            if out
                .viewport_output
                .values()
                .any(|v| v.repaint_delay < Duration::from_millis(100))
            {
                self.dirty = true;
            }
            self.render.draw(&ctx, out, |_| Vec::new(), &mut rects);
        }
        if actions
            .iter()
            .any(|a| matches!(a, StudioAction::Commit(_) | StudioAction::Preset(_)))
        {
            self.notice_due = Some(Instant::now() + FIXED_RES_SETTLE);
        }

        if want_pointer {
            self.render.pointer_on(
                &self.ctx,
                self.cursor,
                self.ppp,
                self.cursor_icon,
                &mut rects,
            );
        }
        if !rects.is_empty() {
            #[cfg(unix)]
            {
                self.overlay_rgba = Self::build_overlay_rgba(&self.render.canvas);
                self.overlay_dirty = self.overlay_rgba.is_some();
            }
            if self.window.is_none() {
                self.window = window::Layered::new();
            }
            if let Some(win) = self.window.as_mut() {
                win.present(&self.render.canvas, bounds.left, bounds.top, &rects);
            }
        }
        (actions, None)
    }
}

impl Default for LayoutStudio {
    fn default() -> Self {
        Self::new()
    }
}

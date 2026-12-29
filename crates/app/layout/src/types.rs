//! Shared data types, colors, constants, and internal state structs for Layout Studio.

use std::time::{Duration, Instant};

use egui::{Color32, Pos2};
use peerparty_input::pad;
use peerparty_protocol::session::{LayoutPreset, NORM_SCALE, NormRect, PaneSlot};

pub(crate) const BAR_BG: Color32 = Color32::from_rgba_premultiplied(16, 18, 25, 232);
pub(crate) const PILL_BG: Color32 = Color32::from_rgba_premultiplied(16, 18, 25, 220);
pub(crate) const BTN_BG: Color32 = Color32::from_rgb(32, 36, 48);
pub(crate) const BTN_HOV: Color32 = Color32::from_rgb(46, 52, 68);
pub(crate) const BTN_ACTIVE: Color32 = Color32::from_rgb(52, 88, 172);
pub(crate) const BORDER: Color32 = Color32::from_rgba_premultiplied(255, 255, 255, 34);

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
pub fn player_accent_rgba(i: usize) -> [u8; 4] {
    let c = PLAYER_COLORS
        .get(i % PLAYER_COLORS.len())
        .copied()
        .unwrap_or(Color32::WHITE);
    [c.r(), c.g(), c.b(), 255]
}

/// Magnetic snap stops in `0..=NORM_SCALE` (edges, quarters, thirds, half).
pub(crate) const SNAP_STOPS: [u16; 7] = [0, 2_500, 3_333, 5_000, 6_667, 7_500, NORM_SCALE];
/// Magnetic snap radius (1.8% of screen dimension).
pub(crate) const SNAP_RADIUS: u16 = 180;
/// Tolerance for considering two pane edges shared along a divider.
pub(crate) const SEAM_TOL: u16 = 80;
/// Controller resize step (5% of screen normally, 1% when holding LT for fine control).
pub(crate) const PAD_STEP_COARSE: i32 = 500;
pub(crate) const PAD_STEP_FINE: i32 = 100;
/// How long to wait after committing a pane resize before warning that a game kept its old resolution.
pub(crate) const FIXED_RES_SETTLE: Duration = Duration::from_millis(1200);
/// Pixel tolerance before treating a game's reported picture size as different from its pane target.
pub(crate) const FIXED_RES_TOL_PX: u32 = 16;

/// Per-player metadata shown in Layout Studio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlayerInfo {
    /// Display name for this player slot.
    pub name: String,
    /// Whether this player's game audio is muted.
    pub muted: bool,
    /// Whether the game copy is still starting up.
    pub starting: bool,
    /// Whether the game copy has exited.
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
    /// Returns `true` when compositor VSync pacing is enabled.
    pub fn is_on(self) -> bool {
        !matches!(self, StudioSync::Off)
    }
}

/// Snapshot of session state passed into Layout Studio each frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StudioInfo {
    /// Metadata for each player slot in the session.
    pub players: Vec<PlayerInfo>,
    /// Active monitor dimensions in pixels `(width, height)`.
    pub screen: (u32, u32),
    /// Number of monitors available in this session (>= 1).
    pub monitor_count: usize,
    /// Player slot currently receiving keyboard and mouse input, if any.
    pub keyboard: Option<usize>,
    /// Player slot currently zoomed to fill the window, if any.
    pub zoomed: Option<usize>,
    /// Active compositor VSync pacing mode.
    pub sync: StudioSync,
    /// Each copy's picture: its frames' size, once it has sent any.
    pub pictures: Vec<Option<(u32, u32)>>,
}

/// Combined controller state passed into Layout Studio each frame.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StudioPad {
    /// Bitmask of currently pressed controller buttons.
    pub buttons: u32,
    /// Whether the left trigger is held (fine resize / secondary modifier).
    pub lt: bool,
    /// Whether the right trigger is held.
    pub rt: bool,
    /// Right stick horizontal axis (`-1.0..=1.0`).
    pub rx: f32,
    /// Right stick vertical axis (`-1.0..=1.0`).
    pub ry: f32,
    /// Glyph style to display for controller prompts.
    pub style: pad::Style,
    /// Whether a controller is currently connected.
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
pub(crate) enum PadMode {
    /// Selecting panes and triggering quick actions on the selected pane / toolbar.
    #[default]
    Browse,
    /// Navigating the floating top toolbar (presets, monitors, fit pictures, snap, reset).
    Toolbar { index: usize },
    /// Resizing, moving, or swapping the selected pane with the controller.
    Adjust,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Axis {
    /// Vertical line (slides left/right, edits `x` / `w`).
    Vertical,
    /// Horizontal line (slides up/down, edits `y` / `h`).
    Horizontal,
}

/// A shared interior seam between two groups of adjacent panes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SharedDivider {
    pub(crate) axis: Axis,
    /// Seam coordinate in `0..=NORM_SCALE`.
    pub(crate) pos: u16,
    /// Span along the perpendicular axis `(min, max)` in `0..=NORM_SCALE`.
    pub(crate) span: (u16, u16),
    /// Panes whose `right()` (or `bottom()`) sits on `pos`.
    pub(crate) neg: Vec<usize>,
    /// Panes whose `x` (or `y`) sits on `pos`.
    pub(crate) pos_panes: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Edges {
    pub(crate) left: bool,
    pub(crate) right: bool,
    pub(crate) top: bool,
    pub(crate) bottom: bool,
}

impl Edges {
    pub(crate) fn any(self) -> bool {
        self.left || self.right || self.top || self.bottom
    }
}

#[derive(Clone, Debug)]
pub(crate) enum DragMode {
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
pub(crate) struct StudioKbmState {
    pub(crate) pointer_down: bool,
    pub(crate) alt_down: bool,
    pub(crate) esc_prev: bool,
}

/// Controller navigation, edge detection, and prompt state for Layout Studio.
pub(crate) struct StudioPadState {
    pub(crate) prev: u32,
    pub(crate) lt_prev: bool,
    pub(crate) rt_prev: bool,
    pub(crate) mode: PadMode,
    /// Whether controller prompts are currently shown (switches live between pad and KBM).
    pub(crate) using_pad: bool,
    pub(crate) style: pad::Style,
    pub(crate) connected: bool,
    pub(crate) moving: bool,
    pub(crate) last_move_tick: Instant,
}

impl StudioPadState {
    pub(crate) fn new(now: Instant) -> Self {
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

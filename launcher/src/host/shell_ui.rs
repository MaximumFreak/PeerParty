//! Unified Zoom-Out Top-Tab Shell rendered directly on GPU Layer 2 (Windows D3D11)
//! or Vulkan overlay (Linux/SteamOS).
//!
//! When summoned during a split-screen session (`Shift+Tab`, Guide chord, or `Ctrl+Alt+E`),
//! the live Layer 1 game panes smoothly zoom out into a framed **Live Stage** via
//! `StageTransform` (zero `WM_SIZE` sent to games!) while the unified PeerParty shell glides
//! in with the exact same chrome, Library, Players, and Settings UI as out-of-game:
//! `Library` · `Players` · `Settings` | `Layout` · `Inputs` · `Performance`
//! plus live status pills, bottom hint bar, and `▶ Resume`.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, CornerRadius, Key, Modifiers, OutputCommand, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};
use peerparty_protocol::session::PaneSlot;

use super::input_hub::{KbmDeviceInfo, KbmKind};
use super::layout_studio::{LayoutStudio, PLAYER_COLORS, StudioAction, StudioInfo, StudioPad, StudioSync};
use super::pad::{DeviceInfo, DevicePin, Style};
use super::perf::{IssueSeverity, PerfSnapshot};
use super::render;
use crate::launch::{InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding};
use crate::t;
use crate::ui::icons::{Glyph, Icon};
use crate::ui::input_stage::{StageDevice, apply_preset_pads_only, multi_mouse_in};
use crate::ui::shell_chrome::{self, BOTTOM_BAR_H, TOP_BAR_H};
use crate::ui::store::Prefs;
use crate::ui::theme::{self, ACCENT, ACCENT_HI, BG, CARD, CARD_HI, GOOD, R_MD, SURFACE, TEXT, TEXT2, TEXT3, WARN};
use crate::ui::widgets;
use crate::ui::{App, SwitchGameRequest};

#[cfg(windows)]
use super::input;
#[cfg(unix)]
use super::unix::input;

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

struct ShellToast {
    text: String,
    color: Color32,
    at: Instant,
}

struct InputDrag {
    device: StageDevice,
    from_pane: Option<usize>,
    origin: Pos2,
    start_pos: Pos2,
    ghost_pos: Pos2,
    picked_at: Option<Instant>,
    active: bool,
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

/// Unified top-level tabs in the in-game shell: global launcher tabs stay pinned on the
/// left in their exact idle positions, with live session tabs appearing to their right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellTab {
    Library,
    Players,
    Settings,
    Layout,
    Inputs,
    Performance,
}

impl ShellTab {
    pub const ALL: [ShellTab; 6] = [
        ShellTab::Library,
        ShellTab::Players,
        ShellTab::Settings,
        ShellTab::Layout,
        ShellTab::Inputs,
        ShellTab::Performance,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ShellTab::Layout => t!("shell.tab_layout"),
            ShellTab::Inputs => t!("shell.tab_inputs"),
            ShellTab::Performance => t!("shell.tab_performance"),
            ShellTab::Library => t!("nav.library"),
            ShellTab::Players => t!("nav.together"),
            ShellTab::Settings => t!("nav.settings"),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            ShellTab::Layout => Icon::Grid,
            ShellTab::Inputs => Icon::Gamepad,
            ShellTab::Performance => Icon::Bolt,
            ShellTab::Library => Icon::Library,
            ShellTab::Players => Icon::People,
            ShellTab::Settings => Icon::Settings,
        }
    }

    pub fn tabs(_has_library: bool) -> &'static [ShellTab] {
        &Self::ALL
    }
}

/// Snapshot of live session state displayed across the unified shell tabs.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShellSessionView {
    pub game_name: String,
    pub player_count: usize,
    pub total_players: usize,
    pub players: Vec<ShellPlayerRow>,
    pub invites: Vec<ShellInviteRow>,
    pub game: super::ui::GameState,
    pub copies: Vec<super::ui::GameState>,
    pub focus_copy: usize,
    pub firewall: Option<super::ui::Firewall>,
    pub room_code: Option<String>,
    pub voice_muted: bool,
    pub kbm_off: bool,
    pub kbm_player: Option<usize>,
    pub sync: StudioSync,
    pub fps_cap: u16,
    pub upscale: bool,
    pub render_scale: u8,
    pub monitor_count: usize,
    #[allow(dead_code)]
    pub active_monitor: usize,
    #[allow(dead_code)]
    pub pad_active_mask: u32,
    pub closing: bool,
    pub inputs_ready: bool,
    pub profiles: Vec<InstanceInputs>,
    pub kbm_devices: Vec<KbmDeviceInfo>,
    pub pad_devices: Vec<DeviceInfo>,
    pub seated_pads: Vec<Vec<String>>,
}

impl ShellSessionView {
    pub fn copy_state(&self, idx: usize) -> &super::ui::GameState {
        self.copies.get(idx).unwrap_or(&self.game)
    }

    pub fn has_alerts(&self) -> bool {
        let game_alert = |g: &super::ui::GameState| {
            g.lan_unreachable.is_some_and(|n| n > 0)
                || g.other_version > 0
                || !g.layers_off.is_empty()
        };
        self.firewall.is_some()
            || game_alert(&self.game)
            || self.copies.iter().any(game_alert)
    }
}

/// Per-pane visual rendering state used by the zoomed-out shell to draw crisp dark
/// placeholder cards for panes not yet composited live on the GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PaneVisualState {
    GpuLive,
    #[default]
    Starting,
    Waiting,
    FallbackLive,
    Closed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellPlayerRow {
    pub index: usize,
    pub name: String,
    pub gone: bool,
    pub visual_state: PaneVisualState,
    pub muted: bool,
    pub zoomed: bool,
    #[allow(dead_code)]
    pub monitor: u8,
    #[allow(dead_code)]
    pub input_label: String,
    #[allow(dead_code)]
    pub has_pad: bool,
    pub pad_pressed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellInviteRow {
    pub copy_idx: usize,
    pub seq: u64,
    pub from: String,
    pub name: String,
    pub kind: String,
    pub code: String,
}

/// Actions emitted by the unified shell back to `SessionHost` / the unified app loop.
#[derive(Clone)]
pub enum ShellAction {
    Studio(StudioAction),
    Resume,
    CloseSession,
    SwitchGame(SwitchGameRequest),
    SyncPrefs(Prefs, Prefs),
    ToggleMute(usize),
    ToggleZoom(usize),
    ToggleVoiceMute(usize),
    AcceptInvite(usize, u64),
    DeclineInvite(usize, u64),
    InviteAll(usize),
    InvitePeer { from_copy: usize, peer_id: String },
    JoinPeer { copy_idx: usize, peer_id: String },
    PasteCode(usize),
    TogglePeerMute { copy_idx: usize, peer_id: String, on: bool },
    BlockPeer { copy_idx: usize, peer_id: String },
    UnblockPeer { copy_idx: usize, peer_id: String },
    FixFirewall(bool),
    #[allow(dead_code)]
    SwapSeats(usize, usize),
    #[allow(dead_code)]
    FreeSeat(usize),
    #[allow(dead_code)]
    HandKbm(Option<usize>),
    ToggleKbmOff,
    AssignInputDevice { target: usize, device: StageDevice },
    UnassignInputDevice { target: usize, device: StageDevice },
    SetLiveProfile { target: usize, profile: InstanceInputs },
    ApplyLivePreset(Vec<InstanceInputs>),
    SetSync(StudioSync),
    SetFpsCap(u16),
    SetUpscale(bool),
    SetRenderScale(u8),
    CopyRoomCode(String),
    SwitchStageMonitor(usize),
}

/// Computes the eased stage rectangle for `tab` at zoom progress `t` (`0.0` = fullscreen,
/// `1.0` = fully zoomed out). Preserves monitor aspect ratio cleanly so game panes never distort.
pub fn compute_stage_rect(screen: Vec2, tab: ShellTab, t: f32) -> Rect {
    let t = t.clamp(0.0, 1.0);
    let ease = 1.0 - (1.0 - t).powi(3);
    let full = Rect::from_min_size(Pos2::ZERO, screen);
    if ease <= 0.001 || screen.x <= 1.0 || screen.y <= 1.0 {
        return full;
    }
    let aspect = screen.x / screen.y;
    let target = match tab {
        ShellTab::Layout => {
            let pad_x = (screen.x * 0.045).clamp(20.0, 60.0);
            let top = TOP_BAR_H + 62.0;
            let bottom = BOTTOM_BAR_H + 20.0;
            let avail_w = (screen.x - pad_x * 2.0).max(240.0);
            let avail_h = (screen.y - top - bottom).max(160.0);
            let (w, h) = fit_in(avail_w, avail_h, aspect);
            let x = (screen.x - w) * 0.5;
            let y = top + (avail_h - h) * 0.5;
            Rect::from_min_size(pos2(x, y), vec2(w, h))
        }
        ShellTab::Library => {
            // Library uses the full workspace below the top bar so the game grid + details
            // drawer have 100% breathing room; tuck the stage cleanly behind the top bar.
            Rect::from_min_size(pos2(screen.x * 0.5, TOP_BAR_H), vec2(1.0, 1.0))
        }
        ShellTab::Players | ShellTab::Settings => {
            // Full Players & Settings pages get a generous right-side panel while the
            // live game stage stays clearly visible beside them.
            let pad = (screen.x * 0.022).clamp(16.0, 32.0);
            let top = TOP_BAR_H + 16.0;
            let bottom = BOTTOM_BAR_H + 14.0;
            let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
            let avail_w = (screen.x - panel_w - pad * 3.0).max(220.0);
            let avail_h = (screen.y - top - bottom).max(160.0);
            let (w, h) = fit_in(avail_w, avail_h, aspect);
            let x = pad + (avail_w - w) * 0.5;
            let y = top + (avail_h - h) * 0.5;
            Rect::from_min_size(pos2(x, y), vec2(w, h))
        }
        _ => {
            let pad = (screen.x * 0.022).clamp(16.0, 32.0);
            let top = TOP_BAR_H + 16.0;
            let bottom = BOTTOM_BAR_H + 14.0;
            let panel_w = (screen.x * 0.36).clamp(350.0, 490.0);
            let avail_w = (screen.x - panel_w - pad * 3.0).max(240.0);
            let avail_h = (screen.y - top - bottom).max(160.0);
            let (w, h) = fit_in(avail_w, avail_h, aspect);
            let x = pad + (avail_w - w) * 0.5;
            let y = top + (avail_h - h) * 0.5;
            Rect::from_min_size(pos2(x, y), vec2(w, h))
        }
    };
    let lerp = |a: f32, b: f32| a + (b - a) * ease;
    Rect::from_min_max(
        pos2(lerp(full.left(), target.left()), lerp(full.top(), target.top())),
        pos2(lerp(full.right(), target.right()), lerp(full.bottom(), target.bottom())),
    )
}

fn fit_in(avail_w: f32, avail_h: f32, aspect: f32) -> (f32, f32) {
    if avail_w / avail_h.max(1.0) > aspect {
        let h = avail_h;
        (h * aspect, h)
    } else {
        let w = avail_w;
        (w, w / aspect.max(0.1))
    }
}

/// Maps a normalized `PaneSlot` rectangle (`0..=NORM_SCALE`) into `stage_rect` logical
/// points, clamped strictly inside `stage_rect`.
pub(crate) fn map_slot_to_stage(slot: &PaneSlot, stage_rect: Rect) -> Rect {
    let scale = f32::from(peerparty_protocol::session::NORM_SCALE);
    let r = slot.rect;
    let x0 = stage_rect.left() + (f32::from(r.x) / scale) * stage_rect.width();
    let y0 = stage_rect.top() + (f32::from(r.y) / scale) * stage_rect.height();
    let w = ((f32::from(r.w) / scale) * stage_rect.width()).max(0.0);
    let h = ((f32::from(r.h) / scale) * stage_rect.height()).max(0.0);
    Rect::from_min_size(pos2(x0, y0), vec2(w, h)).intersect(stage_rect)
}

/// Translates a Win32/X11 virtual key into an `egui::Key` for full text & keyboard navigation
/// inside the in-game Unified Shell.
fn vk_to_key(vk: u32) -> Option<Key> {
    #[cfg(windows)]
    {
        crate::ui::shell_win::vk_to_egui_key(vk)
    }
    #[cfg(not(windows))]
    {
        Some(match vk {
            0x08 => Key::Backspace,
            0x09 => Key::Tab,
            0x0D => Key::Enter,
            0x1B => Key::Escape,
            0x20 => Key::Space,
            0x21 => Key::PageUp,
            0x22 => Key::PageDown,
            0x23 => Key::End,
            0x24 => Key::Home,
            0x25 => Key::ArrowLeft,
            0x26 => Key::ArrowUp,
            0x27 => Key::ArrowRight,
            0x28 => Key::ArrowDown,
            0x2D => Key::Insert,
            0x2E => Key::Delete,
            0x30 | 0x60 => Key::Num0,
            0x31 | 0x61 => Key::Num1,
            0x32 | 0x62 => Key::Num2,
            0x33 | 0x63 => Key::Num3,
            0x34 | 0x64 => Key::Num4,
            0x35 | 0x65 => Key::Num5,
            0x36 | 0x66 => Key::Num6,
            0x37 | 0x67 => Key::Num7,
            0x38 | 0x68 => Key::Num8,
            0x39 | 0x69 => Key::Num9,
            0x41 => Key::A,
            0x42 => Key::B,
            0x43 => Key::C,
            0x44 => Key::D,
            0x45 => Key::E,
            0x46 => Key::F,
            0x47 => Key::G,
            0x48 => Key::H,
            0x49 => Key::I,
            0x4A => Key::J,
            0x4B => Key::K,
            0x4C => Key::L,
            0x4D => Key::M,
            0x4E => Key::N,
            0x4F => Key::O,
            0x50 => Key::P,
            0x51 => Key::Q,
            0x52 => Key::R,
            0x53 => Key::S,
            0x54 => Key::T,
            0x55 => Key::U,
            0x56 => Key::V,
            0x57 => Key::W,
            0x58 => Key::X,
            0x59 => Key::Y,
            0x5A => Key::Z,
            0xBB => Key::Plus,
            0xBC => Key::Comma,
            0xBD => Key::Minus,
            0xBE => Key::Period,
            0xBF => Key::Slash,
            0xDB => Key::OpenBracket,
            0xDD => Key::CloseBracket,
            _ => return None,
        })
    }
}

/// Translates a pressed VK + modifier state into printable text for search, room codes, and
/// settings fields inside the in-game Unified Shell.
fn vk_to_text(vk: u32, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
    // Allow AltGr (Ctrl+Alt on European layouts) while skipping plain Ctrl or Alt shortcuts.
    if ctrl ^ alt {
        return None;
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, MapVirtualKeyW, ToUnicode};
        let mut state = [0u8; 256];
        if shift {
            state[0x10] = 0x80;
        }
        if ctrl && alt {
            state[0x11] = 0x80;
            state[0x12] = 0x80;
        }
        if unsafe { GetKeyState(0x14) } & 1 != 0 {
            state[0x14] = 0x01; // Caps Lock
        }
        if unsafe { GetKeyState(0x90) } & 1 != 0 {
            state[0x90] = 0x01; // Num Lock
        }
        let scan = unsafe { MapVirtualKeyW(vk, 0) };
        let mut buf = [0u16; 8];
        // Flag 0x04 preserves kernel dead-key state instead of mutating it.
        let n = unsafe { ToUnicode(vk, scan, state.as_ptr(), buf.as_mut_ptr(), buf.len() as i32, 0x04) };
        if n > 0 {
            let s = String::from_utf16_lossy(&buf[..n as usize]);
            let clean: String = s.chars().filter(|c| !c.is_control()).collect();
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        None
    }
    #[cfg(not(windows))]
    {
        let ch = match vk {
            0x20 => ' ',
            0x30..=0x39 => {
                let d = (vk - 0x30) as usize;
                if shift { b")!@#$%^&*("[d] as char } else { (b'0' + d as u8) as char }
            }
            0x41..=0x5A => {
                let base = if shift { b'A' } else { b'a' };
                (base + (vk - 0x41) as u8) as char
            }
            0x60..=0x69 => (b'0' + (vk - 0x60) as u8) as char,
            0xBD => if shift { '_' } else { '-' },
            0xBB => if shift { '+' } else { '=' },
            0xBC => if shift { '<' } else { ',' },
            0xBE => if shift { '>' } else { '.' },
            0xBF => if shift { '?' } else { '/' },
            0xBA => if shift { ':' } else { ';' },
            0xDE => if shift { '"' } else { '\'' },
            0xDB => if shift { '{' } else { '[' },
            0xDD => if shift { '}' } else { ']' },
            0xDC => if shift { '|' } else { '\\' },
            _ => return None,
        };
        Some(ch.to_string())
    }
}

/// Interactive Unified Zoom-Out Shell state driving Layer 2 GPU rendering + zoom animation
/// + the full embedded PeerParty `App` (Library, Play Together, Settings).
pub struct ShellUi {
    pub active: bool,
    pub tab: ShellTab,
    /// True while zooming out or open; false while zooming back in toward `stage_t == 0`.
    opening: bool,
    pub stage_t: f32,
    /// Smoothed logical stage rect so switching between tabs glides the live game panes
    /// fluidly on the GPU instead of snapping in one frame.
    visual_stage: Option<Rect>,
    /// Stage rect captured at the moment `begin_close` starts so zoom-in never snaps
    /// (even mid-glide or when closing from the full-screen `Library` tab).
    close_from: Option<Rect>,
    stage_gliding: bool,
    /// True right after a launch from the Unified Shell: stays on `Session` watching copies
    /// come alive in the framed stage, then automatically zooms in once ready (unless the
    /// user switches tabs to browse/configure).
    auto_zoom_pending: bool,
    launch_started: Option<Instant>,
    ready_since: Option<Instant>,
    anim_at: Instant,
    animations: bool,
    pub studio: LayoutStudio,
    /// The unified PeerParty launcher `App` (handed in from `shell_win.rs` or lazily
    /// constructed for CLI launches) providing the full Library, Play Together, and Settings.
    app: Option<Box<App>>,
    ctx: egui::Context,
    #[cfg_attr(windows, allow(dead_code))]
    render: render::Renderer,
    fonts: bool,
    ppp: f32,
    cursor: Pos2,
    pointer_visible: bool,
    pointer_down: bool,
    hw_cursor: bool,
    mon_origin: (i32, i32),
    last_cursor_icon: egui::CursorIcon,
    shift_down: bool,
    ctrl_down: bool,
    alt_down: bool,
    tab_armed: bool,
    esc_prev: bool,
    pad_prev: u32,
    pad_repeat: crate::ui::shared::RepeatTimer,
    focus_panel: bool,
    tab_anim_at: Option<Instant>,
    tab_slide_dir: f32,
    toast: Option<ShellToast>,
    next_wakeup: Option<Instant>,
    sparkline_focused: bool,
    last_nav_was_pad: bool,
    mouse_logged: bool,
    gamebar_tip: bool,
    selected_device: Option<StageDevice>,
    pad_target_pane: Option<usize>,
    focused_device: Option<StageDevice>,
    input_drag: Option<InputDrag>,
    drop_ripples: Vec<DropRipple>,
    snap_backs: Vec<SnapBack>,
    pane_rects: Vec<(usize, Rect)>,
    inputs_last_tick: Instant,
    inputs_any_active: bool,
    confirm_close: bool,
    confirm_close_focus: bool,
    expanded_peer: Option<String>,
    block_armed: Option<(String, Instant)>,
    blocked_undo: Option<(usize, String, String, Instant)>,
    conn_details_open: bool,
    active_copy: usize,
    active_copy_synced: bool,
    pub last_frame: Instant,
    dirty: bool,
    has_rendered_frame: bool,
    last_tab: ShellTab,
    last_stage_px: Option<[f32; 4]>,
    last_screen_px: (u32, u32),
    last_ppp_bits: u32,
    last_pad: StudioPad,
    last_view: Option<ShellSessionView>,
    last_studio_info: Option<StudioInfo>,
    last_perf: Option<PerfSnapshot>,
    last_accept_input: bool,
}

impl Default for ShellUi {
    fn default() -> ShellUi {
        ShellUi::new(true)
    }
}

impl ShellUi {
    pub fn new(_has_library: bool) -> ShellUi {
        let now = Instant::now();
        ShellUi {
            active: false,
            tab: ShellTab::Players,
            opening: false,
            stage_t: 0.0,
            visual_stage: None,
            close_from: None,
            stage_gliding: false,
            auto_zoom_pending: false,
            launch_started: None,
            ready_since: None,
            anim_at: now,
            animations: true,
            studio: LayoutStudio::new(),
            app: None,
            ctx: egui::Context::default(),
            render: render::Renderer::default(),
            fonts: false,
            ppp: 1.0,
            cursor: pos2(400.0, 300.0),
            pointer_visible: true,
            pointer_down: false,
            hw_cursor: false,
            mon_origin: (0, 0),
            last_cursor_icon: egui::CursorIcon::Default,
            shift_down: false,
            ctrl_down: false,
            alt_down: false,
            tab_armed: true,
            esc_prev: false,
            pad_prev: 0,
            pad_repeat: crate::ui::shared::RepeatTimer::default(),
            focus_panel: false,
            tab_anim_at: None,
            tab_slide_dir: 0.0,
            toast: None,
            next_wakeup: None,
            sparkline_focused: false,
            last_nav_was_pad: false,
            mouse_logged: false,
            gamebar_tip: false,
            selected_device: None,
            pad_target_pane: None,
            focused_device: None,
            input_drag: None,
            drop_ripples: Vec::new(),
            snap_backs: Vec::new(),
            pane_rects: Vec::new(),
            inputs_last_tick: now,
            inputs_any_active: false,
            confirm_close: false,
            confirm_close_focus: false,
            expanded_peer: None,
            block_armed: None,
            blocked_undo: None,
            conn_details_open: false,
            active_copy: 0,
            active_copy_synced: false,
            last_frame: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            dirty: false,
            has_rendered_frame: false,
            last_tab: ShellTab::Players,
            last_stage_px: None,
            last_screen_px: (0, 0),
            last_ppp_bits: 0,
            last_pad: StudioPad::default(),
            last_view: None,
            last_studio_info: None,
            last_perf: None,
            last_accept_input: true,
        }
    }

    /// Attaches the live launcher `App` handed in from the desktop GPU shell.
    pub fn set_app(&mut self, mut app: Box<App>) {
        self.ensure_fonts();
        app.attach_embedded(self.ctx.clone(), true);
        self.app = Some(app);
        self.has_rendered_frame = false;
    }

    /// Takes back the embedded `App` when the session ends so the desktop shell resumes with
    /// the exact same library, settings, and selection.
    pub fn take_app(&mut self) -> Option<Box<App>> {
        let mut app = self.app.take()?;
        app.detach_embedded();
        Some(app)
    }

    /// Keeps embedded `App` preferences synchronized when `SessionHost` updates `Prefs`.
    pub fn sync_prefs(&mut self, prefs: &Prefs) {
        self.animations = prefs.effects;
        if let Some(app) = self.app.as_mut() {
            app.sync_prefs_from_host(prefs);
        }
        self.dirty = true;
    }

    fn ensure_app(&mut self) -> &mut App {
        self.ensure_fonts();
        if self.app.is_none() {
            self.app = Some(Box::new(App::new_embedded(self.ctx.clone())));
        }
        self.app.as_mut().expect("embedded app initialized")
    }

    /// True whenever the shell is open OR still animating back into fullscreen.
    pub fn is_visible(&self) -> bool {
        self.active || self.stage_t > 0.001
    }

    /// Configures whether the OS hardware cursor is driving the shell pointer on Windows,
    /// and the virtual-desktop origin `(x, y)` of monitor 0 for `Input::Pos` conversion.
    pub fn set_hardware_cursor(&mut self, hw_cursor: bool, mon_origin: (i32, i32)) {
        self.hw_cursor = hw_cursor;
        self.mon_origin = mon_origin;
    }

    /// Whether the shell pointer should be shown (hidden while navigating by controller).
    pub fn pointer_visible(&self) -> bool {
        self.pointer_visible
    }

    /// Last egui cursor shape requested by the shell UI (mapped to native Win32 cursor).
    pub fn cursor_icon(&self) -> egui::CursorIcon {
        self.last_cursor_icon
    }

    /// True while the launch auto-zoom-in is still armed on the `Players` tab.
    pub fn is_auto_zoom_pending(&self) -> bool {
        self.auto_zoom_pending
    }

    /// Cancels any pending launch auto-zoom (e.g. when the user clicks Close Session).
    pub fn cancel_auto_zoom(&mut self) {
        self.auto_zoom_pending = false;
        self.ready_since = None;
    }

    /// True while the zoom animation, tab-to-tab stage glide, tab transition, decaying seat
    /// pulse, micro-toast fade, or launch auto-zoom is active.
    pub fn is_animating(&self) -> bool {
        (self.opening && self.stage_t < 0.999)
            || (!self.opening && self.stage_t > 0.001)
            || self.stage_gliding
            || self.auto_zoom_pending
            || (self.animations
                && self.opening
                && self.tab_anim_at.is_some_and(|t| t.elapsed() < Duration::from_secs_f32(TAB_TRANSITION_SECS + 0.015)))
            || (self.opening
                && self.tab == ShellTab::Inputs
                && (self.input_drag.as_ref().is_some_and(|d| d.active)
                    || (self.animations
                        && (self.pad_target_pane.is_some()
                            || self.selected_device.is_some()
                            || self.inputs_any_active
                            || !self.drop_ripples.is_empty()
                            || !self.snap_backs.is_empty()))))
            || (self.animations
                && self.opening
                && self.toast.as_ref().is_some_and(|t| {
                    let age = t.at.elapsed().as_secs_f32();
                    age < TOAST_IN_SECS + 0.015 || (age >= TOAST_SHOW_SECS - TOAST_OUT_SECS - 0.015 && age < TOAST_SHOW_SECS + 0.015)
                }))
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
        if self.opening && self.tab == ShellTab::Players {
            fold(self.block_armed.as_ref().map(|(_, at)| *at + Duration::from_secs(5)));
            fold(self.blocked_undo.as_ref().map(|(_, _, _, at)| *at + Duration::from_secs(30)));
        }
        due
    }

    /// True when the shell has pending animations, egui tweens, or held directional repeat.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn show_toast(&mut self, text: impl Into<String>, color: Color32) {
        self.toast = Some(ShellToast { text: text.into(), color, at: Instant::now() });
        self.dirty = true;
    }

    fn clear_inputs_interaction(&mut self) {
        self.selected_device = None;
        self.pad_target_pane = None;
        self.focused_device = None;
        self.input_drag = None;
        self.drop_ripples.clear();
        self.snap_backs.clear();
        self.pane_rects.clear();
        self.inputs_any_active = false;
    }

    fn spawn_drop_ripple(&mut self, pane: usize, center: Option<Pos2>) {
        if !self.animations {
            return;
        }
        let c = center
            .or_else(|| self.pane_rects.iter().find(|(i, _)| *i == pane).map(|(_, r)| r.center()))
            .unwrap_or(self.cursor);
        let color = PLAYER_COLORS[pane % PLAYER_COLORS.len()];
        self.drop_ripples.push(DropRipple { pane, center: c, color, started_at: Instant::now() });
        self.dirty = true;
    }

    fn commit_target_pane_assign(&mut self, target: usize, view: &ShellSessionView, actions: &mut Vec<ShellAction>) {
        if let Some(dev) = self.selected_device.take() {
            let (_, label) = dev.name_entry();
            let prev_owner = owner_of_device(&view.profiles, &dev).map(|(p, _)| p);
            actions.push(ShellAction::AssignInputDevice { target, device: dev });
            self.spawn_drop_ripple(target, None);
            let msg = if prev_owner.is_some_and(|p| p != target) {
                t!("shell.inputs_toast_moved", dev = label, n = target + 1)
            } else {
                t!("shell.inputs_toast_assigned", dev = label, n = target + 1)
            };
            self.show_toast(msg, PLAYER_COLORS[target % PLAYER_COLORS.len()]);
        }
        self.pad_target_pane = None;
        self.arm_panel_focus();
        self.dirty = true;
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
            if let Some(app) = self.app.as_mut() {
                app.dismiss_embedded_modal();
            }
        } else if popup_open {
            events.push(egui::Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: true, repeat: false, modifiers: Modifiers::NONE });
            if push_release {
                events.push(egui::Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: false, repeat: false, modifiers: Modifiers::NONE });
            }
        } else if wants_kb {
            if let Some(id) = self.ctx.memory(|m| m.focused()) {
                self.ctx.memory_mut(|m| m.surrender_focus(id));
            }
        } else if self.input_drag.take().is_some() {
            self.dirty = true;
        } else if self.pad_target_pane.is_some() || self.selected_device.is_some() {
            self.pad_target_pane = None;
            self.selected_device = None;
            self.arm_panel_focus();
            self.dirty = true;
        } else if self.confirm_close {
            self.confirm_close = false;
            self.confirm_close_focus = false;
            self.dirty = true;
        } else if self.block_armed.take().is_some() || self.expanded_peer.take().is_some() {
            self.dirty = true;
        } else {
            *close_reason = Some("Esc");
        }
    }

    fn handle_inputs_targeting_key(&mut self, vk: u32, view: &ShellSessionView, actions: &mut Vec<ShellAction>) -> bool {
        if self.tab != ShellTab::Inputs || self.pad_target_pane.is_none() || self.selected_device.is_none() {
            return false;
        }
        let total_players = view.total_players.max(view.player_count).max(1);
        let mut cur_pane = self.pad_target_pane.unwrap_or(0).min(total_players - 1);
        if !self.pane_rects.is_empty() && !self.pane_rects.iter().any(|(i, _)| *i == cur_pane) {
            cur_pane = self.pane_rects[0].0;
            self.pad_target_pane = Some(cur_pane);
        }
        let dir = match vk {
            0x25 => Some(super::pad::LEFT),
            0x26 => Some(super::pad::UP),
            0x27 => Some(super::pad::RIGHT),
            0x28 => Some(super::pad::DOWN),
            _ => None,
        };
        if let Some(d) = dir {
            widgets::set_nav_mode(true);
            let next = step_target_pane(cur_pane, d, &self.pane_rects, total_players);
            self.pad_target_pane = Some(next);
            self.dirty = true;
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

    fn commit_target_pane_unassign(&mut self, view: &ShellSessionView, actions: &mut Vec<ShellAction>) {
        if let Some(dev) = self.selected_device.clone()
            && let Some((owner, _)) = owner_of_device(&view.profiles, &dev)
        {
            let (_, label) = dev.name_entry();
            actions.push(ShellAction::UnassignInputDevice { target: owner, device: dev });
            self.show_toast(t!("shell.inputs_toast_unassigned", dev = label, n = owner + 1), ACCENT_HI);
            self.selected_device = None;
            self.pad_target_pane = None;
            self.arm_panel_focus();
            self.dirty = true;
        }
    }

    /// Switches the active top-level tab with directional cross-fade/slide choreography and
    /// optional panel-first focus (used for gamepad navigation).
    fn switch_tab(&mut self, next: ShellTab, focus_panel: bool) {
        if self.tab == next {
            return;
        }
        let tabs = ShellTab::tabs(true);
        let old_idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
        let new_idx = tabs.iter().position(|&t| t == next).unwrap_or(0);
        self.tab_slide_dir = if new_idx >= old_idx { 1.0 } else { -1.0 };
        self.tab_anim_at = Some(Instant::now());
        self.tab = next;
        self.clear_inputs_interaction();
        self.confirm_close = false;
        self.confirm_close_focus = false;
        self.expanded_peer = None;
        self.block_armed = None;
        self.ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        if focus_panel {
            self.arm_panel_focus();
        } else {
            self.focus_panel = false;
        }
        self.dirty = true;
    }

    /// Arms panel-first focus on the next frame so gamepad navigation lands directly on the
    /// first interactive control inside the active side panel rather than the top bar.
    fn arm_panel_focus(&mut self) {
        if matches!(self.tab, ShellTab::Library | ShellTab::Settings) {
            self.ensure_app().request_embedded_focus();
            self.focus_panel = false;
        } else if self.tab == ShellTab::Layout {
            self.focus_panel = false;
        } else {
            self.focus_panel = true;
        }
    }

    /// Opens the unified shell immediately in framed `Players` launch mode (`stage_t = 1.0`,
    /// zero jump from the desktop launching bridge) and arms automatic zoom-in once the
    /// live game panes start rendering.
    #[allow(clippy::too_many_arguments)]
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
    ) {
        self.open(ShellTab::Players, slots, sync, animations, screen_px, dpi_scale, overlay_scale, cursor_rel_px, initial_pad, true);
        self.stage_t = 1.0;
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let screen = vec2(w as f32 / self.ppp, h as f32 / self.ppp);
        self.visual_stage = Some(compute_stage_rect(screen, ShellTab::Players, 1.0));
        self.stage_gliding = false;
        self.auto_zoom_pending = true;
        self.launch_started = Some(Instant::now());
        self.ready_since = None;
    }

    /// Forces the next `tick()` to redraw even if inputs/view state have not changed
    /// (used by offscreen warm-up passes and the final atomic underlay -> overlay swap).
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Opens the unified shell on `tab` and starts the zoom-out animation.
    #[allow(clippy::too_many_arguments)]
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
        self.tab = tab;
        self.active = true;
        self.opening = true;
        self.animations = animations;
        self.visual_stage = None;
        self.close_from = None;
        self.stage_gliding = false;
        self.auto_zoom_pending = false;
        self.launch_started = None;
        self.ready_since = None;
        self.anim_at = Instant::now();
        if !animations {
            self.stage_t = 1.0;
        }
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let ppp = (dpi_scale.clamp(0.75, 3.0) * overlay_scale.clamp(0.75, 1.5)).clamp(0.75, 3.0);
        self.ppp = ppp;
        let screen = vec2(w as f32 / ppp, h as f32 / ppp);
        self.cursor = match cursor_rel_px {
            Some((cx, cy)) if cx >= 0 && cy >= 0 && (cx as u32) < w && (cy as u32) < h => {
                pos2((cx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0)), (cy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0)))
            }
            _ => pos2(screen.x * 0.5, screen.y * 0.5),
        };
        self.pointer_visible = show_pointer;
        self.pointer_down = false;
        self.shift_down = super::desktop::key_down(0x10);
        self.ctrl_down = super::desktop::key_down(0x11);
        self.alt_down = input::alt_down() || super::desktop::key_down(0x12);
        self.tab_armed = !super::desktop::key_down(0x09);
        self.pad_prev = initial_pad;
        self.pad_repeat.reset();
        self.tab_anim_at = None;
        self.tab_slide_dir = 0.0;
        self.toast = None;
        self.next_wakeup = None;
        self.sparkline_focused = false;
        self.last_nav_was_pad = !show_pointer;
        if !show_pointer {
            widgets::set_nav_mode(true);
            self.arm_panel_focus();
        } else {
            self.focus_panel = false;
        }
        self.mouse_logged = false;
        self.confirm_close = false;
        self.confirm_close_focus = false;
        self.active_copy_synced = false;
        self.clear_inputs_interaction();
        self.esc_prev = super::desktop::key_down(0x1B);
        let dummy = super::desktop::Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        let init_pad = StudioPad { buttons: initial_pad, ..StudioPad::default() };
        self.studio.open(slots, 0, sync, dummy, overlay_scale, init_pad);
        self.has_rendered_frame = false;
        self.last_stage_px = None;
        self.dirty = true;
    }

    /// Syncs held controller buttons while Game Bar or a popup temporarily owns input so
    /// buttons pressed there never fire on the shell once focus returns.
    pub fn sync_pad_held(&mut self, buttons: u32) {
        self.pad_prev = buttons;
        self.pad_repeat.reset();
        self.esc_prev = super::desktop::key_down(0x1B);
        self.pointer_down = false;
        self.sync_modifiers();
        self.dirty = true;
    }

    /// Re-syncs tracked modifier/Tab states from OS key state (called after input capture
    /// installs so modifiers released during launch handoff never stick `true`).
    pub fn sync_modifiers(&mut self) {
        self.shift_down = super::desktop::key_down(0x10);
        self.ctrl_down = super::desktop::key_down(0x11);
        self.alt_down = input::alt_down() || super::desktop::key_down(0x12);
        self.tab_armed = !super::desktop::key_down(0x09);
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
        self.cursor = pos2((cx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0)), (cy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0)));
        self.dirty = true;
    }

    /// Shows a helpful dismissible tip when Xbox Game Bar popped up on the same Guide press.
    pub fn show_gamebar_tip(&mut self) {
        self.gamebar_tip = true;
        self.dirty = true;
    }

    /// Begins zooming back into fullscreen; returns any pending Layout Studio save actions.
    pub fn begin_close(&mut self, info: &StudioInfo) -> Vec<ShellAction> {
        let mut out: Vec<ShellAction> = self.studio.save_actions(info).into_iter().map(ShellAction::Studio).collect();
        self.close_from = self.visual_stage;
        self.opening = false;
        self.auto_zoom_pending = false;
        self.ready_since = None;
        self.confirm_close = false;
        self.confirm_close_focus = false;
        self.expanded_peer = None;
        self.block_armed = None;
        self.clear_inputs_interaction();
        self.focus_panel = false;
        self.pad_repeat.reset();
        self.anim_at = Instant::now();
        if !self.animations {
            self.stage_t = 0.0;
            self.visual_stage = None;
            self.close_from = None;
            self.stage_gliding = false;
            self.active = false;
            self.studio.close();
        }
        self.dirty = true;
        out.push(ShellAction::Resume);
        out
    }

    /// Immediately shuts down the shell without animation (e.g. session ending).
    pub fn close_now(&mut self) {
        self.active = false;
        self.opening = false;
        self.stage_t = 0.0;
        self.visual_stage = None;
        self.close_from = None;
        self.stage_gliding = false;
        self.auto_zoom_pending = false;
        self.launch_started = None;
        self.ready_since = None;
        self.confirm_close = false;
        self.confirm_close_focus = false;
        self.expanded_peer = None;
        self.block_armed = None;
        self.blocked_undo = None;
        self.conn_details_open = false;
        self.clear_inputs_interaction();
        self.focus_panel = false;
        self.toast = None;
        self.next_wakeup = None;
        self.sparkline_focused = false;
        self.last_nav_was_pad = false;
        self.has_rendered_frame = false;
        self.last_stage_px = None;
        self.pad_repeat.reset();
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
        if let Some(app) = self.app.as_mut() {
            app.clear_cached_textures();
        }
    }

    /// Advances the zoom animation clock and smooth tab-to-tab stage glide, returning
    /// `(stage_rect_pt, stage_rect_px)` for `CompositorWindow::set_stage_transform`,
    /// or `None` once fully zoomed back in.
    fn advance_stage(&mut self, screen_px: (u32, u32), ppp: f32) -> Option<(Rect, [f32; 4])> {
        let now = Instant::now();
        let dt_s = now.saturating_duration_since(self.anim_at).as_secs_f32().min(0.1);
        let dt_ms = dt_s * 1000.0;
        self.anim_at = now;
        if self.opening {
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
                self.stage_gliding = false;
                self.active = false;
                self.studio.close();
                return None;
            }
        }
        let screen_pt = vec2(screen_px.0.max(1) as f32 / ppp, screen_px.1.max(1) as f32 / ppp);
        let full = Rect::from_min_size(Pos2::ZERO, screen_pt);
        let r = if !self.opening {
            // Interpolate directly from the captured `close_from` stage rect to fullscreen
            // so closing mid-glide or from the Library tab never snaps or expands from 1x1.
            self.stage_gliding = false;
            let from = self.close_from.unwrap_or_else(|| compute_stage_rect(screen_pt, ShellTab::Players, 1.0));
            let ease = 1.0 - (1.0 - self.stage_t.clamp(0.0, 1.0)).powi(3);
            let lerp = |a: f32, b: f32| a + (b - a) * ease;
            Rect::from_min_max(
                pos2(lerp(full.left(), from.left()), lerp(full.top(), from.top())),
                pos2(lerp(full.right(), from.right()), lerp(full.bottom(), from.bottom())),
            )
        } else {
            let target = compute_stage_rect(screen_pt, self.tab, self.stage_t);
            if self.animations && self.stage_t >= 0.999 && self.tab != ShellTab::Library {
                if let Some(cur) = self.visual_stage {
                    let alpha = 1.0 - (-dt_s * 18.0).exp();
                    let lerp = |a: f32, b: f32| a + (b - a) * alpha;
                    let next = Rect::from_min_max(
                        pos2(lerp(cur.left(), target.left()), lerp(cur.top(), target.top())),
                        pos2(lerp(cur.right(), target.right()), lerp(cur.bottom(), target.bottom())),
                    );
                    let delta = (next.left() - target.left()).abs()
                        .max((next.top() - target.top()).abs())
                        .max((next.right() - target.right()).abs())
                        .max((next.bottom() - target.bottom()).abs());
                    if delta < 0.75 {
                        self.stage_gliding = false;
                        target
                    } else {
                        self.stage_gliding = true;
                        next
                    }
                } else {
                    self.stage_gliding = false;
                    target
                }
            } else {
                self.stage_gliding = false;
                target
            }
        };
        if self.opening && self.tab != ShellTab::Library {
            self.visual_stage = Some(r);
        }
        Some((r, [r.left() * ppp, r.top() * ppp, r.width() * ppp, r.height() * ppp]))
    }

    /// Premultiplied RGBA8 pixels from the software fallback canvas (Linux Vulkan overlay).
    #[cfg(unix)]
    pub fn canvas_overlay_rgba(&self) -> Option<std::sync::Arc<super::vkblit::OverlayPixels>> {
        let c = &self.render.canvas;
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
        Some(std::sync::Arc::new(super::vkblit::OverlayPixels { width: c.w as u32, height: c.h as u32, rgba }))
    }

    fn ensure_fonts(&mut self) {
        if self.fonts {
            return;
        }
        crate::ui::covers::install(&self.ctx);
        theme::install_fonts(&self.ctx);
        theme::apply(&self.ctx);
        self.fonts = true;
    }

    fn current_modifiers(&self) -> Modifiers {
        let ctrl = self.ctrl_down || super::desktop::key_down(0x11);
        let shift = self.shift_down || super::desktop::key_down(0x10);
        let alt = self.alt_down || input::alt_down() || super::desktop::key_down(0x12);
        Modifiers { alt, ctrl, shift, mac_cmd: false, command: ctrl }
    }

    /// Runs one interactive frame of the Unified Zoom-Out Shell.
    ///
    /// Returns `(actions, gpu_layer_and_delta, stage_rect_px)`. On Windows (`gpu_mode == true`),
    /// returns the tessellated `(EguiLayer, TexturesDelta)` for zero-copy HDR/SDR D3D11 Layer 2;
    /// on Linux (`gpu_mode == false`), renders into `self.render.canvas` for `canvas_overlay_rgba()`.
    #[allow(clippy::too_many_arguments)]
    pub fn tick(
        &mut self,
        screen_px: (u32, u32),
        dpi_scale: f32,
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        gpu_mode: bool,
        hwnd: usize,
        accept_input: bool,
    ) -> (Vec<ShellAction>, Option<(super::gpu_egui::EguiLayer, egui::TexturesDelta)>, Option<[f32; 4]>) {
        if !self.is_visible() {
            return (Vec::new(), None, None);
        }
        self.ensure_fonts();
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let ppp = (dpi_scale.clamp(0.75, 3.0) * overlay_scale.clamp(0.75, 1.5)).clamp(0.75, 3.0);
        self.ppp = ppp;
        let raw_inputs = if accept_input {
            input::take()
        } else {
            let _ = input::take();
            Vec::new()
        };
        let embedded_changed = if matches!(self.tab, ShellTab::Library | ShellTab::Players | ShellTab::Settings) {
            let ctx_step = self.ctx.clone();
            self.ensure_app().step_embedded(&ctx_step)
        } else {
            false
        };
        let alt_now = if accept_input { input::alt_down() || super::desktop::key_down(0x12) } else { false };
        let esc_now = if accept_input { super::desktop::key_down(0x1B) } else { false };
        let wakeup_due = self.next_wakeup().is_some_and(|at| Instant::now() >= at);
        let stick_active = accept_input && self.tab == ShellTab::Layout && (pad.rx.abs() > 0.15 || pad.ry.abs() > 0.15);
        let needs_redraw = !self.has_rendered_frame
            || self.dirty
            || self.is_animating()
            || self.tab != self.last_tab
            || accept_input != self.last_accept_input
            || !raw_inputs.is_empty()
            || alt_now != self.alt_down
            || (esc_now && !self.esc_prev)
            || (accept_input && pad != self.last_pad)
            || stick_active
            || screen_px != self.last_screen_px
            || ppp.to_bits() != self.last_ppp_bits
            || wakeup_due
            || embedded_changed
            || self.last_view.as_ref() != Some(view)
            || self.last_studio_info.as_ref() != Some(studio_info)
            || self.last_perf.as_ref() != Some(perf);
        if !needs_redraw {
            self.esc_prev = esc_now;
            return (Vec::new(), None, self.last_stage_px);
        }

        let screen = vec2(w as f32 / ppp, h as f32 / ppp);
        let Some((stage_rect, stage_px)) = self.advance_stage((w, h), ppp) else {
            self.has_rendered_frame = false;
            self.last_stage_px = None;
            return (Vec::new(), None, None);
        };
        let stage_px = Some(stage_px);

        let mut actions = Vec::new();
        let mut events = Vec::new();
        let mut pressed_now = false;
        let mut released_now = false;
        let mut moved_now = false;
        let mut close_reason: Option<&'static str> = None;

        let wants_kb = self.ctx.egui_wants_keyboard_input();
        let popup_open = egui::Popup::is_any_open(&self.ctx);
        let modal_open = self.app.as_ref().is_some_and(|a| a.has_embedded_modal());
        let modal_or_popup = popup_open || modal_open;

        if !accept_input {
            self.shift_down = false;
            self.ctrl_down = false;
            self.tab_armed = true;
        } else if !self.tab_armed && !super::desktop::key_down(0x09) {
            self.tab_armed = true;
        }
        if alt_now != self.alt_down {
            self.alt_down = alt_now;
            self.dirty = true;
        }
        let mut esc_handled = false;
        if accept_input {
            if esc_now && !self.esc_prev {
                self.handle_esc_dismiss(&mut esc_handled, modal_open, popup_open, wants_kb, true, &mut events, &mut close_reason);
            }
            self.esc_prev = esc_now;
        }

        // Controller LB / RB switch tabs cleanly across the top bar; B / Start resumes.
        // D-pad and left stick (already folded into UP/DOWN/LEFT/RIGHT by `Pads::poll`)
        // drive panel-first navigation with hold-to-repeat. Xbox / Guide NEVER closes the shell.
        let dir_mask = super::pad::UP | super::pad::DOWN | super::pad::LEFT | super::pad::RIGHT;
        let pressed_pad = if accept_input { pad.buttons & !self.pad_prev } else { 0 };
        self.pad_prev = pad.buttons;
        let held_dirs = if accept_input { pad.buttons & dir_mask } else { 0 };
        let repeat_pad = if accept_input && self.opening && self.tab != ShellTab::Layout {
            self.pad_repeat.step(held_dirs, Instant::now())
        } else {
            self.pad_repeat.reset();
            0
        };
        let nav_fire = pressed_pad | repeat_pad;
        if accept_input && self.opening {
            if nav_fire != 0 {
                widgets::set_nav_mode(true);
                self.last_nav_was_pad = true;
                self.pointer_visible = false;
            }
            let tabs = ShellTab::tabs(true);
            if !modal_or_popup && pressed_pad & super::pad::LB != 0 {
                let idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
                let next = tabs[(idx + tabs.len() - 1) % tabs.len()];
                self.switch_tab(next, true);
            } else if !modal_or_popup && pressed_pad & super::pad::RB != 0 {
                let idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
                let next = tabs[(idx + 1) % tabs.len()];
                self.switch_tab(next, true);
            } else if pressed_pad & super::pad::START != 0 {
                close_reason = Some("controller Start");
            } else if pressed_pad & super::pad::EAST != 0 {
                if modal_open {
                    if let Some(app) = self.app.as_mut() {
                        app.dismiss_embedded_modal();
                    }
                } else if popup_open {
                    events.push(egui::Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: true, repeat: false, modifiers: Modifiers::NONE });
                    events.push(egui::Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: false, repeat: false, modifiers: Modifiers::NONE });
                } else if wants_kb {
                    if let Some(id) = self.ctx.memory(|m| m.focused()) {
                        self.ctx.memory_mut(|m| m.surrender_focus(id));
                    }
                } else if self.input_drag.take().is_some() {
                    self.dirty = true;
                } else if self.pad_target_pane.is_some() || self.selected_device.is_some() {
                    self.pad_target_pane = None;
                    self.selected_device = None;
                    self.arm_panel_focus();
                    self.dirty = true;
                } else if self.confirm_close {
                    self.confirm_close = false;
                    self.confirm_close_focus = false;
                    self.dirty = true;
                } else if self.block_armed.take().is_some() || self.expanded_peer.take().is_some() {
                    self.dirty = true;
                } else {
                    close_reason = Some("controller B");
                }
            } else if self.tab == ShellTab::Inputs && self.pad_target_pane.is_some() && self.selected_device.is_some() {
                // Controller pane-targeting mode: D-pad moves the glowing target halo between
                // dimmed live panes, South (A) assigns + ripples, West (X) unassigns if owned.
                let total_players = view.total_players.max(view.player_count).max(1);
                let mut cur_pane = self.pad_target_pane.unwrap_or(0).min(total_players - 1);
                if !self.pane_rects.is_empty() && !self.pane_rects.iter().any(|(i, _)| *i == cur_pane) {
                    cur_pane = self.pane_rects[0].0;
                    self.pad_target_pane = Some(cur_pane);
                }
                if nav_fire & dir_mask != 0 {
                    let next = step_target_pane(cur_pane, nav_fire & dir_mask, &self.pane_rects, total_players);
                    self.pad_target_pane = Some(next);
                    self.dirty = true;
                } else if pressed_pad & super::pad::SOUTH != 0 {
                    self.commit_target_pane_assign(cur_pane, view, &mut actions);
                } else if pressed_pad & super::pad::WEST != 0 {
                    self.commit_target_pane_unassign(view, &mut actions);
                }
            } else if self.tab == ShellTab::Inputs && pressed_pad & super::pad::WEST != 0 {
                // Pressing X (West) on a focused device card in the sidebar unassigns it cleanly.
                if let Some(dev) = self.focused_device.clone().or_else(|| self.selected_device.clone())
                    && let Some((owner, _)) = owner_of_device(&view.profiles, &dev)
                {
                    let (_, label) = dev.name_entry();
                    actions.push(ShellAction::UnassignInputDevice { target: owner, device: dev });
                    self.show_toast(t!("shell.inputs_toast_unassigned", dev = label, n = owner + 1), ACCENT_HI);
                    self.dirty = true;
                }
            } else if self.tab != ShellTab::Layout && nav_fire != 0 {
                // When nothing is focused yet, arm panel-first focus so the focus ring lands
                // directly on the active side panel's first interactive control instead of the
                // top bar. Once focused, forward D-pad / left stick (with hold-to-repeat) and
                // South (Enter) directly to egui.
                if nav_fire & dir_mask != 0 && self.ctx.memory(|m| m.focused()).is_none() {
                    self.arm_panel_focus();
                    self.dirty = true;
                } else {
                    for (bit, key) in [
                        (super::pad::UP, Key::ArrowUp),
                        (super::pad::DOWN, Key::ArrowDown),
                        (super::pad::LEFT, Key::ArrowLeft),
                        (super::pad::RIGHT, Key::ArrowRight),
                        (super::pad::SOUTH, Key::Enter),
                    ] {
                        if nav_fire & bit != 0 {
                            events.push(egui::Event::Key { key, physical_key: Some(key), pressed: true, repeat: false, modifiers: Modifiers::NONE });
                            events.push(egui::Event::Key { key, physical_key: Some(key), pressed: false, repeat: false, modifiers: Modifiers::NONE });
                            self.dirty = true;
                        }
                    }
                }
            }
        }

        for ev in raw_inputs {
            match ev {
                input::Input::Key { vk: 0x10 | 0xA0 | 0xA1, down } => {
                    self.shift_down = down;
                }
                input::Input::Key { vk: 0x11 | 0xA2 | 0xA3, down } => {
                    self.ctrl_down = down;
                }
                input::Input::Key { vk: 0x12 | 0xA4 | 0xA5, down } => {
                    self.alt_down = down;
                }
                input::Input::Key { vk, down } => {
                    if !down && vk == 0x09 {
                        self.tab_armed = true;
                    }
                    let mods = self.current_modifiers();
                    if down {
                        self.last_nav_was_pad = false;
                        if vk == 0x1B {
                            self.handle_esc_dismiss(&mut esc_handled, modal_open, popup_open, wants_kb, false, &mut events, &mut close_reason);
                            continue;
                        }
                        if !modal_or_popup && self.handle_inputs_targeting_key(vk, view, &mut actions) {
                            continue;
                        }
                        if vk == 0x09 && mods.ctrl && !mods.alt {
                            if !modal_or_popup {
                                let tabs = ShellTab::tabs(true);
                                let idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
                                let next = if mods.shift {
                                    tabs[(idx + tabs.len() - 1) % tabs.len()]
                                } else {
                                    tabs[(idx + 1) % tabs.len()]
                                };
                                widgets::set_nav_mode(true);
                                self.switch_tab(next, true);
                            }
                            continue;
                        }
                        if vk == 0x09 && mods.shift {
                            if self.tab_armed {
                                close_reason = Some("Shift+Tab");
                            }
                            continue;
                        }
                        if !wants_kb && self.tab == ShellTab::Layout {
                            if vk == 0x52 {
                                let mut sa = Vec::new();
                                self.studio.rotate_selected(&mut sa);
                                actions.extend(sa.into_iter().map(ShellAction::Studio));
                                self.dirty = true;
                                continue;
                            }
                            if vk == 0x4D {
                                let mut sa = Vec::new();
                                self.studio.move_selected_monitor(studio_info.monitor_count, &mut sa);
                                actions.extend(sa.into_iter().map(ShellAction::Studio));
                                self.dirty = true;
                                continue;
                            }
                        }
                        if !modal_or_popup && self.tab == ShellTab::Library {
                            if !wants_kb && !mods.ctrl && !mods.alt && !mods.shift && vk == 0xBF {
                                self.ensure_app().focus_library_search();
                                self.dirty = true;
                                continue;
                            }
                            if !mods.ctrl && !mods.alt && !mods.shift && vk == 0x74 {
                                self.ensure_app().rescan_embedded();
                                self.dirty = true;
                                continue;
                            }
                        }
                        if mods.ctrl && !mods.alt {
                            match vk {
                                0x43 => events.push(egui::Event::Copy),
                                0x58 => events.push(egui::Event::Cut),
                                0x46 if !mods.shift && !modal_or_popup => {
                                    if self.tab != ShellTab::Library {
                                        self.switch_tab(ShellTab::Library, false);
                                    }
                                    self.ensure_app().focus_library_search();
                                    self.dirty = true;
                                    continue;
                                }
                                0x52 if !mods.shift && !modal_or_popup && self.tab == ShellTab::Library => {
                                    self.ensure_app().rescan_embedded();
                                    self.dirty = true;
                                    continue;
                                }
                                0x31..=0x36 if !mods.shift && !modal_or_popup => {
                                    let tabs = ShellTab::tabs(true);
                                    if let Some(&target) = tabs.get((vk - 0x31) as usize) {
                                        widgets::set_nav_mode(true);
                                        self.switch_tab(target, true);
                                    }
                                    continue;
                                }
                                0x56 => {
                                    #[cfg(windows)]
                                    if let Some(txt) = crate::ui::shell_win::read_clipboard_text(hwnd as windows_sys::Win32::Foundation::HWND) {
                                        events.push(egui::Event::Paste(txt));
                                    }
                                    #[cfg(not(windows))]
                                    let _ = hwnd;
                                }
                                _ => {}
                            }
                        }
                        if let Some(text) = vk_to_text(vk, mods.shift, mods.ctrl, mods.alt) {
                            events.push(egui::Event::Text(text));
                        }
                    }
                    if let Some(key) = vk_to_key(vk) {
                        if down && matches!(key, Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight) {
                            widgets::set_nav_mode(true);
                        }
                        events.push(egui::Event::Key { key, physical_key: Some(key), pressed: down, repeat: false, modifiers: mods });
                    }
                    self.dirty = true;
                }
                input::Input::Move { dx, dy } => {
                    widgets::set_nav_mode(false);
                    self.last_nav_was_pad = false;
                    self.cursor.x = (self.cursor.x + dx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0));
                    self.cursor.y = (self.cursor.y + dy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0));
                    self.pointer_visible = true;
                    moved_now = true;
                    if !self.mouse_logged {
                        self.mouse_logged = true;
                        crate::launch::shell_note(&format!(
                            "shell_ui: received mouse move dx={dx} dy={dy} -> cursor=({:.0},{:.0}) screen={:.0}x{:.0}",
                            self.cursor.x, self.cursor.y, screen.x, screen.y
                        ));
                    }
                    events.push(egui::Event::PointerMoved(self.cursor));
                    self.dirty = true;
                }
                input::Input::Pos { x, y } => {
                    widgets::set_nav_mode(false);
                    self.last_nav_was_pad = false;
                    let lx = (x - self.mon_origin.0) as f32 / ppp;
                    let ly = (y - self.mon_origin.1) as f32 / ppp;
                    self.cursor.x = lx.clamp(0.0, (screen.x - 1.0).max(0.0));
                    self.cursor.y = ly.clamp(0.0, (screen.y - 1.0).max(0.0));
                    self.pointer_visible = true;
                    moved_now = true;
                    if !self.mouse_logged {
                        self.mouse_logged = true;
                        crate::launch::shell_note(&format!(
                            "shell_ui: received hardware mouse pos ({x},{y}) -> cursor=({:.0},{:.0}) screen={:.0}x{:.0}",
                            self.cursor.x, self.cursor.y, screen.x, screen.y
                        ));
                    }
                    events.push(egui::Event::PointerMoved(self.cursor));
                    self.dirty = true;
                }
                input::Input::Button { left: true, down } => {
                    widgets::set_nav_mode(false);
                    self.last_nav_was_pad = false;
                    self.pointer_visible = true;
                    if down && !self.pointer_down {
                        pressed_now = true;
                        if !self.mouse_logged {
                            self.mouse_logged = true;
                            crate::launch::shell_note(&format!("shell_ui: received mouse left-down at ({:.0},{:.0})", self.cursor.x, self.cursor.y));
                        }
                    } else if !down && self.pointer_down {
                        released_now = true;
                    }
                    self.pointer_down = down;
                    events.push(egui::Event::PointerButton {
                        pos: self.cursor,
                        button: egui::PointerButton::Primary,
                        pressed: down,
                        modifiers: self.current_modifiers(),
                    });
                    self.dirty = true;
                }
                input::Input::Button { left: false, down } => {
                    self.last_nav_was_pad = false;
                    self.pointer_visible = true;
                    events.push(egui::Event::PointerButton {
                        pos: self.cursor,
                        button: egui::PointerButton::Secondary,
                        pressed: down,
                        modifiers: self.current_modifiers(),
                    });
                    self.dirty = true;
                }
                input::Input::Wheel(delta) => {
                    self.last_nav_was_pad = false;
                    self.pointer_visible = true;
                    events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, delta * 1.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: self.current_modifiers(),
                    });
                    self.dirty = true;
                }
            }
        }
        // Keep egui's pointer position synced even on frames with clicks/hover but no delta move.
        if accept_input && !moved_now && self.pointer_visible {
            events.insert(0, egui::Event::PointerMoved(self.cursor));
        }

        // Auto-zoom from the framed Players launch view into fullscreen gameplay once the
        // live game copies are rendering (cancelled immediately if the user switches tabs).
        if self.auto_zoom_pending && self.opening {
            if self.tab != ShellTab::Players {
                self.auto_zoom_pending = false;
                self.ready_since = None;
            } else {
                let target = view.total_players.max(view.player_count).max(1);
                let live = perf.copies.iter().filter(|c| !c.gone && c.fps >= 0.5).count();
                let elapsed = self.launch_started.map_or(Duration::ZERO, |t| t.elapsed());
                let all_live = live >= target;
                let fallback_ready = (live >= 1 && elapsed >= Duration::from_secs(5)) || elapsed >= Duration::from_secs(12);
                if all_live || fallback_ready {
                    let since = *self.ready_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= Duration::from_secs_f32(AUTO_ZOOM_READY_HOLD_SECS) {
                        close_reason.get_or_insert("launch ready auto-zoom");
                    }
                } else {
                    self.ready_since = None;
                }
            }
        }

        if let Some(why) = close_reason && self.opening && !view.closing {
            crate::launch::shell_note(&format!("shell_ui: begin_close triggered by {why}"));
            actions.extend(self.begin_close(studio_info));
        }

        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
            time: Some(time),
            focused: accept_input,
            events,
            ..Default::default()
        };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);

        let cursor = self.cursor;
        let show_cursor = accept_input && self.pointer_visible && self.opening;
        let pointer_down = accept_input && self.pointer_down;
        let alt_down = accept_input && self.alt_down;
        let mut studio_actions = Vec::new();
        let prev_tab = self.tab;
        let prev_mon = self.studio.active_monitor;
        let mut ask_close_shell = false;

        let ctx = self.ctx.clone();
        ctx.set_pixels_per_point(ppp);
        let out = ctx.run_ui(raw, |ui| {
            self.draw_shell(
                ui,
                screen,
                stage_rect,
                studio_info,
                view,
                perf,
                pad.style,
                pad.connected,
                cursor,
                pointer_down,
                pressed_now,
                released_now,
                alt_down,
                &mut studio_actions,
                &mut actions,
                &mut ask_close_shell,
            );
            if gpu_mode && show_cursor && !self.hw_cursor {
                let icon = ui.ctx().output(|o| o.cursor_icon);
                draw_gpu_cursor(ui.ctx(), cursor, icon);
            }
        });
        self.last_cursor_icon = out.platform_output.cursor_icon;

        // Handle clipboard copy and external links emitted by embedded Library / Together / Settings.
        for cmd in &out.platform_output.commands {
            match cmd {
                OutputCommand::CopyText(s) if !s.is_empty() => {
                    #[cfg(windows)]
                    crate::ui::shell_win::write_clipboard_text(hwnd as windows_sys::Win32::Foundation::HWND, s);
                    actions.push(ShellAction::CopyRoomCode(s.clone()));
                }
                OutputCommand::OpenUrl(u) => {
                    #[cfg(windows)]
                    crate::ui::shell_win::open_url(&u.url);
                    #[cfg(not(windows))]
                    let _ = &u.url;
                }
                _ => {}
            }
        }

        for sa in studio_actions {
            if matches!(sa, StudioAction::Close) {
                ask_close_shell = true;
            } else {
                actions.push(ShellAction::Studio(sa));
            }
        }
        if self.tab != prev_tab && prev_tab == ShellTab::Library {
            self.forget_cached_images();
        }
        if self.studio.active_monitor != prev_mon {
            let mon = self.studio.active_monitor;
            self.pad_target_pane = None;
            actions.push(ShellAction::SwitchStageMonitor(mon));
            self.show_toast(t!("shell.toast_monitor", n = mon + 1), ACCENT_HI);
        }
        if ask_close_shell && self.opening && !view.closing {
            crate::launch::shell_note("shell_ui: begin_close triggered by UI Resume / stage click");
            actions.extend(self.begin_close(studio_info));
        }

        self.last_frame = Instant::now();
        let egui_animating = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .is_some_and(|v| v.repaint_delay < Duration::from_secs(1));
        let wakeup_due = self.next_wakeup.is_some_and(|at| self.last_frame >= at);
        self.dirty = self.is_animating() || egui_animating || wakeup_due || (self.opening && self.tab != ShellTab::Layout && held_dirs != 0);
        self.has_rendered_frame = true;
        self.last_tab = self.tab;
        self.last_stage_px = stage_px;
        self.last_screen_px = screen_px;
        self.last_ppp_bits = ppp.to_bits();
        self.last_pad = pad;
        self.last_view = Some(view.clone());
        self.last_studio_info = Some(studio_info.clone());
        self.last_perf = Some(perf.clone());
        self.last_accept_input = accept_input;

        if gpu_mode {
            let shapes = self.ctx.tessellate(out.shapes, ppp);
            let layer = super::gpu_egui::EguiLayer { shapes, pixels_per_point: ppp };
            (actions, Some((layer, out.textures_delta)), stage_px)
        } else {
            self.render.resize(w as usize, h as usize);
            let mut rects = Vec::new();
            self.render.pointer_off(&mut rects);
            let cursor_icon = out.platform_output.cursor_icon;
            self.render.draw(&self.ctx, out, |_| Vec::new(), &mut rects);
            if show_cursor {
                self.render.pointer_on(&self.ctx, self.cursor, self.ppp, cursor_icon, &mut rects);
            }
            (actions, None, stage_px)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_shell(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        stage_rect: Rect,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        pad_style: Style,
        pad_connected: bool,
        cursor: Pos2,
        pointer_down: bool,
        pressed_now: bool,
        released_now: bool,
        alt_down: bool,
        studio_actions: &mut Vec<StudioAction>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        self.sparkline_focused = false;
        let ease = 1.0 - (1.0 - self.stage_t.clamp(0.0, 1.0)).powi(3);
        let bg_a = if self.stage_t >= 0.99 { 255 } else { (255.0 * ease).round() as u8 };
        let backdrop = Color32::from_rgba_unmultiplied(BG.r(), BG.g(), BG.b(), bg_a);

        // 1. Paint 4 ambient backdrop quads AROUND `stage_rect` so Layer 1 live game panes
        // inside `stage_rect` remain 100% crisp, un-dimmed, and native HDR/SDR.
        let mut clicked_mon_pill = false;
        let bg_painter = ui.ctx().layer_painter(egui::LayerId::background());
        if self.tab == ShellTab::Library {
            bg_painter.rect_filled(Rect::from_min_size(Pos2::ZERO, screen), 0.0, backdrop);
        } else {
            let sr = stage_rect;
            bg_painter.rect_filled(Rect::from_min_max(pos2(0.0, 0.0), pos2(screen.x, sr.top().max(0.0))), 0.0, backdrop);
            bg_painter.rect_filled(Rect::from_min_max(pos2(0.0, sr.bottom().min(screen.y)), pos2(screen.x, screen.y)), 0.0, backdrop);
            bg_painter.rect_filled(Rect::from_min_max(pos2(0.0, sr.top()), pos2(sr.left().max(0.0), sr.bottom())), 0.0, backdrop);
            bg_painter.rect_filled(Rect::from_min_max(pos2(sr.right().min(screen.x), sr.top()), pos2(screen.x, sr.bottom())), 0.0, backdrop);

            // Crisp stage frame bezel + non-GPU pane placeholders + hover Resume pill + multi-monitor quick switcher.
            if ease > 0.05 {
                if view.closing {
                    let scrim = Color32::from_rgba_unmultiplied(BG.r(), BG.g(), BG.b(), (245.0 * ease).round() as u8);
                    bg_painter.rect_filled(sr, 0.0, scrim);
                } else if self.tab != ShellTab::Layout && sr.width() > 60.0 && sr.height() > 40.0 {
                    for (i, slot) in self.studio.slots.iter().enumerate() {
                        if usize::from(slot.monitor) != self.studio.active_monitor {
                            continue;
                        }
                        if let Some(z) = studio_info.zoomed && z != i {
                            continue;
                        }
                        let visual = view.players.get(i).map_or(PaneVisualState::Waiting, |p| p.visual_state);
                        if visual == PaneVisualState::GpuLive {
                            continue;
                        }
                        let mapped = if studio_info.zoomed == Some(i) { sr } else { map_slot_to_stage(slot, sr) };
                        if mapped.width() < 24.0 || mapped.height() < 16.0 {
                            continue;
                        }
                        let card = mapped.shrink(2.0);
                        let fill = Color32::from_rgba_unmultiplied(16, 20, 30, (238.0 * ease).round() as u8);
                        bg_painter.rect_filled(card, 6.0, fill);
                        bg_painter.rect_stroke(card, 6.0, Stroke::new(1.0, theme::line().gamma_multiply(ease)), StrokeKind::Inside);
                        let (lbl, col) = match visual {
                            PaneVisualState::GpuLive => continue,
                            PaneVisualState::Starting => (t!("shell.pane_starting", n = i + 1), TEXT2),
                            PaneVisualState::Waiting => (t!("shell.pane_waiting", n = i + 1), TEXT3),
                            PaneVisualState::FallbackLive => (t!("shell.pane_fallback", n = i + 1), GOOD),
                            PaneVisualState::Closed => (t!("shell.pane_closed", n = i + 1), TEXT3),
                        };
                        let max_w = (card.width() - 16.0).max(20.0);
                        let mut font_px = (card.height() * 0.065).clamp(10.0, 15.0);
                        let mut gal = bg_painter.layout_no_wrap(lbl.clone(), theme::strong(font_px), col.gamma_multiply(ease));
                        if gal.size().x > max_w {
                            font_px = (font_px * (max_w / gal.size().x.max(1.0))).clamp(9.0, 15.0);
                            gal = bg_painter.layout(lbl, theme::strong(font_px), col.gamma_multiply(ease), max_w);
                        }
                        let clipped = bg_painter.with_clip_rect(card);
                        clipped.galley(card.center() - gal.size() * 0.5, gal, col.gamma_multiply(ease));
                    }
                }
                let outer_glow = ACCENT.gamma_multiply(0.18 * ease);
                let border_col = ACCENT.gamma_multiply(0.62 * ease);
                bg_painter.rect_stroke(sr.expand(4.0), CornerRadius::same(13), Stroke::new(3.0, outer_glow), StrokeKind::Outside);
                bg_painter.rect_stroke(sr.expand(1.5), CornerRadius::same(10), Stroke::new(1.8, border_col), StrokeKind::Outside);
                if !view.closing && self.tab != ShellTab::Layout && sr.width() > 180.0 {
                    if view.monitor_count > 1 {
                        // Paint monitor pills above the dimmed Inputs pane overlay so they stay
                        // legible and never get covered by the glass scrim.
                        let mon_painter = if self.tab == ShellTab::Inputs {
                            ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("shell-stage-mon-pills")))
                        } else {
                            bg_painter.clone()
                        };
                        let mut mx = sr.left() + 10.0;
                        let my = sr.top() + 10.0;
                        for m in 0..view.monitor_count {
                            let active_m = self.studio.active_monitor == m;
                            let lbl = format!("M{}", m + 1);
                            let gal = mon_painter.layout_no_wrap(lbl, theme::strong(11.0), if active_m { Color32::WHITE } else { TEXT2 });
                            let mr = Rect::from_min_size(pos2(mx, my), gal.size() + vec2(14.0, 8.0));
                            let hov_m = mr.contains(cursor) && self.pointer_visible && !egui::Popup::is_any_open(ui.ctx()) && !ui.ctx().is_pointer_over_egui();
                            if hov_m {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let hot = theme::anim(ui.ctx(), egui::Id::unique(("stage-mon-pill", m)), hov_m);
                            let fill = if active_m {
                                ACCENT
                            } else {
                                theme::mix(Color32::from_rgba_unmultiplied(18, 22, 32, 215), CARD_HI, hot * 0.7)
                            };
                            mon_painter.rect_filled(mr, 6.0, fill);
                            if active_m || hot > 0.05 {
                                let top_hi = Rect::from_min_size(mr.min + vec2(6.0, 1.0), vec2((mr.width() - 12.0).max(0.0), 1.0));
                                mon_painter.rect_filled(top_hi, 0.5, Color32::from_white_alpha(if active_m { 44 } else { (24.0 * hot) as u8 }));
                            }
                            mon_painter.rect_stroke(mr, 6.0, Stroke::new(1.0, if active_m { ACCENT_HI } else { theme::mix(theme::line_strong(), ACCENT_HI, hot * 0.6) }), StrokeKind::Inside);
                            mon_painter.galley(mr.center() - gal.size() * 0.5, gal, Color32::WHITE);
                            if pressed_now && hov_m {
                                self.studio.active_monitor = m;
                                clicked_mon_pill = true;
                            }
                            mx = mr.right() + 6.0;
                        }
                    }
                    // On `ShellTab::Inputs` the stage is an interactive drop/target canvas, so
                    // clicking panes assigns devices instead of resuming gameplay.
                    let hovered_stage = self.tab != ShellTab::Inputs
                        && sr.contains(cursor)
                        && self.pointer_visible
                        && !clicked_mon_pill
                        && !egui::Popup::is_any_open(ui.ctx())
                        && !ui.ctx().is_pointer_over_egui();
                    if hovered_stage {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let resume_t = theme::anim(ui.ctx(), egui::Id::unique("stage-resume-pill"), hovered_stage && !self.auto_zoom_pending);
                    if self.auto_zoom_pending && self.tab == ShellTab::Players {
                        let target = view.total_players.max(view.player_count).max(1);
                        let live = perf.copies.iter().filter(|c| !c.gone && c.fps >= 0.5).count();
                        let pill_bg = Color32::from_rgba_unmultiplied(18, 22, 32, (238.0 * ease) as u8);
                        let lbl = if let Some(since) = self.ready_since {
                            let pct = (since.elapsed().as_secs_f32() / AUTO_ZOOM_READY_HOLD_SECS).clamp(0.0, 1.0);
                            if live >= target {
                                t!("shell.all_ready_zoom", pct = format!("{:.0}", pct * 100.0))
                            } else {
                                t!("shell.entering_session_zoom", live = live, total = target, pct = format!("{:.0}", pct * 100.0))
                            }
                        } else {
                            t!("shell.starting_players", game = view.game_name, live = live, total = target)
                        };
                        let gal = bg_painter.layout_no_wrap(lbl, theme::strong(12.5), TEXT);
                        let pr = Rect::from_center_size(pos2(sr.center().x, sr.bottom() - 28.0), gal.size() + vec2(28.0, 16.0));
                        crate::ui::fx::shadow(&bg_painter, pr, 10.0, 18, 6, (110.0 * ease) as u8);
                        bg_painter.rect_filled(pr, 10.0, pill_bg);
                        let top_hi = Rect::from_min_size(pr.min + vec2(10.0, 1.0), vec2((pr.width() - 20.0).max(0.0), 1.0));
                        bg_painter.rect_filled(top_hi, 0.5, Color32::from_white_alpha((26.0 * ease) as u8));
                        bg_painter.rect_stroke(pr, 10.0, Stroke::new(1.2, if self.ready_since.is_some() { GOOD } else { ACCENT }), StrokeKind::Inside);
                        bg_painter.galley(pr.center() - gal.size() * 0.5, gal, TEXT);
                        if let Some(since) = self.ready_since {
                            let pct = (since.elapsed().as_secs_f32() / AUTO_ZOOM_READY_HOLD_SECS).clamp(0.0, 1.0);
                            let bar = Rect::from_min_size(pos2(pr.left() + 8.0, pr.bottom() - 3.5), vec2((pr.width() - 16.0) * pct, 2.5));
                            bg_painter.rect_filled(bar, 1.5, GOOD);
                        }
                        if pressed_now && (pr.contains(cursor) || hovered_stage) {
                            *ask_close_shell = true;
                        }
                    } else if resume_t > 0.01 {
                        let a = ease * resume_t;
                        let pill_bg = Color32::from_rgba_unmultiplied(18, 22, 32, (232.0 * a) as u8);
                        let lbl = t!("shell.click_to_resume");
                        let text_col = TEXT.gamma_multiply(a);
                        let gal = bg_painter.layout_no_wrap(lbl.into(), theme::strong(13.0), text_col);
                        let y_off = (1.0 - resume_t) * 6.0;
                        let pr = Rect::from_center_size(pos2(sr.center().x, sr.bottom() - 26.0 + y_off), gal.size() + vec2(26.0, 14.0));
                        crate::ui::fx::shadow(&bg_painter, pr, 10.0, 18, 6, (110.0 * a) as u8);
                        bg_painter.rect_filled(pr, 10.0, pill_bg);
                        let top_hi = Rect::from_min_size(pr.min + vec2(10.0, 1.0), vec2((pr.width() - 20.0).max(0.0), 1.0));
                        bg_painter.rect_filled(top_hi, 0.5, Color32::from_white_alpha((28.0 * a) as u8));
                        bg_painter.rect_stroke(pr, 10.0, Stroke::new(1.2, ACCENT.gamma_multiply(a)), StrokeKind::Inside);
                        bg_painter.galley(pr.center() - gal.size() * 0.5, gal, text_col);
                        if pressed_now && hovered_stage {
                            *ask_close_shell = true;
                        }
                    }
                }
            }
        }

        // Wait until the zoom has progressed slightly before popping full chrome panels in.
        if ease < 0.25 {
            return;
        }

        let avg_fps = average_live_fps(perf);
        let lib_count = self.app.as_ref().map_or(0, |a| a.library_count());

        // 2. Unified 52px Top Tab Bar (shared visual language with out-of-game via `shell_chrome`).
        let top_y = (ease - 1.0) * TOP_BAR_H;
        egui::Area::new(egui::Id::unique("shell-top-bar"))
            .order(egui::Order::Foreground)
            .interactable(self.opening)
            .fixed_pos(pos2(0.0, top_y))
            .show(ui.ctx(), |ui| {
                ui.multiply_opacity(ease);
                ui.set_min_size(vec2(screen.x, TOP_BAR_H));
                ui.set_max_size(vec2(screen.x, TOP_BAR_H));
                let full = Rect::from_min_size(pos2(0.0, top_y), vec2(screen.x, TOP_BAR_H));
                shell_chrome::top_bar_backdrop(ui, full, 248);
                egui::Frame::new().inner_margin(egui::Margin::symmetric(16, 0)).show(ui, |ui| {
                    ui.set_min_height(TOP_BAR_H);
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        shell_chrome::brand_header(ui, "PeerParty", true);
                        ui.add_space(10.0);

                        let mut tab_strip = shell_chrome::TabStrip::begin(ui, "shell-top-tabs");
                        for &tab in ShellTab::tabs(true) {
                            if tab == ShellTab::Layout {
                                shell_chrome::top_bar_divider(ui);
                            }
                            let active = self.tab == tab;
                            let (badge, warn_badge) = match tab {
                                ShellTab::Players if !view.invites.is_empty() => (Some(view.invites.len().to_string()), false),
                                ShellTab::Players if view.has_alerts() => (Some("!".to_string()), true),
                                ShellTab::Performance if !perf.issues.is_empty() => (Some(perf.issues.len().to_string()), true),
                                ShellTab::Library if lib_count > 0 => (Some(lib_count.to_string()), false),
                                _ => (None, false),
                            };
                            if shell_chrome::tab_pill_in_strip(ui, &mut tab_strip, Some(tab.icon()), tab.label(), badge.as_deref(), warn_badge, active).clicked() {
                                self.switch_tab(tab, false);
                            }
                        }
                        tab_strip.finish(ui);

                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if view.closing {
                                shell_chrome::status_pill(ui, t!("shell.closing_session"), Some(WARN), false);
                            } else if shell_chrome::resume_button(ui, t!("shell.resume")).clicked() {
                                *ask_close_shell = true;
                            }
                            let status = if avg_fps >= 1.0 {
                                if view.game_name.is_empty() {
                                    format!("{}P · {:.0} FPS", view.player_count, avg_fps)
                                } else {
                                    format!("{} · {}P · {:.0} FPS", view.game_name, view.player_count, avg_fps)
                                }
                            } else if view.game_name.is_empty() {
                                format!("{}P", view.player_count)
                            } else {
                                format!("{} · {}P", view.game_name, view.player_count)
                            };
                            let perf_dot = if !perf.issues.is_empty() { WARN } else { GOOD };
                            if shell_chrome::status_pill(ui, &status, Some(perf_dot), true).clicked() {
                                self.switch_tab(ShellTab::Performance, false);
                            }
                            if let Some(code) = &view.room_code {
                                if shell_chrome::status_pill(ui, &t!("shell.room_pill", code = code), Some(ACCENT_HI), true)
                                    .on_hover_text(t!("shell.copy_room_tip"))
                                    .clicked()
                                {
                                    ui.ctx().copy_text(code.clone());
                                    self.show_toast(t!("shell.room_copied", code = code), GOOD);
                                }
                            }
                        });
                    });
                });
            });

        // 3. Tab body content with subtle 130ms tab-switch cross-fade & directional micro-slide.
        let tab_t = if self.animations {
            self.tab_anim_at.map_or(1.0, |t| (t.elapsed().as_secs_f32() / TAB_TRANSITION_SECS).clamp(0.0, 1.0))
        } else {
            1.0
        };
        let tab_ease = 1.0 - (1.0 - tab_t).powi(3);
        let panel_alpha = ease * tab_ease;
        let tab_slide_x = if self.animations { self.tab_slide_dir * 14.0 * (1.0 - tab_ease) } else { 0.0 };

        match self.tab {
            ShellTab::Layout => {
                self.studio.draw_embedded(
                    ui,
                    screen,
                    stage_rect,
                    TOP_BAR_H + 10.0,
                    studio_info,
                    cursor,
                    pointer_down,
                    pressed_now,
                    released_now,
                    alt_down,
                    studio_actions,
                );
            }
            ShellTab::Library => {
                let rect = Rect::from_min_max(pos2(16.0, TOP_BAR_H + 10.0), pos2(screen.x - 16.0, screen.y - BOTTOM_BAR_H - 8.0));
                let mut confirm_close = self.confirm_close;
                let mut outcome = crate::ui::EmbeddedLibraryOutcome::default();
                egui::Area::new(egui::Id::unique("shell-library-embedded"))
                    .order(egui::Order::Middle)
                    .interactable(self.opening)
                    .fixed_pos(rect.min)
                    .show(ui.ctx(), |ui| {
                        ui.multiply_opacity(panel_alpha);
                        ui.set_min_size(rect.size());
                        ui.set_max_size(rect.size());
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(BG.r(), BG.g(), BG.b(), 242))
                            .stroke(Stroke::new(1.0, theme::line()))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(egui::Margin::same(14))
                            .show(ui, |ui| {
                                outcome = self.ensure_app().draw_library_embedded(ui, &view.game_name, view.player_count, avg_fps, &mut confirm_close);
                            });
                    });
                if self.opening {
                    self.confirm_close = confirm_close;
                    if outcome.resume {
                        *ask_close_shell = true;
                    }
                    if outcome.close_session {
                        actions.push(ShellAction::CloseSession);
                    }
                    if let Some(req) = outcome.switch_game {
                        actions.push(ShellAction::SwitchGame(req));
                    }
                }
            }
            ShellTab::Players => {
                let pad = (screen.x * 0.022).clamp(16.0, 32.0);
                let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
                let slide_x = if self.animations { 28.0 * (1.0 - ease) + tab_slide_x } else { 0.0 };
                let panel_rect = Rect::from_min_max(
                    pos2(screen.x - panel_w - pad + slide_x, TOP_BAR_H + 16.0),
                    pos2(screen.x - pad + slide_x, screen.y - BOTTOM_BAR_H - 14.0),
                );
                let mut updated_prefs = None;
                egui::Area::new(egui::Id::unique("shell-players-panel"))
                    .order(egui::Order::Middle)
                    .interactable(self.opening)
                    .fixed_pos(panel_rect.min)
                    .show(ui.ctx(), |ui| {
                        ui.multiply_opacity(panel_alpha);
                        ui.set_min_size(panel_rect.size());
                        ui.set_max_size(panel_rect.size());
                        let p = ui.painter();
                        crate::ui::fx::shadow(p, panel_rect, 14.0, 24, 8, 110);
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(SURFACE.r(), SURFACE.g(), SURFACE.b(), 248))
                            .stroke(Stroke::new(1.0, theme::line_strong()))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(egui::Margin::same(16))
                            .show(ui, |ui| {
                                let top_hi = Rect::from_min_size(panel_rect.min + vec2(14.0, 1.0), vec2((panel_rect.width() - 28.0).max(0.0), 1.0));
                                ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
                                egui::ScrollArea::vertical().id_salt("shell-players-scroll").auto_shrink([false, false]).show(ui, |ui| {
                                    updated_prefs = self.draw_players_panel(ui, view, actions, ask_close_shell);
                                });
                            });
                    });
                if self.opening && let Some((before, after)) = updated_prefs {
                    self.animations = after.effects;
                    actions.push(ShellAction::SyncPrefs(before, after));
                }
            }
            ShellTab::Settings => {
                let pad = (screen.x * 0.022).clamp(16.0, 32.0);
                let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
                let slide_x = if self.animations { 28.0 * (1.0 - ease) + tab_slide_x } else { 0.0 };
                let panel_rect = Rect::from_min_max(
                    pos2(screen.x - panel_w - pad + slide_x, TOP_BAR_H + 16.0),
                    pos2(screen.x - pad + slide_x, screen.y - BOTTOM_BAR_H - 14.0),
                );
                let mut updated_prefs = None;
                egui::Area::new(egui::Id::unique(("shell-embedded-panel", ShellTab::Settings as u8)))
                    .order(egui::Order::Middle)
                    .interactable(self.opening)
                    .fixed_pos(panel_rect.min)
                    .show(ui.ctx(), |ui| {
                        ui.multiply_opacity(panel_alpha);
                        ui.set_min_size(panel_rect.size());
                        ui.set_max_size(panel_rect.size());
                        let p = ui.painter();
                        crate::ui::fx::shadow(p, panel_rect, 14.0, 24, 8, 110);
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(SURFACE.r(), SURFACE.g(), SURFACE.b(), 248))
                            .stroke(Stroke::new(1.0, theme::line_strong()))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(egui::Margin::symmetric(16, 10))
                            .show(ui, |ui| {
                                let top_hi = Rect::from_min_size(panel_rect.min + vec2(14.0, 1.0), vec2((panel_rect.width() - 28.0).max(0.0), 1.0));
                                ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
                                updated_prefs = self.ensure_app().draw_settings_embedded(ui);
                            });
                    });
                if self.opening && let Some((before, after)) = updated_prefs {
                    self.animations = after.effects;
                    actions.push(ShellAction::SyncPrefs(before, after));
                }
            }
            _ => {
                let pad = (screen.x * 0.022).clamp(16.0, 32.0);
                let panel_w = (screen.x * 0.36).clamp(350.0, 490.0);
                let slide_x = if self.animations { 28.0 * (1.0 - ease) + tab_slide_x } else { 0.0 };
                let panel_rect = Rect::from_min_max(
                    pos2(screen.x - panel_w - pad + slide_x, TOP_BAR_H + 16.0),
                    pos2(screen.x - pad + slide_x, screen.y - BOTTOM_BAR_H - 14.0),
                );
                egui::Area::new(egui::Id::unique(("shell-side-panel", self.tab as u8)))
                    .order(egui::Order::Middle)
                    .interactable(self.opening)
                    .fixed_pos(panel_rect.min)
                    .show(ui.ctx(), |ui| {
                        ui.multiply_opacity(panel_alpha);
                        ui.set_min_size(panel_rect.size());
                        ui.set_max_size(panel_rect.size());
                        let p = ui.painter();
                        crate::ui::fx::shadow(p, panel_rect, 14.0, 24, 8, 110);
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(SURFACE.r(), SURFACE.g(), SURFACE.b(), 246))
                            .stroke(Stroke::new(1.0, theme::line_strong()))
                            .corner_radius(CornerRadius::same(14))
                            .inner_margin(egui::Margin::same(16))
                            .show(ui, |ui| {
                                let top_hi = Rect::from_min_size(panel_rect.min + vec2(14.0, 1.0), vec2((panel_rect.width() - 28.0).max(0.0), 1.0));
                                ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
                                let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
                                if self.tab == ShellTab::Inputs {
                                    // Disable drag-to-scroll on Inputs so dragging device cards vertically
                                    // never fights the list scroll.
                                    scroll = scroll.scroll_source(egui::scroll_area::ScrollSource {
                                        drag: egui::scroll_area::ScrollSource::SCROLL_BAR.drag,
                                        ..egui::scroll_area::ScrollSource::ALL
                                    });
                                }
                                scroll.show(ui, |ui| match self.tab {
                                    ShellTab::Inputs => self.draw_inputs_panel(ui, view, cursor, pressed_now, actions),
                                    ShellTab::Performance => self.draw_performance_panel(ui, view, perf, actions),
                                    _ => {}
                                });
                            });
                    });
            }
        }

        // 3b. Dimmed Live View Panes & Fluid Drag-and-Drop Overlay for `ShellTab::Inputs`.
        if self.tab == ShellTab::Inputs && !view.closing && ease > 0.05 && stage_rect.width() > 60.0 && stage_rect.height() > 40.0 {
            self.draw_inputs_stage_overlay(
                ui.ctx(),
                stage_rect,
                ease,
                studio_info,
                view,
                cursor,
                pointer_down,
                pressed_now,
                released_now,
                clicked_mon_pill,
                actions,
            );
        }

        // 4. Unified 34px Contextual Bottom Hint Bar.
        let bot_y = screen.y - BOTTOM_BAR_H * ease;
        let nav_active = widgets::nav_mode();
        let pad_hints = self.last_nav_was_pad && pad_connected;
        let spark_focused = self.sparkline_focused;
        egui::Area::new(egui::Id::unique("shell-bottom-bar"))
            .order(egui::Order::Foreground)
            .interactable(false)
            .fixed_pos(pos2(0.0, bot_y))
            .show(ui.ctx(), |ui| {
                ui.multiply_opacity(ease);
                ui.set_min_size(vec2(screen.x, BOTTOM_BAR_H));
                ui.set_max_size(vec2(screen.x, BOTTOM_BAR_H));
                let hints: Vec<(Option<Glyph>, &str, &str)> = if pad_hints && nav_active {
                    match self.tab {
                        ShellTab::Layout => vec![
                            (Some(Glyph::Dpad), "", t!("studio.pad_select")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                        ],
                        ShellTab::Library => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_return")),
                        ],
                        ShellTab::Performance if spark_focused => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_scrub")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                        ],
                        ShellTab::Inputs if self.pad_target_pane.is_some() => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_choose_screen")),
                            (Some(Glyph::South), "", t!("shell.hint_assign")),
                            (Some(Glyph::East), "", t!("common.cancel")),
                        ],
                        ShellTab::Inputs => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("shell.hint_pick_assign")),
                            (Some(Glyph::West), "", t!("shell.hint_unassign")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                        ],
                        _ => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                        ],
                    }
                } else if nav_active {
                    match self.tab {
                        ShellTab::Layout => vec![
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "R", t!("shell.hint_rotate")),
                            (None, "M", t!("shell.hint_monitor")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Library => vec![
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+F", t!("shell.hint_search")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_return")),
                        ],
                        ShellTab::Performance if spark_focused => vec![
                            (None, "←→", t!("shell.hint_scrub")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Inputs if self.selected_device.is_some() => vec![
                            (None, "←→", t!("shell.hint_choose_screen")),
                            (None, "Enter", t!("shell.hint_assign")),
                            (None, "Esc", t!("common.cancel")),
                        ],
                        ShellTab::Inputs => vec![
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("shell.hint_pick_assign")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        _ => vec![
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                    }
                } else {
                    match self.tab {
                        ShellTab::Layout => vec![
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "R", t!("shell.hint_rotate")),
                            (None, "M", t!("shell.hint_monitor")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Library => vec![
                            (None, "Ctrl+F", t!("shell.hint_search")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, t!("shell.key_click"), t!("shell.hint_inspect")),
                            (None, "Esc", t!("shell.hint_return")),
                        ],
                        ShellTab::Inputs => vec![
                            (None, t!("shell.key_drag"), t!("shell.hint_drag_assign")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        _ => vec![
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Shift+Tab", t!("shell.hint_resume")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                    }
                };
                let right = format!("PeerParty v{}", env!("CARGO_PKG_VERSION"));
                shell_chrome::bottom_hint_bar(ui, &hints, pad_style, &right);
            });

        // 5. Lightweight transient action feedback micro-toast above the bottom bar.
        self.draw_toast(ui.ctx(), screen, ease);
    }

    fn draw_toast(&mut self, ctx: &egui::Context, screen: Vec2, shell_ease: f32) {
        self.next_wakeup = None;
        let Some(toast) = &self.toast else { return };
        let age = toast.at.elapsed().as_secs_f32();
        if age >= TOAST_SHOW_SECS {
            self.toast = None;
            return;
        }
        let fade = if self.animations {
            let in_f = (age / TOAST_IN_SECS).clamp(0.0, 1.0);
            let out_f = ((TOAST_SHOW_SECS - age) / TOAST_OUT_SECS).clamp(0.0, 1.0);
            let raw = in_f.min(out_f);
            (1.0 - (1.0 - raw).powi(3)) * shell_ease
        } else {
            shell_ease
        };
        let wakeup_wait = if self.animations {
            let fade_out_at = TOAST_SHOW_SECS - TOAST_OUT_SECS;
            (age >= TOAST_IN_SECS && age < fade_out_at).then(|| Duration::from_secs_f32((fade_out_at - age).max(0.01)))
        } else {
            Some(Duration::from_secs_f32((TOAST_SHOW_SECS - age).max(0.01)))
        };
        if let Some(wait) = wakeup_wait {
            ctx.request_repaint_after(wait);
            self.next_wakeup = Some(Instant::now() + wait);
        }
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("shell-toast"));
        let p = ctx.layer_painter(layer);
        let text_col = TEXT.gamma_multiply(fade);
        let gal = p.layout(toast.text.clone(), theme::strong(12.0), text_col, (screen.x - 120.0).max(180.0));
        let w = gal.size().x + 42.0;
        let h = gal.size().y + 16.0;
        let y_off = if self.animations { (1.0 - fade) * 8.0 } else { 0.0 };
        let rect = Rect::from_center_size(pos2(screen.x * 0.5, screen.y - BOTTOM_BAR_H - 28.0 + y_off), vec2(w, h));
        crate::ui::fx::shadow(&p, rect, 10.0, 20, 6, (125.0 * fade) as u8);
        crate::ui::fx::glow(&p, rect, 10.0, toast.color.gamma_multiply(0.18 * fade), 12.0);
        p.rect_filled(rect, 10.0, CARD_HI.gamma_multiply(fade));
        let top_hi = Rect::from_min_size(rect.min + vec2(10.0, 1.0), vec2((rect.width() - 20.0).max(0.0), 1.0));
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((28.0 * fade) as u8));
        p.rect_stroke(rect, 10.0, Stroke::new(1.0, toast.color.gamma_multiply(0.50 * fade)), StrokeKind::Inside);
        Icon::Check.paint(&p, pos2(rect.left() + 16.0, rect.center().y), 13.0, toast.color.gamma_multiply(fade));
        p.galley(pos2(rect.left() + 30.0, rect.center().y - gal.size().y * 0.5), gal, text_col);
    }

    fn draw_players_panel(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) -> Option<(Prefs, Prefs)> {
        // Resolve the active local copy for Command Centre actions (`Act as`).
        let copy_count = view.copies.len().max(view.players.len()).max(1);
        if !self.active_copy_synced || self.active_copy >= copy_count {
            self.active_copy = view.focus_copy.min(copy_count - 1);
            self.active_copy_synced = true;
        }
        if view.players.get(self.active_copy).is_some_and(|p| p.gone) {
            if let Some(live_p) = view.players.iter().find(|p| !p.gone) {
                self.active_copy = live_p.index;
            }
        }
        let active_copy = self.active_copy;
        let game = view.copy_state(active_copy);
        let active_mic_muted = if !view.copies.is_empty() { !game.mic_on } else { view.voice_muted };

        // 1. Header: title, live lobby / room / game subtitle, Voice mic toggle, and Close Session.
        widgets::action_row(
            ui,
            |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if view.closing {
                    if shell_chrome::danger_button(ui, t!("shell.force_close"), true) {
                        actions.push(ShellAction::CloseSession);
                    }
                } else {
                    let lbl = if self.confirm_close { t!("shell.confirm_close_all") } else { t!("shell.close_session") };
                    if shell_chrome::danger_button(ui, lbl, self.confirm_close) {
                        if self.confirm_close {
                            actions.push(ShellAction::CloseSession);
                            self.confirm_close = false;
                            self.confirm_close_focus = false;
                        } else {
                            self.confirm_close = true;
                            self.confirm_close_focus = widgets::nav_mode();
                        }
                    }
                    if self.confirm_close {
                        let cancel = shell_chrome::pill_button_resp(ui, t!("common.cancel"), false);
                        if std::mem::take(&mut self.confirm_close_focus) {
                            cancel.request_focus();
                        }
                        if cancel.clicked() {
                            self.confirm_close = false;
                        }
                    }
                }
                let vr = shell_chrome::pill_button_resp(ui, if active_mic_muted { t!("shell.voice_muted") } else { t!("shell.voice_live") }, !active_mic_muted);
                let has_urgent = self.gamebar_tip || view.firewall.is_some() || !view.invites.is_empty();
                if !has_urgent {
                    take_panel_focus(&vr, &mut self.focus_panel, true);
                }
                if vr.clicked() {
                    actions.push(ShellAction::ToggleVoiceMute(active_copy));
                }
            },
            |ui| {
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    ui.label(RichText::new(t!("together.title")).font(theme::strong(18.0)).color(TEXT));
                    let sub = if let Some(l) = game.lobby.as_ref().filter(|l| l.kind != "photon.room") {
                        let mut s = t!("overlay.in_lobby", n = l.members.len(), max = l.max.max(l.members.len() as u32));
                        if let Some(kind) = super::ui::lobby_kind(&l.kind) {
                            s.push_str(&format!(" · {kind}"));
                        }
                        s
                    } else if let Some(l) = game.lobby.as_ref().filter(|l| l.kind == "photon.room") {
                        if l.max > 0 {
                            t!("overlay.in_room_max", code = l.id, n = l.members.len(), max = l.max)
                        } else {
                            t!("overlay.in_room", code = l.id, n = l.members.len())
                        }
                    } else {
                        t!("shell.players_sub").to_string()
                    };
                    let sub_col = if game.lobby.is_some() { GOOD } else { TEXT3 };
                    ui.add(egui::Label::new(RichText::new(sub).font(theme::font(11.5)).color(sub_col)).wrap());
                });
            },
        );
        ui.add_space(10.0);

        // 2. Urgent alerts & notices (Game Bar tip, Firewall, Unreachable LAN, Version mismatch, Layers off, Blocked Undo).
        if self.gamebar_tip {
            let mut dismissed = false;
            draw_warn_card(ui, Icon::Warning, WARN, t!("shell.gamebar_title"), t!("shell.gamebar_body"), |ui| {
                let dr = shell_chrome::pill_button_resp(ui, t!("shell.dismiss"), false);
                take_panel_focus(&dr, &mut self.focus_panel, true);
                if dr.clicked() {
                    dismissed = true;
                }
            });
            if dismissed {
                self.gamebar_tip = false;
            }
            ui.add_space(8.0);
        }

        if let Some(fw) = &view.firewall {
            let mut fix_choice = None;
            draw_warn_card(ui, Icon::Shield, WARN, &fw.title, &fw.detail, |ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                if shell_chrome::pill_button(ui, t!("overlay.fix_public"), false) {
                    fix_choice = Some(true);
                }
                let fr = shell_chrome::pill_button_resp(ui, t!("common.fix"), true);
                take_panel_focus(&fr, &mut self.focus_panel, true);
                if fr.clicked() {
                    fix_choice = Some(false);
                }
            });
            if let Some(public) = fix_choice {
                actions.push(ShellAction::FixFirewall(public));
                self.show_toast(t!("shell.firewall_fixing"), ACCENT_HI);
            }
            ui.add_space(8.0);
        }

        if let Some(n) = game.lan_unreachable.filter(|&n| n > 0) {
            draw_warn_card(ui, Icon::Warning, WARN, &t!("overlay.unreachable", n = n), t!("overlay.unreachable_detail"), |_| {});
            ui.add_space(8.0);
        }

        if game.other_version > 0 {
            draw_warn_card(ui, Icon::Warning, WARN, &super::ui::other_version_title(game), &super::ui::other_version_detail(game), |_| {});
            ui.add_space(8.0);
        }

        for layer in &game.layers_off {
            let (title, detail) = super::ui::layer_off_text(layer);
            draw_warn_card(ui, Icon::Warning, WARN, &title, &detail, |_| {});
            ui.add_space(8.0);
        }

        if let Some((ci, id, name, at)) = self.blocked_undo.clone() {
            if at.elapsed() < Duration::from_secs(30) {
                let mut undo = false;
                draw_warn_card(ui, Icon::Shield, WARN, &t!("overlay.blocked_now", name = name), t!("overlay.blocked_now_detail"), |ui| {
                    if shell_chrome::pill_button(ui, t!("overlay.undo"), true) {
                        undo = true;
                    }
                });
                if undo {
                    actions.push(ShellAction::UnblockPeer { copy_idx: ci, peer_id: id });
                    self.blocked_undo = None;
                    self.show_toast(t!("shell.peer_unblocked", name = name), GOOD);
                }
                ui.add_space(8.0);
            } else {
                self.blocked_undo = None;
            }
        }

        // 3. Invites & Room Codes across ALL local copies (only shown when non-empty).
        let mut photon_rooms: Vec<(usize, &super::ui::LobbyInfo)> = Vec::new();
        if view.copies.is_empty() {
            if let Some(l) = game.lobby.as_ref().filter(|l| l.kind == "photon.room") {
                photon_rooms.push((active_copy, l));
            }
        } else {
            for (ci, cs) in view.copies.iter().enumerate() {
                if let Some(l) = cs.lobby.as_ref().filter(|l| l.kind == "photon.room")
                    && !photon_rooms.iter().any(|(_, existing)| existing.id == l.id)
                {
                    photon_rooms.push((ci, l));
                }
            }
        }
        let show_invite_block = !game.can_invite
            && match &game.invite_block {
                Some(peerparty_protocol::ipc::InviteBlock::HostFirst) => false,
                Some(_) => true,
                None => !game.invite_note.is_empty(),
            };
        if !view.invites.is_empty() || !photon_rooms.is_empty() || show_invite_block {
            shell_chrome::section_card(ui, Some(t!("shell.invites_and_codes")), Some(Icon::Bell), |ui| {
                for (ci, l) in &photon_rooms {
                    let members: Vec<String> = l
                        .members
                        .iter()
                        .map(|(_, n, owner)| if *owner { t!("overlay.host_name", name = n) } else { n.clone() })
                        .collect();
                    let base_title = if l.max > 0 {
                        t!("overlay.in_room_max", code = l.id, n = l.members.len(), max = l.max)
                    } else {
                        t!("overlay.in_room", code = l.id, n = l.members.len())
                    };
                    let title = if view.total_players > 1 {
                        format!("P{} · {base_title}", ci + 1)
                    } else {
                        base_title
                    };
                    let mut copy_code = None;
                    let row_out = egui::Frame::new()
                        .fill(ACCENT.gamma_multiply(0.12))
                        .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.45)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            widgets::action_row(
                                ui,
                                |ui| {
                                    let cr = shell_chrome::pill_button_resp(ui, t!("overlay.copy_code"), true);
                                    take_panel_focus(&cr, &mut self.focus_panel, true);
                                    if cr.clicked() {
                                        copy_code = Some(l.id.clone());
                                    }
                                },
                                |ui| {
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        ui.add(egui::Label::new(RichText::new(title).font(theme::strong(12.5)).color(TEXT)).truncate());
                                        if !members.is_empty() {
                                            ui.add(egui::Label::new(RichText::new(members.join(", ")).font(theme::font(11.0)).color(TEXT2)).wrap());
                                        }
                                    });
                                },
                            );
                        });
                    let rr = row_out.response.rect;
                    let top_hi = Rect::from_min_size(rr.min + vec2(8.0, 1.0), vec2((rr.width() - 16.0).max(0.0), 1.0));
                    ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
                    if let Some(code) = copy_code {
                        ui.ctx().copy_text(code.clone());
                        self.show_toast(t!("shell.room_copied", code = code), GOOD);
                    }
                    ui.add_space(4.0);
                }

                for inv in &view.invites {
                    let is_code = !inv.code.is_empty();
                    let sender_name = if inv.name.is_empty() { inv.from.as_str() } else { inv.name.as_str() };
                    let base_title = if is_code {
                        t!("overlay.code_from", name = sender_name, code = inv.code)
                    } else {
                        super::ui::invite_text(sender_name, &inv.kind)
                    };
                    let title = if view.total_players > 1 {
                        format!("{base_title} → P{}", inv.copy_idx + 1)
                    } else {
                        base_title
                    };
                    let target_game = view.copy_state(inv.copy_idx);
                    let detail = if is_code {
                        t!("overlay.code_answer").to_string()
                    } else {
                        target_game
                            .peers
                            .iter()
                            .find(|p| !inv.from.is_empty() && p.id == inv.from)
                            .map_or_else(|| t!("overlay.invite_answer").to_string(), |p| peer_detail(target_game, p))
                    };
                    let row_out = egui::Frame::new()
                        .fill(GOOD.gamma_multiply(0.11))
                        .stroke(Stroke::new(1.0, GOOD.gamma_multiply(0.42)))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(egui::Margin::symmetric(10, 7))
                        .show(ui, |ui| {
                            widgets::action_row(
                                ui,
                                |ui| {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                    if shell_chrome::pill_button(ui, if is_code { t!("overlay.dismiss") } else { t!("shell.decline") }, false) {
                                        actions.push(ShellAction::DeclineInvite(inv.copy_idx, inv.seq));
                                    }
                                    let ar = shell_chrome::pill_button_resp(ui, if is_code { t!("overlay.type_code") } else { t!("shell.accept") }, true);
                                    take_panel_focus(&ar, &mut self.focus_panel, true);
                                    if ar.clicked() {
                                        actions.push(ShellAction::AcceptInvite(inv.copy_idx, inv.seq));
                                        if is_code || view.total_players <= 1 {
                                            *ask_close_shell = true;
                                        } else {
                                            self.show_toast(t!("shell.invite_accepted", n = inv.copy_idx + 1), GOOD);
                                        }
                                    }
                                },
                                |ui| {
                                    let (bar, _) = ui.allocate_exact_size(vec2(3.0, 22.0), Sense::hover());
                                    ui.painter().rect_filled(bar, 1.5, GOOD);
                                    ui.vertical(|ui| {
                                        ui.spacing_mut().item_spacing.y = 1.0;
                                        ui.add(egui::Label::new(RichText::new(title).font(theme::strong(12.5)).color(TEXT)).truncate());
                                        ui.add(egui::Label::new(RichText::new(detail).font(theme::font(10.5)).color(TEXT2)).truncate());
                                    });
                                },
                            );
                        });
                    let rr = row_out.response.rect;
                    let top_hi = Rect::from_min_size(rr.min + vec2(8.0, 1.0), vec2((rr.width() - 16.0).max(0.0), 1.0));
                    ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
                    ui.add_space(4.0);
                }

                if show_invite_block {
                    widgets::note(ui, Icon::Info, TEXT3, &game.why_no_invite());
                }
            });
            ui.add_space(8.0);
        }

        // Partition `active_game.peers` cleanly into our 4 buckets, matching `this_pc` peers
        // onto our split-screen `view.players` rows so no local player ever appears twice.
        let mut matched_peer_ids: Vec<String> = Vec::new();
        let mut player_peers: Vec<Option<&super::ui::Peer>> = Vec::with_capacity(view.players.len());
        for pl in &view.players {
            if pl.index == active_copy {
                player_peers.push(None);
                continue;
            }
            let cs = view.copies.get(pl.index);
            let found = game.peers.iter().find(|p| {
                p.this_pc
                    && !p.server
                    && !matched_peer_ids.contains(&p.id)
                    && (cs.is_some_and(|c| !c.me_ip.is_empty() && p.ip == c.me_ip)
                        || cs.is_some_and(|c| !c.me.is_empty() && p.name == c.me)
                        || p.name == pl.name)
            });
            if let Some(p) = found {
                matched_peer_ids.push(p.id.clone());
            }
            player_peers.push(found);
        }

        let extra_local_players: Vec<&super::ui::Peer> = game
            .peers
            .iter()
            .filter(|p| {
                !p.server
                    && !matched_peer_ids.contains(&p.id)
                    && (p.this_pc || p.via.is_empty() || p.via == "lan")
            })
            .collect();
        let local_servers: Vec<&super::ui::Peer> = game
            .peers
            .iter()
            .filter(|p| p.server && (p.this_pc || p.via.is_empty() || p.via == "lan"))
            .collect();
        let online_players: Vec<&super::ui::Peer> = game
            .peers
            .iter()
            .filter(|p| !p.this_pc && !p.server && (p.via == "room" || p.public()))
            .collect();
        let online_servers: Vec<&super::ui::Peer> = game
            .peers
            .iter()
            .filter(|p| p.server && !p.this_pc && (p.via == "room" || p.public()))
            .collect();

        // 4a. Local Players (Command Centre: unified P1..PN + any extra this-PC / LAN players; hidden if empty).
        if !view.players.is_empty() || !extra_local_players.is_empty() {
            shell_chrome::section_card(ui, Some(t!("shell.local_players")), Some(Icon::People), |ui| {
                let live_local_count = view.players.iter().filter(|p| !p.gone).count();
                if live_local_count > 1 {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                        ui.label(RichText::new(t!("shell.control_as")).font(theme::strong(11.0)).color(TEXT3));
                        for p in view.players.iter().filter(|p| !p.gone) {
                            let is_active = p.index == active_copy;
                            let lbl = format!("P{} {}", p.index + 1, p.name);
                            if shell_chrome::pill_button(ui, &lbl, is_active) && !is_active {
                                self.active_copy = p.index;
                                self.expanded_peer = None;
                                self.block_armed = None;
                                self.dirty = true;
                            }
                        }
                    });
                    ui.add_space(6.0);
                }

                for (pl, matched_peer) in view.players.iter().zip(player_peers.iter()) {
                    self.draw_local_player_row(ui, view, active_copy, game, pl, *matched_peer, actions, ask_close_shell);
                }

                if !extra_local_players.is_empty() {
                    if !view.players.is_empty() {
                        ui.add_space(4.0);
                        ui.label(RichText::new(t!("overlay.net_home").to_uppercase()).font(theme::strong(10.5)).color(TEXT3));
                        ui.add_space(3.0);
                    }
                    for peer in &extra_local_players {
                        self.draw_peer_row(ui, active_copy, view.total_players, game, peer, actions, ask_close_shell);
                    }
                }
            });
            ui.add_space(8.0);
        }

        // 4b. Local Servers (only shown if non-empty).
        if !local_servers.is_empty() {
            shell_chrome::section_card(ui, Some(t!("shell.local_servers")), Some(Icon::Home), |ui| {
                for peer in &local_servers {
                    self.draw_peer_row(ui, active_copy, view.total_players, game, peer, actions, ask_close_shell);
                }
            });
            ui.add_space(8.0);
        }

        // 4c. Online Players (only shown if non-empty).
        if !online_players.is_empty() {
            shell_chrome::section_card(ui, Some(t!("shell.online_players")), Some(Icon::Globe), |ui| {
                for peer in &online_players {
                    self.draw_peer_row(ui, active_copy, view.total_players, game, peer, actions, ask_close_shell);
                }
            });
            ui.add_space(8.0);
        }

        // 4d. Online Servers (only shown if non-empty).
        if !online_servers.is_empty() {
            shell_chrome::section_card(ui, Some(t!("shell.online_servers")), Some(Icon::Globe), |ui| {
                for peer in &online_servers {
                    self.draw_peer_row(ui, active_copy, view.total_players, game, peer, actions, ask_close_shell);
                }
            });
            ui.add_space(8.0);
        }

        // 5. Connection & IPs (Your IP, Internet IP, live NAT / DHT / SDK details from standalone overlay).
        let has_conn = !game.me_ip.is_empty()
            || (game.internet_on && !game.me_stand_in.is_empty() && game.me_stand_in != game.me_ip)
            || !game.internet.is_empty()
            || !game.sdks.is_empty()
            || game.lan_unreachable.is_some();
        if has_conn {
            shell_chrome::section_card(ui, Some(t!("shell.connection_ips")), Some(Icon::Link), |ui| {
                if !game.me_ip.is_empty() {
                    let ip = game.me_ip.clone();
                    widgets::action_row(
                        ui,
                        |ui| {
                            if shell_chrome::pill_button(ui, t!("overlay.copy_ip"), false) {
                                ui.ctx().copy_text(ip.clone());
                                self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                            }
                        },
                        |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.add(egui::Label::new(RichText::new(t!("overlay.your_ip", ip = game.me_ip)).font(theme::strong(12.0)).color(TEXT)).truncate());
                                ui.add(egui::Label::new(RichText::new(t!("overlay.your_ip_detail")).font(theme::font(10.5)).color(TEXT3)).wrap());
                            });
                        },
                    );
                    ui.add_space(4.0);
                }
                if game.internet_on && !game.me_stand_in.is_empty() && game.me_stand_in != game.me_ip {
                    let ip = game.me_stand_in.clone();
                    widgets::action_row(
                        ui,
                        |ui| {
                            if shell_chrome::pill_button(ui, t!("overlay.copy_ip"), false) {
                                ui.ctx().copy_text(ip.clone());
                                self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                            }
                        },
                        |ui| {
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.add(egui::Label::new(RichText::new(t!("overlay.your_internet_ip", ip = game.me_stand_in)).font(theme::strong(12.0)).color(TEXT)).truncate());
                                ui.add(egui::Label::new(RichText::new(t!("overlay.your_internet_ip_detail")).font(theme::font(10.5)).color(TEXT3)).wrap());
                            });
                        },
                    );
                    ui.add_space(4.0);
                }
                if game.internet_on {
                    for n in &game.internet {
                        let title = if n.mode == "public" {
                            t!("overlay.net_public", n = n.peers.len())
                        } else if !n.room.is_empty() {
                            format!("{} · {}", t!("overlay.net_room", n = n.peers.len()), t!("together.room_name", room = n.room))
                        } else {
                            t!("overlay.net_room", n = n.peers.len())
                        };
                        let detail = if n.online {
                            t!("overlay.net_online", nat = if n.nat.is_empty() { t!("overlay.unknown").to_string() } else { n.nat.clone() })
                        } else {
                            t!("overlay.net_looking").to_string()
                        };
                        ui.horizontal(|ui| {
                            let (dr, _) = ui.allocate_exact_size(vec2(8.0, 14.0), Sense::hover());
                            crate::ui::fx::dot(ui.painter(), dr.center(), 3.0, if n.online { GOOD } else { ACCENT_HI });
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.add(egui::Label::new(RichText::new(title).font(theme::strong(12.0)).color(TEXT)).truncate());
                                ui.add(egui::Label::new(RichText::new(detail).font(theme::font(10.5)).color(TEXT3)).wrap());
                            });
                        });
                        ui.add_space(3.0);
                    }
                }
                if !game.internet.is_empty() || !game.sdks.is_empty() {
                    let lbl = if self.conn_details_open { t!("shell.hide_details") } else { t!("overlay.details_title") };
                    if shell_chrome::pill_button(ui, lbl, self.conn_details_open) {
                        self.conn_details_open = !self.conn_details_open;
                    }
                    if self.conn_details_open {
                        ui.add_space(6.0);
                        egui::Frame::new()
                            .fill(CARD.gamma_multiply(0.85))
                            .stroke(Stroke::new(1.0, theme::line()))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                for n in &game.internet {
                                    let header = if n.mode == "public" {
                                        t!("overlay.via_public").to_string()
                                    } else if !n.room.is_empty() {
                                        format!("{} · {}", t!("overlay.via_room"), t!("together.room_name", room = n.room))
                                    } else {
                                        t!("overlay.via_room").to_string()
                                    };
                                    ui.label(RichText::new(header.to_uppercase()).font(theme::strong(10.0)).color(TEXT3));
                                    let nat = if n.nat.is_empty() { t!("overlay.unknown") } else { &n.nat };
                                    let ports = if n.port_map.is_empty() { t!("overlay.d_ports_none") } else { &n.port_map };
                                    ui.label(RichText::new(format!("{}: {nat}", t!("overlay.d_router"))).font(theme::font(11.0)).color(TEXT2));
                                    ui.label(RichText::new(format!("{}: {ports}", t!("overlay.d_ports"))).font(theme::font(11.0)).color(TEXT2));
                                    ui.label(RichText::new(format!("{}: {}", t!("overlay.d_dht"), t!("overlay.d_dht_detail", nodes = n.dht_nodes, found = n.found))).font(theme::font(11.0)).color(TEXT2));
                                    if n.blocked > 0 {
                                        ui.label(RichText::new(format!("{}: {}", t!("overlay.d_blocked"), n.blocked)).font(theme::font(11.0)).color(TEXT2));
                                    }
                                    ui.add_space(4.0);
                                }
                                if !game.sdks.is_empty() {
                                    let sdks: Vec<&str> = game.sdks.iter().map(|s| super::ui::sdk_label(s)).collect();
                                    ui.label(RichText::new(format!("{}: {}", t!("overlay.through"), sdks.join(", "))).font(theme::font(11.0)).color(TEXT2));
                                }
                                ui.add_space(2.0);
                                ui.add(egui::Label::new(RichText::new(t!("overlay.no_addresses")).font(theme::font(10.5)).color(TEXT3)).wrap());
                            });
                    }
                }
            });
        }

        // 6. Room Codes, Public Sessions, Invites & Voice, Internet Play, and Player Names (full `together.rs` cards).
        ui.add_space(14.0);
        ui.label(RichText::new(t!("shell.room_and_settings").to_uppercase()).font(theme::strong(11.0)).color(TEXT3));
        ui.add_space(6.0);
        let updated_prefs = self.ensure_app().draw_together_embedded_sections(ui);
        if let Some((msg, ok)) = self.app.as_deref_mut().and_then(App::take_embedded_snack) {
            self.show_toast(msg, if ok { GOOD } else { WARN });
        }
        ui.add_space(12.0);
        updated_prefs
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_local_player_row(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        active_copy: usize,
        active_game: &super::ui::GameState,
        pl: &ShellPlayerRow,
        matched_peer: Option<&super::ui::Peer>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let col = PLAYER_COLORS[pl.index % PLAYER_COLORS.len()];
        let is_active = pl.index == active_copy;
        let is_starting = matches!(pl.visual_state, PaneVisualState::Starting | PaneVisualState::Waiting);
        let copy_state = view.copy_state(pl.index);
        let copy_in_real_lobby = copy_state.lobby.as_ref().is_some_and(|l| l.kind != "photon.room");
        let copy_photon = copy_state.lobby.as_ref().filter(|l| l.kind == "photon.room");
        let expanded = matched_peer.is_some_and(|p| self.expanded_peer.as_deref() == Some(p.id.as_str()));

        let fill = if pl.zoomed {
            ACCENT.gamma_multiply(0.14)
        } else if is_active && view.total_players > 1 {
            col.gamma_multiply(0.08)
        } else {
            CARD_HI.gamma_multiply(0.58)
        };
        let stroke_col = if pl.zoomed {
            ACCENT.gamma_multiply(0.65)
        } else if expanded {
            ACCENT.gamma_multiply(0.55)
        } else if is_active && view.total_players > 1 {
            col.gamma_multiply(0.42)
        } else {
            theme::line()
        };

        let row_out = egui::Frame::new()
            .fill(fill)
            .stroke(Stroke::new(1.0, stroke_col))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                widgets::action_row(
                    ui,
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if !pl.gone {
                            let zr = shell_chrome::pill_button_resp(ui, if pl.zoomed { t!("shell.unzoom") } else { t!("shell.zoom") }, pl.zoomed);
                            take_panel_focus(&zr, &mut self.focus_panel, true);
                            if zr.clicked() {
                                actions.push(ShellAction::ToggleZoom(pl.index));
                            }
                            if shell_chrome::pill_button(ui, if pl.muted { t!("studio.muted") } else { t!("studio.sound") }, pl.muted) {
                                actions.push(ShellAction::ToggleMute(pl.index));
                            }
                            if let Some(peer) = matched_peer
                                && shell_chrome::pill_button(ui, if expanded { "▴" } else { t!("overlay.details") }, expanded)
                            {
                                self.expanded_peer = if expanded { None } else { Some(peer.id.clone()) };
                            }
                        }
                    },
                    |ui| {
                        let (bar, _) = ui.allocate_exact_size(vec2(3.5, 22.0), Sense::hover());
                        ui.painter().rect_filled(bar, 2.0, col);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                ui.label(RichText::new(format!("P{}", pl.index + 1)).font(theme::strong(12.5)).color(col));
                                let name = if pl.gone { t!("shell.player_closed", name = pl.name) } else { pl.name.clone() };
                                ui.add(egui::Label::new(RichText::new(name).font(theme::strong(12.5)).color(if pl.gone { TEXT3 } else { TEXT })).truncate());
                            });
                            if pl.gone {
                                ui.add(egui::Label::new(RichText::new(t!("shell.closed")).font(theme::font(10.5)).color(TEXT3)).truncate());
                            } else if is_starting {
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 5.0;
                                    widgets::spinner(ui, 10.5, col);
                                    ui.add(egui::Label::new(RichText::new(t!("studio.starting")).font(theme::font(10.5)).color(ACCENT_HI)).truncate());
                                });
                            } else {
                                let sub = if let Some(l) = copy_photon {
                                    if l.max > 0 {
                                        t!("overlay.in_room_max", code = l.id, n = l.members.len(), max = l.max)
                                    } else {
                                        t!("overlay.in_room", code = l.id, n = l.members.len())
                                    }
                                } else if let Some(l) = copy_state.lobby.as_ref().filter(|l| l.kind != "photon.room") {
                                    let mut s = t!("overlay.in_lobby", n = l.members.len(), max = l.max.max(l.members.len() as u32));
                                    if let Some(kind) = super::ui::lobby_kind(&l.kind) {
                                        s.push_str(&format!(" · {kind}"));
                                    }
                                    s
                                } else if let Some(peer) = matched_peer {
                                    peer_detail(active_game, peer)
                                } else if !copy_state.me_ip.is_empty() {
                                    copy_state.me_ip.clone()
                                } else {
                                    String::new()
                                };
                                if !sub.is_empty() {
                                    let sub_col = if copy_state.lobby.is_some() || matched_peer.is_some_and(|p| p.with_me) { GOOD } else { TEXT3 };
                                    ui.add(egui::Label::new(RichText::new(sub).font(theme::font(10.5)).color(sub_col)).truncate());
                                }
                            }
                        });
                    },
                );

                // Command Centre quick actions for this local player (send invites, join, copy/type codes).
                if !pl.gone && !is_starting {
                    let can_copy_photon = copy_photon.is_some();
                    let can_type_code = copy_state.codes && !copy_in_real_lobby;
                    let can_invite_all = copy_state.can_invite;
                    let can_peer_actions = !is_active && matched_peer.is_some();
                    if can_copy_photon || can_type_code || can_invite_all || can_peer_actions {
                        ui.add_space(5.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                            if let Some(peer) = matched_peer
                                && !is_active
                            {
                                let connect_ip = peer_connect_ip(active_game, peer);
                                if peer.with_me {
                                    if active_game.voice_in_use
                                        && shell_chrome::pill_button(ui, if peer.muted { t!("overlay.unmute") } else { t!("overlay.mute") }, peer.muted)
                                    {
                                        actions.push(ShellAction::TogglePeerMute {
                                            copy_idx: active_copy,
                                            peer_id: peer.id.clone(),
                                            on: !peer.muted,
                                        });
                                    }
                                } else if active_game.official_servers {
                                    if let Some(ip) = &connect_ip
                                        && shell_chrome::pill_button(ui, t!("overlay.copy_ip"), true)
                                    {
                                        ui.ctx().copy_text(ip.clone());
                                        self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                                    }
                                } else {
                                    if shell_chrome::pill_button(ui, t!("shell.join"), true) {
                                        actions.push(ShellAction::JoinPeer {
                                            copy_idx: active_copy,
                                            peer_id: peer.id.clone(),
                                        });
                                        if view.total_players <= 1 {
                                            *ask_close_shell = true;
                                        }
                                    }
                                    if active_game.can_invite && shell_chrome::pill_button(ui, t!("shell.invite"), false) {
                                        actions.push(ShellAction::InvitePeer {
                                            from_copy: active_copy,
                                            peer_id: peer.id.clone(),
                                        });
                                        self.show_toast(t!("shell.toast_invited", name = peer.name), GOOD);
                                    }
                                }
                            }
                            if can_invite_all && shell_chrome::pill_button(ui, t!("shell.invite_all_short"), false) {
                                actions.push(ShellAction::InviteAll(pl.index));
                                self.show_toast(t!("shell.invite_all_sent"), GOOD);
                            }
                            if let Some(l) = copy_photon
                                && shell_chrome::pill_button(ui, &format!("{} {}", t!("common.copy"), l.id), true)
                            {
                                ui.ctx().copy_text(l.id.clone());
                                self.show_toast(t!("shell.room_copied", code = l.id), GOOD);
                            }
                            if can_type_code && shell_chrome::pill_button(ui, t!("shell.type_code_short"), false) {
                                actions.push(ShellAction::PasteCode(pl.index));
                                *ask_close_shell = true;
                            }
                        });
                    }
                }

                if expanded
                    && let Some(peer) = matched_peer
                {
                    let connect_ip = peer_connect_ip(active_game, peer);
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(4.0);
                    let conn = peer.connection();
                    ui.add(egui::Label::new(RichText::new(format!("{}: {conn}", t!("overlay.connection"))).font(theme::font(11.0)).color(TEXT2)).wrap());
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                        if let Some(ip) = &connect_ip
                            && shell_chrome::pill_button(ui, &format!("{} ({ip})", t!("overlay.copy_ip")), false)
                        {
                            ui.ctx().copy_text(ip.clone());
                            self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                        }
                        if active_game.voice_in_use {
                            let lbl = if peer.muted { t!("overlay.unmute") } else { t!("overlay.mute_them") };
                            if shell_chrome::pill_button(ui, lbl, peer.muted) {
                                actions.push(ShellAction::TogglePeerMute {
                                    copy_idx: active_copy,
                                    peer_id: peer.id.clone(),
                                    on: !peer.muted,
                                });
                            }
                        }
                    });
                }
            });
        let rr = row_out.response.rect;
        let top_hi = Rect::from_min_size(rr.min + vec2(8.0, 1.0), vec2((rr.width() - 16.0).max(0.0), 1.0));
        ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(if pl.zoomed { 26 } else { 14 }));
        ui.add_space(4.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_peer_row(
        &mut self,
        ui: &mut egui::Ui,
        active_copy: usize,
        total_players: usize,
        game: &super::ui::GameState,
        peer: &super::ui::Peer,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let expanded = self.expanded_peer.as_deref() == Some(peer.id.as_str());
        let connect_ip = peer_connect_ip(game, peer);
        let detail = peer_detail(game, peer);
        let icon = if peer.server {
            Icon::Globe
        } else if peer.this_pc {
            Icon::Gamepad
        } else if peer.public() {
            Icon::Globe
        } else if peer.via == "room" {
            Icon::People
        } else {
            Icon::Home
        };
        let accent = if peer.with_me {
            GOOD
        } else if peer.public() {
            theme::VIOLET
        } else if peer.server {
            ACCENT_HI
        } else {
            TEXT2
        };

        let row_out = egui::Frame::new()
            .fill(if peer.with_me { GOOD.gamma_multiply(0.08) } else { CARD_HI.gamma_multiply(0.55) })
            .stroke(Stroke::new(1.0, if expanded { ACCENT.gamma_multiply(0.6) } else if peer.with_me { GOOD.gamma_multiply(0.35) } else { theme::line() }))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(egui::Margin::symmetric(10, 7))
            .show(ui, |ui| {
                widgets::action_row(
                    ui,
                    |ui| {
                        ui.spacing_mut().item_spacing.x = 5.0;
                        if shell_chrome::pill_button(ui, if expanded { "▴" } else { t!("overlay.details") }, expanded) {
                            self.expanded_peer = if expanded { None } else { Some(peer.id.clone()) };
                        }
                        if peer.server {
                            if !game.official_servers && shell_chrome::pill_button(ui, t!("overlay.join"), true) {
                                actions.push(ShellAction::JoinPeer { copy_idx: active_copy, peer_id: peer.id.clone() });
                                if total_players <= 1 {
                                    *ask_close_shell = true;
                                }
                            }
                        } else if peer.with_me {
                            if game.voice_in_use
                                && shell_chrome::pill_button(ui, if peer.muted { t!("overlay.unmute") } else { t!("overlay.mute") }, peer.muted)
                            {
                                actions.push(ShellAction::TogglePeerMute { copy_idx: active_copy, peer_id: peer.id.clone(), on: !peer.muted });
                            }
                        } else if game.official_servers {
                            if let Some(ip) = &connect_ip
                                && shell_chrome::pill_button(ui, t!("overlay.copy_ip"), true)
                            {
                                ui.ctx().copy_text(ip.clone());
                                self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                            }
                        } else {
                            if game.can_invite && shell_chrome::pill_button(ui, t!("shell.invite"), false) {
                                actions.push(ShellAction::InvitePeer { from_copy: active_copy, peer_id: peer.id.clone() });
                                self.show_toast(t!("shell.toast_invited", name = peer.name), GOOD);
                            }
                            if shell_chrome::pill_button(ui, t!("shell.join"), true) {
                                actions.push(ShellAction::JoinPeer { copy_idx: active_copy, peer_id: peer.id.clone() });
                                if total_players <= 1 {
                                    *ask_close_shell = true;
                                }
                            }
                        }
                    },
                    |ui| {
                        let (ir, _) = ui.allocate_exact_size(vec2(16.0, 22.0), Sense::hover());
                        icon.paint(ui.painter(), ir.center(), 13.5, accent);
                        ui.vertical(|ui| {
                            ui.spacing_mut().item_spacing.y = 1.0;
                            ui.add(egui::Label::new(RichText::new(&peer.name).font(theme::strong(12.5)).color(TEXT)).truncate());
                            ui.add(egui::Label::new(RichText::new(detail).font(theme::font(10.5)).color(if peer.with_me { GOOD } else { TEXT3 })).truncate());
                        });
                    },
                );

                if expanded {
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(4.0);
                    let mut conn = peer.connection();
                    if let Some(ping) = ping_of(game, peer) {
                        conn.push_str(&format!(" · {ping}"));
                    }
                    if let Some(ip) = ip_to_type(game, peer) {
                        conn.push_str(&t!("overlay.d_ip_to_type", ip = ip));
                    }
                    ui.add(egui::Label::new(RichText::new(format!("{}: {conn}", t!("overlay.connection"))).font(theme::font(11.0)).color(TEXT2)).wrap());
                    ui.add_space(5.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 5.0);
                        if let Some(ip) = &connect_ip
                            && shell_chrome::pill_button(ui, &format!("{} ({ip})", t!("overlay.copy_ip")), false)
                        {
                            ui.ctx().copy_text(ip.clone());
                            self.show_toast(t!("overlay.copied_ip", ip = ip), GOOD);
                        }
                        if game.voice_in_use && !peer.server {
                            let lbl = if peer.muted { t!("overlay.unmute") } else { t!("overlay.mute_them") };
                            if shell_chrome::pill_button(ui, lbl, peer.muted) {
                                actions.push(ShellAction::TogglePeerMute { copy_idx: active_copy, peer_id: peer.id.clone(), on: !peer.muted });
                            }
                        }
                        if peer.public() {
                            let armed = self.block_armed.as_ref().is_some_and(|(id, at)| id == &peer.id && at.elapsed() < Duration::from_secs(5));
                            let lbl = if armed { t!("overlay.block_again") } else { t!("overlay.block_button") };
                            if shell_chrome::danger_button(ui, lbl, armed) {
                                if armed {
                                    actions.push(ShellAction::BlockPeer { copy_idx: active_copy, peer_id: peer.id.clone() });
                                    self.block_armed = None;
                                    self.expanded_peer = None;
                                    self.blocked_undo = Some((active_copy, peer.id.clone(), peer.name.clone(), Instant::now()));
                                    self.show_toast(t!("shell.peer_blocked", name = peer.name), WARN);
                                } else {
                                    self.block_armed = Some((peer.id.clone(), Instant::now()));
                                }
                            }
                        }
                    });
                }
            });
        let rr = row_out.response.rect;
        let top_hi = Rect::from_min_size(rr.min + vec2(8.0, 1.0), vec2((rr.width() - 16.0).max(0.0), 1.0));
        ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(14));
        ui.add_space(4.0);
    }

    fn draw_inputs_panel(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        cursor: Pos2,
        pressed_now: bool,
        actions: &mut Vec<ShellAction>,
    ) {
        let count = view.total_players.max(view.player_count).max(1);
        let profiles = effective_profiles(view, count);
        let kbs: Vec<&KbmDeviceInfo> = view.kbm_devices.iter().filter(|d| d.kind == KbmKind::Keyboard).collect();
        let mice: Vec<&KbmDeviceInfo> = view.kbm_devices.iter().filter(|d| d.kind == KbmKind::Mouse).collect();
        let has_any_device = !kbs.is_empty() || !mice.is_empty() || !view.pad_devices.is_empty();
        self.inputs_any_active = view.kbm_devices.iter().any(|d| d.active)
            || view.pad_devices.iter().any(|d| d.active)
            || view.players.iter().any(|p| p.pad_pressed);
        self.focused_device = None;

        ui.label(RichText::new(t!("shell.inputs_title")).font(theme::strong(16.0)).color(TEXT));
        ui.add(egui::Label::new(RichText::new(t!("shell.inputs_sub")).font(theme::font(11.5)).color(TEXT3)).wrap());
        ui.add_space(8.0);

        // Compact quick-action toolbar: Auto, Pads Only, KB/M On/Off + multi-cursor badge.
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
            let auto_r = shell_chrome::pill_button_resp(ui, t!("input_stage.preset_auto"), false);
            if view.inputs_ready && !has_any_device {
                take_panel_focus(&auto_r, &mut self.focus_panel, true);
            }
            if auto_r.clicked() {
                actions.push(ShellAction::ApplyLivePreset(vec![InstanceInputs::auto(); count]));
                self.show_toast(t!("shell.inputs_toast_preset", preset = t!("input_stage.preset_auto")), ACCENT_HI);
            }
            if shell_chrome::pill_button(ui, t!("input_stage.preset_pads_only"), false) {
                actions.push(ShellAction::ApplyLivePreset(apply_preset_pads_only(count)));
                self.show_toast(t!("shell.inputs_toast_preset", preset = t!("input_stage.preset_pads_only")), ACCENT_HI);
            }
            if shell_chrome::pill_button(ui, if view.kbm_off { t!("shell.kbm_off") } else { t!("shell.kbm_on") }, !view.kbm_off) {
                actions.push(ShellAction::ToggleKbmOff);
            }
            if multi_mouse_in(&profiles) {
                let lbl = t!("input_stage.cursor_multi");
                let gal = ui.painter().layout_no_wrap(lbl.to_string(), theme::strong(10.5), ACCENT_HI);
                let (r, _) = ui.allocate_exact_size(gal.size() + vec2(12.0, 8.0), Sense::hover());
                ui.painter().rect_filled(r, 6.0, ACCENT.gamma_multiply(0.16));
                ui.painter().rect_stroke(r, 6.0, Stroke::new(1.0, ACCENT.gamma_multiply(0.45)), StrokeKind::Inside);
                ui.painter().galley(r.center() - gal.size() * 0.5, gal, ACCENT_HI);
            }
        });

        // Selected / controller-picked device banner.
        if let Some(sel) = self.selected_device.clone() {
            ui.add_space(8.0);
            let (_, dev_lbl) = sel.name_entry();
            let banner_txt = if self.pad_target_pane.is_some() {
                t!("shell.inputs_pad_banner", dev = dev_lbl)
            } else {
                t!("shell.inputs_select_banner", dev = dev_lbl)
            };
            let mut cancel = false;
            egui::Frame::new()
                .fill(ACCENT.gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.65)))
                .corner_radius(CornerRadius::same(R_MD))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    widgets::action_row(
                        ui,
                        |ui| {
                            if shell_chrome::pill_button(ui, t!("common.cancel"), false) {
                                cancel = true;
                            }
                        },
                        |ui| {
                            ui.add(egui::Label::new(RichText::new(banner_txt).font(theme::strong(11.5)).color(TEXT)).wrap());
                        },
                    );
                });
            if cancel {
                self.selected_device = None;
                self.pad_target_pane = None;
                self.dirty = true;
            }
        }

        ui.add_space(10.0);

        // --- Keyboards ---
        draw_inputs_section_header(ui, Icon::Keyboard, t!("input_stage.sec_keyboards"), kbs.len());
        if kbs.is_empty() {
            ui.label(RichText::new(t!("input_stage.none")).font(theme::font(11.5)).color(TEXT3));
        } else {
            for dev in &kbs {
                let sd = StageDevice::Keyboard { key: dev.key, label: dev.label.clone() };
                let owner = owner_of_device(&profiles, &sd);
                let sub = if dev.active && !dev.last_activity.is_empty() {
                    format!("{} · {}", dev.last_activity, dev.badge)
                } else {
                    dev.badge.clone()
                };
                self.draw_sidebar_device_card(ui, Icon::Keyboard, &dev.label, &sub, dev.active, owner, count, &profiles, &sd, cursor, pressed_now, actions);
            }
        }

        ui.add_space(8.0);

        // --- Mice ---
        draw_inputs_section_header(ui, Icon::Mouse, t!("input_stage.sec_mice"), mice.len());
        if mice.is_empty() {
            ui.label(RichText::new(t!("input_stage.none")).font(theme::font(11.5)).color(TEXT3));
        } else {
            for dev in &mice {
                let sd = StageDevice::Mouse { key: dev.key, label: dev.label.clone() };
                let owner = owner_of_device(&profiles, &sd);
                let sub = if dev.active && !dev.last_activity.is_empty() {
                    format!("{} · {}", dev.last_activity, dev.badge)
                } else {
                    dev.badge.clone()
                };
                self.draw_sidebar_device_card(ui, Icon::Mouse, &dev.label, &sub, dev.active, owner, count, &profiles, &sd, cursor, pressed_now, actions);
            }
        }

        ui.add_space(8.0);

        // --- Controllers ---
        draw_inputs_section_header(ui, Icon::Gamepad, t!("input_stage.sec_controllers"), view.pad_devices.len());
        if view.pad_devices.is_empty() {
            ui.label(RichText::new(t!("input_stage.none")).font(theme::font(11.5)).color(TEXT3));
        } else {
            for dev in &view.pad_devices {
                let Some(pin) = DevicePin::parse(&dev.id) else {
                    continue;
                };
                let sd = StageDevice::Pad { pin, token: dev.id.clone(), label: dev.label.clone() };
                let owner = owner_of_device(&profiles, &sd);
                self.draw_sidebar_device_card(ui, Icon::Gamepad, &dev.label, &dev.badge, dev.active, owner, count, &profiles, &sd, cursor, pressed_now, actions);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sidebar_device_card(
        &mut self,
        ui: &mut egui::Ui,
        icon: Icon,
        label: &str,
        badge: &str,
        active: bool,
        owner: Option<(usize, Option<usize>)>,
        player_count: usize,
        profiles: &[InstanceInputs],
        dev: &StageDevice,
        cursor: Pos2,
        pressed_now: bool,
        actions: &mut Vec<ShellAction>,
    ) {
        let w = ui.available_width();
        let rows = if player_count > 8 { 2 } else { 1 };
        let row_h = if rows > 1 { 64.0 } else { 52.0 };
        let (tok, _) = dev.name_entry();
        let id = ui.make_persistent_id(("shell-inputs-dev", &tok));
        let (rect, _) = ui.allocate_exact_size(vec2(w, row_h), Sense::hover());

        // Compute quick-assign P1..PN mini-button geometry up front so card-body clicks never
        // overlap or compete with the P1..PN pills under the pointer.
        let (pill_w, pill_gap, pill_font) = if player_count <= 4 {
            (24.0, 3.0, 9.5)
        } else if player_count <= 6 {
            (21.0, 2.5, 9.0)
        } else {
            (20.0, 2.0, 8.5)
        };
        let pill_h = 16.0;
        let per_row = player_count.div_ceil(rows).max(1);
        let pills_total_w = per_row as f32 * pill_w + (per_row.saturating_sub(1)) as f32 * pill_gap;
        let pills_left = rect.right() - 8.0 - pills_total_w;
        let mut pill_rects: Vec<(usize, Rect)> = Vec::with_capacity(player_count);
        let mut pointer_over_pill = false;
        for r in 0..rows {
            let row_start = r * per_row;
            let row_end = (row_start + per_row).min(player_count);
            let row_y = rect.bottom() - pill_h - 5.0 - ((rows - 1 - r) as f32) * (pill_h + 2.0);
            let mut px = rect.right() - 8.0;
            for i in (row_start..row_end).rev() {
                px -= pill_w;
                let pr = Rect::from_min_size(pos2(px, row_y), vec2(pill_w, pill_h));
                if self.pointer_visible
                    && !egui::Popup::is_any_open(ui.ctx())
                    && ui.clip_rect().intersect(pr).contains(cursor)
                {
                    pointer_over_pill = true;
                }
                pill_rects.push((i, pr));
                px -= pill_gap;
            }
        }

        let card_sense = if pointer_over_pill { Sense::hover() } else { Sense::click() };
        let resp = ui.interact(rect, id, card_sense);
        take_panel_focus(&resp, &mut self.focus_panel, true);
        let resp = if pointer_over_pill { resp } else { resp.on_hover_cursor(egui::CursorIcon::Grab) };
        let focused = widgets::is_focused(&resp);
        if focused {
            self.focused_device = Some(dev.clone());
        }
        let selected = self.selected_device.as_ref() == Some(dev);
        let dragging_this = self.input_drag.as_ref().is_some_and(|d| d.active && d.device == *dev);
        let hot = theme::anim(ui.ctx(), id.with("hot"), resp.hovered() || focused || selected);

        let p = ui.painter();
        if active {
            crate::ui::fx::glow(p, rect, 9.0, GOOD.gamma_multiply(0.28), 10.0);
        } else if selected {
            crate::ui::fx::glow(p, rect, 9.0, ACCENT.gamma_multiply(0.26), 9.0);
        }
        let bg = if dragging_this {
            CARD.gamma_multiply(0.55)
        } else if selected {
            ACCENT.gamma_multiply(0.20)
        } else {
            theme::mix(CARD, CARD_HI, hot)
        };
        let border = if active {
            GOOD
        } else if selected {
            ACCENT_HI
        } else {
            theme::mix(theme::line(), theme::line_strong(), hot)
        };
        p.rect_filled(rect, 9.0, bg);
        let top_hi = Rect::from_min_size(rect.min + vec2(9.0, 1.0), vec2((rect.width() - 18.0).max(0.0), 1.0));
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((10.0 + 14.0 * hot) as u8));
        p.rect_stroke(rect, 9.0, Stroke::new(if active || selected { 1.5 } else { 1.0 }, border), StrokeKind::Inside);

        // Subtle 6-dot drag grip on the far left that brightens on hover.
        let grip_col = theme::mix(TEXT3.gamma_multiply(0.55), TEXT, hot);
        draw_drag_grip(p, pos2(rect.left() + 10.0, rect.center().y), grip_col);

        // Device icon + Touch-to-Identify live green pulse dot.
        let icon_c = pos2(rect.left() + 28.0, rect.top() + 17.0);
        icon.paint(p, icon_c, 14.0, if active { GOOD } else if selected { ACCENT_HI } else { TEXT2 });
        if active {
            let pulse = ((ui.ctx().input(|i| i.time) * 7.0).sin() as f32 * 0.25 + 0.75).clamp(0.45, 1.0);
            crate::ui::fx::dot(p, pos2(rect.left() + 36.0, rect.top() + 10.0), 3.2 * pulse, GOOD);
        }

        // Color-coded owner pill on top-right (`P1`, `P1·2`, or `Free`).
        let (owner_text, owner_col) = match owner {
            Some((idx, Some(port))) => (format!("P{}·{}", idx + 1, port + 1), PLAYER_COLORS[idx % PLAYER_COLORS.len()]),
            Some((idx, None)) => (format!("P{}", idx + 1), PLAYER_COLORS[idx % PLAYER_COLORS.len()]),
            None => (t!("input_stage.free").to_string(), TEXT3),
        };
        let ogal = p.layout_no_wrap(owner_text, theme::strong(10.5), owner_col);
        let ow = ogal.size().x + 10.0;
        let orect = Rect::from_min_size(pos2(rect.right() - ow - 8.0, rect.top() + 7.0), vec2(ow, 17.0));
        p.rect_filled(orect, 5.0, owner_col.gamma_multiply(0.16));
        p.galley(pos2(orect.left() + 5.0, orect.center().y - ogal.size().y * 0.5), ogal, owner_col);

        // Actual hardware device name (truncated cleanly).
        let name_rect = Rect::from_min_max(
            pos2(rect.left() + 44.0, rect.top() + 5.0),
            pos2((orect.left() - 6.0).max(rect.left() + 64.0), rect.top() + 25.0),
        );
        let mut njob = egui::text::LayoutJob::simple_singleline(label.to_string(), theme::strong(12.0), TEXT);
        njob.wrap = egui::text::TextWrapping::truncate_at_width(name_rect.width());
        let ngal = p.layout_job(njob);
        p.with_clip_rect(name_rect).galley(pos2(name_rect.left(), name_rect.center().y - ngal.size().y * 0.5), ngal, TEXT);

        // Bottom-left badge + live activity readout.
        let sub_text = if active {
            if badge.is_empty() {
                format!("● {}", t!("input_stage.active"))
            } else {
                format!("● {badge}")
            }
        } else {
            badge.to_string()
        };
        let sub_col = if active { GOOD } else { TEXT3 };
        let sub_right = (pills_left - 6.0).max(rect.left() + 44.0);
        if sub_right > rect.left() + 54.0 {
            let sub_rect = Rect::from_min_max(
                pos2(rect.left() + 44.0, rect.bottom() - 22.0),
                pos2(sub_right, rect.bottom() - 4.0),
            );
            let mut sjob = egui::text::LayoutJob::simple_singleline(sub_text, theme::font(10.5), sub_col);
            sjob.wrap = egui::text::TextWrapping::truncate_at_width(sub_rect.width());
            let sgal = p.layout_job(sjob);
            p.with_clip_rect(sub_rect).galley(pos2(sub_rect.left(), sub_rect.center().y - sgal.size().y * 0.5), sgal, sub_col);
        }

        // P1..PN mini-buttons are strictly mouse-only (`Sense::hover()`, never focusable)
        // so D-pad / Left Stick / keyboard navigation steps cleanly from device card to device card.
        let mut pill_hit = false;
        let pointer_free = self.pointer_visible && !egui::Popup::is_any_open(ui.ctx());
        for (i, pr) in pill_rects {
            #[cfg(test)]
            ui.ctx().data_mut(|d| d.insert_temp(egui::Id::unique(("shell-inputs-pill", &tok, i)), pr));
            let presp = ui.interact(pr, id.with(("p", i)), Sense::hover()).on_hover_cursor(egui::CursorIcon::PointingHand);
            let phov = pointer_free && ui.clip_rect().intersect(pr).contains(cursor);
            let pcol = PLAYER_COLORS[i % PLAYER_COLORS.len()];
            let is_owner = owner.is_some_and(|(o, _)| o == i);
            let phot = theme::anim(ui.ctx(), id.with(("phot", i)), phov);
            let fill = if is_owner {
                pcol.gamma_multiply(0.36 + 0.12 * phot)
            } else {
                theme::mix(Color32::from_white_alpha(12), pcol.gamma_multiply(0.26), phot)
            };
            ui.painter().rect_filled(pr, 4.5, fill);
            if is_owner {
                ui.painter().rect_stroke(pr, 4.5, Stroke::new(1.0, pcol.gamma_multiply(0.75)), StrokeKind::Inside);
            }
            ui.painter().text(
                pr.center(),
                Align2::CENTER_CENTER,
                format!("P{}", i + 1),
                theme::strong(pill_font),
                if is_owner { pcol } else { theme::mix(TEXT3, pcol, phot) },
            );
            if pressed_now && phov {
                pill_hit = true;
                self.selected_device = None;
                self.pad_target_pane = None;
                self.dirty = true;
                if is_owner {
                    actions.push(ShellAction::UnassignInputDevice { target: i, device: dev.clone() });
                    self.show_toast(t!("shell.inputs_toast_unassigned", dev = label, n = i + 1), ACCENT_HI);
                } else {
                    let moved = owner.is_some_and(|(o, _)| o != i);
                    actions.push(ShellAction::AssignInputDevice { target: i, device: dev.clone() });
                    self.spawn_drop_ripple(i, None);
                    let msg = if moved {
                        t!("shell.inputs_toast_moved", dev = label, n = i + 1)
                    } else {
                        t!("shell.inputs_toast_assigned", dev = label, n = i + 1)
                    };
                    self.show_toast(msg, pcol);
                }
            }
            presp.on_hover_text(t!("game.input_player", n = i + 1));
        }

        // Arm smooth drag-and-drop when pressing on the visible card body (outside P1..PN pills).
        if pressed_now
            && self.pointer_visible
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.clip_rect().intersect(rect).contains(cursor)
            && !pointer_over_pill
            && self.input_drag.is_none()
        {
            self.input_drag = Some(InputDrag {
                device: dev.clone(),
                from_pane: None,
                origin: rect.center(),
                start_pos: cursor,
                ghost_pos: rect.center(),
                picked_at: None,
                active: false,
            });
            self.dirty = true;
        }

        // Card body click / controller A: pick up device.
        if !pill_hit && resp.clicked() && !dragging_this {
            if self.last_nav_was_pad || widgets::nav_mode() {
                let target = next_unassigned_pane(profiles, dev, player_count, &self.pane_rects);
                self.selected_device = Some(dev.clone());
                self.pad_target_pane = Some(target);
                ui.ctx().memory_mut(|m| {
                    if let Some(fid) = m.focused() {
                        m.surrender_focus(fid);
                    }
                });
            } else {
                self.pad_target_pane = None;
                self.selected_device = if selected { None } else { Some(dev.clone()) };
            }
            self.dirty = true;
        }

        widgets::ring(ui, &resp, 9.0);
        resp.on_hover_text(if badge.is_empty() { label.to_string() } else { format!("{label}\n{badge}") });
        ui.add_space(5.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_inputs_stage_overlay(
        &mut self,
        ctx: &egui::Context,
        stage_rect: Rect,
        ease: f32,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        cursor: Pos2,
        pointer_down: bool,
        pressed_now: bool,
        released_now: bool,
        clicked_mon_pill: bool,
        actions: &mut Vec<ShellAction>,
    ) {
        let now = Instant::now();
        let dt_s = now.saturating_duration_since(self.inputs_last_tick).as_secs_f32().clamp(0.001, 0.05);
        self.inputs_last_tick = now;

        let count = view.total_players.max(view.player_count).max(self.studio.slots.len()).max(1);
        let profiles = effective_profiles(view, count);

        // 1. Collect active-monitor pane rects.
        self.pane_rects.clear();
        for (i, slot) in self.studio.slots.iter().enumerate() {
            if i >= count {
                break;
            }
            if usize::from(slot.monitor) != self.studio.active_monitor {
                continue;
            }
            if let Some(z) = studio_info.zoomed && z != i {
                continue;
            }
            let mapped = if studio_info.zoomed == Some(i) { stage_rect } else { map_slot_to_stage(slot, stage_rect) };
            if mapped.width() >= 28.0 && mapped.height() >= 20.0 {
                self.pane_rects.push((i, mapped));
            }
        }

        // 2. Step active drag-and-drop state machine (pickup threshold, spring-lerp, release).
        if let Some(drag) = self.input_drag.as_mut() {
            if pointer_down {
                if !drag.active && cursor.distance(drag.start_pos) > INPUT_DRAG_THRESHOLD {
                    drag.active = true;
                    drag.picked_at = Some(now);
                    drag.ghost_pos = drag.origin;
                    self.selected_device = None;
                    self.pad_target_pane = None;
                }
                if drag.active {
                    if self.animations {
                        let alpha = 1.0 - (-dt_s * 24.0).exp();
                        drag.ghost_pos = pos2(
                            drag.ghost_pos.x + (cursor.x - drag.ghost_pos.x) * alpha,
                            drag.ghost_pos.y + (cursor.y - drag.ghost_pos.y) * alpha,
                        );
                    } else {
                        drag.ghost_pos = cursor;
                    }
                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    self.dirty = true;
                }
            }
            if released_now || !pointer_down {
                let finished = self.input_drag.take().expect("drag present");
                if finished.active {
                    let hit = self.pane_rects.iter().find(|(_, r)| r.contains(cursor)).copied();
                    let (_, label) = finished.device.name_entry();
                    if let Some((target, rect)) = hit {
                        if finished.from_pane != Some(target) {
                            let moved = finished.from_pane.is_some()
                                || owner_of_device(&profiles, &finished.device).is_some_and(|(o, _)| o != target);
                            actions.push(ShellAction::AssignInputDevice { target, device: finished.device });
                            let clamped = pos2(cursor.x.clamp(rect.left(), rect.right()), cursor.y.clamp(rect.top(), rect.bottom()));
                            self.spawn_drop_ripple(target, Some(clamped));
                            let msg = if moved {
                                t!("shell.inputs_toast_moved", dev = label, n = target + 1)
                            } else {
                                t!("shell.inputs_toast_assigned", dev = label, n = target + 1)
                            };
                            self.show_toast(msg, PLAYER_COLORS[target % PLAYER_COLORS.len()]);
                        }
                    } else if let Some(src) = finished.from_pane {
                        // Dragging a pinned chip off its pane into empty space unassigns it.
                        actions.push(ShellAction::UnassignInputDevice { target: src, device: finished.device });
                        self.show_toast(t!("shell.inputs_toast_unassigned", dev = label, n = src + 1), ACCENT_HI);
                    } else if self.animations {
                        // Sidebar drag missed all panes -> smooth snap-back to origin.
                        self.snap_backs.push(SnapBack {
                            device: finished.device,
                            from: finished.ghost_pos,
                            to: finished.origin,
                            started_at: now,
                        });
                    }
                    self.dirty = true;
                }
            }
        }

        // Prune expired ripples and snap-backs.
        self.drop_ripples.retain(|r| r.started_at.elapsed().as_secs_f32() < INPUT_DROP_RIPPLE_SECS);
        self.snap_backs.retain(|s| s.started_at.elapsed().as_secs_f32() < INPUT_SNAP_BACK_SECS);

        let has_active_drag = self.input_drag.as_ref().is_some_and(|d| d.active);
        let drag_dev_clone: Option<StageDevice> = self
            .input_drag
            .as_ref()
            .filter(|d| d.active)
            .map(|d| d.device.clone())
            .or_else(|| self.selected_device.clone());
        let is_targeting = has_active_drag || self.pad_target_pane.is_some() || self.selected_device.is_some();
        let pointer_free = self.pointer_visible && !clicked_mon_pill && !egui::Popup::is_any_open(ctx) && !ctx.is_pointer_over_egui();
        let hovered_drag_pane = if has_active_drag {
            self.pane_rects.iter().find(|(_, r)| r.contains(cursor)).map(|(i, _)| *i)
        } else {
            None
        };
        let hovered_select_pane = if !has_active_drag && self.selected_device.is_some() && pointer_free {
            self.pane_rects.iter().find(|(_, r)| r.contains(cursor)).map(|(i, _)| *i)
        } else {
            None
        };

        let pane_layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("shell-inputs-stage"));
        let p = ctx.layer_painter(pane_layer);
        let pulse_wave = ((ctx.input(|i| i.time) * 5.0).sin() as f32 * 0.5 + 0.5).clamp(0.0, 1.0);
        let panes_snapshot = self.pane_rects.clone();

        // 3. Draw each dimmed live view pane as an interactive drop target & device overlay.
        for (i, mapped) in panes_snapshot {
            let card = mapped.shrink(4.0);
            if card.width() < 24.0 || card.height() < 20.0 {
                continue;
            }
            let col = PLAYER_COLORS[i % PLAYER_COLORS.len()];
            let prof = profiles.get(i).cloned().unwrap_or_else(InstanceInputs::auto);
            let pname = view.players.get(i).map_or_else(|| t!("game.input_player", n = i + 1), |pl| pl.name.clone());
            let is_target_pane = hovered_drag_pane == Some(i)
                || self.pad_target_pane == Some(i)
                || hovered_select_pane == Some(i);
            let ripple_boost = self
                .drop_ripples
                .iter()
                .filter(|r| r.pane == i)
                .map(|r| (1.0 - (r.started_at.elapsed().as_secs_f32() / INPUT_DROP_RIPPLE_SECS).clamp(0.0, 1.0)).powi(2))
                .fold(0.0f32, f32::max);

            // Dark glass scrim: ~112 on hovered target, ~180 on non-hovered during drag/target, ~150 normally.
            let base_alpha = if is_target_pane {
                112.0
            } else if is_targeting {
                180.0
            } else {
                150.0
            };
            let scrim = Color32::from_rgba_unmultiplied(12, 16, 24, (base_alpha * ease).round() as u8);
            p.rect_filled(card, 10.0, scrim);

            // Animated pulsing halo when targeted or right after drop.
            if is_target_pane {
                let halo_a = (0.28 + 0.16 * pulse_wave) * ease;
                crate::ui::fx::glow(&p, card, 10.0, col.gamma_multiply(halo_a), 14.0);
            } else if ripple_boost > 0.02 {
                crate::ui::fx::glow(&p, card, 10.0, col.gamma_multiply(0.36 * ripple_boost * ease), 14.0);
            }
            let border_w = if is_target_pane { 2.4 } else if ripple_boost > 0.05 { 2.0 } else { 1.4 };
            let border_col = if is_target_pane {
                col.gamma_multiply(ease)
            } else {
                col.gamma_multiply((0.58 + 0.35 * ripple_boost) * ease)
            };
            p.rect_stroke(card, 10.0, Stroke::new(border_w, border_col), StrokeKind::Inside);

            let clip = p.with_clip_rect(card);
            let pad_in = 10.0;
            // Offset the top-left pane header below the multi-monitor M1/M2 pills when present.
            let mon_pills_right = stage_rect.left() + view.monitor_count as f32 * 38.0 + 16.0;
            let mon_header_offset = if view.monitor_count > 1 && card.top() < stage_rect.top() + 34.0 && card.left() < mon_pills_right {
                28.0
            } else {
                0.0
            };
            let header_y = card.top() + pad_in + mon_header_offset;
            let mut interactive_hit = false;

            // --- Pane Header: P{n} pill + player name + status pill + right-aligned Auto / Watch mini-pills ---
            let watch_on = prof.mode == InstanceInputMode::WatchOnly;
            let show_reset = !prof.is_auto();
            let mut right_x = card.right() - pad_in;

            // Watch toggle mini-pill.
            let w_lbl = t!("shell.inputs_watch_short");
            let w_col = if watch_on { WARN } else { TEXT2 };
            let w_gal = clip.layout_no_wrap(w_lbl.to_string(), theme::strong(10.5), w_col);
            let w_rect = Rect::from_min_size(pos2(right_x - w_gal.size().x - 12.0, header_y), vec2(w_gal.size().x + 12.0, 20.0));
            let w_hov = !has_active_drag && w_rect.contains(cursor) && pointer_free;
            if w_hov {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            clip.rect_filled(w_rect, 5.0, if watch_on { WARN.gamma_multiply(0.24) } else if w_hov { CARD_HI } else { Color32::from_white_alpha(14) });
            if watch_on {
                clip.rect_stroke(w_rect, 5.0, Stroke::new(1.0, WARN.gamma_multiply(0.65)), StrokeKind::Inside);
            }
            clip.galley(w_rect.center() - w_gal.size() * 0.5, w_gal, w_col);
            if pressed_now && w_hov {
                interactive_hit = true;
                let mut next_prof = prof.clone();
                next_prof.mode = if watch_on { InstanceInputMode::Custom } else { InstanceInputMode::WatchOnly };
                actions.push(ShellAction::SetLiveProfile { target: i, profile: next_prof });
                if !watch_on {
                    self.show_toast(t!("shell.inputs_toast_watch", n = i + 1), WARN);
                }
            }
            right_x = w_rect.left() - 5.0;

            // Reset to Auto mini-pill (shown when customized).
            if show_reset {
                let a_lbl = t!("input_stage.preset_auto");
                let a_gal = clip.layout_no_wrap(a_lbl.to_string(), theme::strong(10.5), TEXT2);
                let a_rect = Rect::from_min_size(pos2(right_x - a_gal.size().x - 12.0, header_y), vec2(a_gal.size().x + 12.0, 20.0));
                let a_hov = !has_active_drag && a_rect.contains(cursor) && pointer_free;
                if a_hov {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                }
                clip.rect_filled(a_rect, 5.0, if a_hov { CARD_HI } else { Color32::from_white_alpha(14) });
                clip.galley(a_rect.center() - a_gal.size() * 0.5, a_gal, if a_hov { TEXT } else { TEXT2 });
                if pressed_now && a_hov {
                    interactive_hit = true;
                    actions.push(ShellAction::SetLiveProfile { target: i, profile: InstanceInputs::auto() });
                    self.show_toast(t!("shell.inputs_toast_reset", n = i + 1), ACCENT_HI);
                }
                right_x = a_rect.left() - 6.0;
            }

            // Left side of header: P{n} pill + player name + status pill.
            let p_tag = format!("P{}", i + 1);
            let p_gal = clip.layout_no_wrap(p_tag, theme::strong(11.5), Color32::WHITE);
            let p_rect = Rect::from_min_size(pos2(card.left() + pad_in, header_y), vec2(p_gal.size().x + 12.0, 20.0));
            clip.rect_filled(p_rect, 6.0, col);
            clip.galley(p_rect.center() - p_gal.size() * 0.5, p_gal, Color32::WHITE);

            let mut hx = p_rect.right() + 7.0;
            if watch_on || prof.is_auto() {
                let (st_txt, st_col) = if watch_on {
                    (t!("input_stage.watch_only"), WARN)
                } else {
                    (t!("input_stage.preset_auto"), ACCENT_HI)
                };
                let st_gal = clip.layout_no_wrap(st_txt.to_string(), theme::strong(10.0), st_col);
                let st_w = st_gal.size().x + 10.0;
                if right_x - hx > st_w + 46.0 {
                    let name_max = (right_x - hx - st_w - 8.0).max(20.0);
                    let mut nj = egui::text::LayoutJob::simple_singleline(pname, theme::strong(12.5), TEXT);
                    nj.wrap = egui::text::TextWrapping::truncate_at_width(name_max);
                    let ng = clip.layout_job(nj);
                    let nw = ng.size().x.min(name_max);
                    clip.galley(pos2(hx, header_y + (20.0 - ng.size().y) * 0.5), ng, TEXT);
                    hx += nw + 6.0;
                    let st_r = Rect::from_min_size(pos2(hx, header_y + 1.5), vec2(st_w, 17.0));
                    clip.rect_filled(st_r, 5.0, st_col.gamma_multiply(0.18));
                    clip.galley(st_r.center() - st_gal.size() * 0.5, st_gal, st_col);
                }
            } else if right_x > hx + 20.0 {
                let mut nj = egui::text::LayoutJob::simple_singleline(pname, theme::strong(12.5), TEXT);
                nj.wrap = egui::text::TextWrapping::truncate_at_width(right_x - hx);
                let ng = clip.layout_job(nj);
                clip.galley(pos2(hx, header_y + (20.0 - ng.size().y) * 0.5), ng, TEXT);
            }

            // --- Assigned Device Chips inside the dimmed pane ---
            let mut chips: Vec<PaneChip> = Vec::new();
            if !watch_on {
                // Keyboard chip
                match prof.keyboard {
                    KbmDeviceBinding::Pinned(key) => {
                        let (lbl, active) = kbm_info_for(key, KbmKind::Keyboard, &view.kbm_devices);
                        chips.push(PaneChip {
                            icon: Icon::Keyboard,
                            label: lbl.clone(),
                            active,
                            accent: col,
                            pinned_dev: Some(StageDevice::Keyboard { key, label: lbl }),
                        });
                    }
                    KbmDeviceBinding::Shared if !view.kbm_off && view.kbm_player == Some(i) => {
                        chips.push(PaneChip {
                            icon: Icon::Keyboard,
                            label: t!("input_stage.kb_shared").to_string(),
                            active: view.kbm_devices.iter().any(|d| d.kind == KbmKind::Keyboard && d.active),
                            accent: TEXT2,
                            pinned_dev: None,
                        });
                    }
                    _ => {}
                }
                // Mouse chip
                match prof.mouse {
                    KbmDeviceBinding::Pinned(key) => {
                        let (lbl, active) = kbm_info_for(key, KbmKind::Mouse, &view.kbm_devices);
                        chips.push(PaneChip {
                            icon: Icon::Mouse,
                            label: lbl.clone(),
                            active,
                            accent: col,
                            pinned_dev: Some(StageDevice::Mouse { key, label: lbl }),
                        });
                    }
                    KbmDeviceBinding::Shared if !view.kbm_off && view.kbm_player == Some(i) => {
                        chips.push(PaneChip {
                            icon: Icon::Mouse,
                            label: t!("input_stage.mouse_shared").to_string(),
                            active: view.kbm_devices.iter().any(|d| d.kind == KbmKind::Mouse && d.active),
                            accent: TEXT2,
                            pinned_dev: None,
                        });
                    }
                    _ => {}
                }
                // Controller chip(s)
                let multi_pad = prof.pads.len() > 1;
                let pad_pressed = view.players.get(i).is_some_and(|pl| pl.pad_pressed);
                for (port_idx, binding) in prof.pads.iter().enumerate() {
                    match binding {
                        PadPortBinding::Pinned(pin) => {
                            let tok = pin.to_token();
                            let (raw_lbl, active) = match view.pad_devices.iter().find(|d| d.id == tok) {
                                Some(dev) => (dev.label.clone(), dev.active || pad_pressed),
                                None => (tok.clone(), pad_pressed),
                            };
                            let lbl = if multi_pad {
                                format!("{} · {raw_lbl}", t!("input_stage.port", n = port_idx + 1))
                            } else {
                                raw_lbl.clone()
                            };
                            chips.push(PaneChip {
                                icon: Icon::Gamepad,
                                label: lbl,
                                active,
                                accent: col,
                                pinned_dev: Some(StageDevice::Pad { pin: *pin, token: tok, label: raw_lbl }),
                            });
                        }
                        PadPortBinding::Auto | PadPortBinding::AnyPad => {
                            if let Some(name) = view.seated_pads.get(i).and_then(|v| v.get(port_idx)).filter(|s| !s.is_empty()) {
                                let lbl = if multi_pad {
                                    format!("{} · {name}", t!("input_stage.port", n = port_idx + 1))
                                } else {
                                    name.clone()
                                };
                                let dev_active = view
                                    .pad_devices
                                    .iter()
                                    .find(|d| d.label == *name)
                                    .is_some_and(|d| d.active);
                                chips.push(PaneChip {
                                    icon: Icon::Gamepad,
                                    label: lbl,
                                    active: dev_active || pad_pressed,
                                    accent: GOOD,
                                    pinned_dev: None,
                                });
                            }
                        }
                    }
                }
            }

            let chips_top = header_y + 28.0;
            let chips_bottom = card.bottom() - if is_target_pane { 44.0 } else { 14.0 };
            let avail_w = (card.width() - pad_in * 2.0).max(40.0);
            let avail_h = (chips_bottom - chips_top).max(28.0);

            if watch_on {
                let w_gal = clip.layout_no_wrap(t!("input_stage.watch_only").to_string(), theme::font(13.0), TEXT3);
                clip.galley(pos2(card.center().x - w_gal.size().x * 0.5, ((chips_top + chips_bottom) * 0.5 - w_gal.size().y * 0.5).max(chips_top + 4.0)), w_gal, TEXT3);
            } else if chips.is_empty() {
                let drop_scale = ((avail_w.min(avail_h * 1.6) - 180.0) / 360.0).clamp(0.0, 1.0);
                let drop_h = 30.0 + 10.0 * drop_scale;
                let drop_w = avail_w.min(190.0 + 60.0 * drop_scale);
                let drop_r = Rect::from_center_size(pos2(card.center().x, ((chips_top + chips_bottom) * 0.5).max(chips_top + drop_h * 0.5)), vec2(drop_w, drop_h));
                draw_dashed_pill(&clip, drop_r, 9.0, if is_target_pane { col } else { TEXT3.gamma_multiply(0.65) });
                clip.text(drop_r.center(), Align2::CENTER_CENTER, t!("shell.inputs_drop_here"), theme::strong(12.0 + 2.5 * drop_scale), if is_target_pane { TEXT } else { TEXT2 });
            } else {
                // Dynamically scale chip typography, icon, and padding to the live pane size,
                // laying chips out in centered horizontal wrapped rows when 2+ fit comfortably
                // side-by-side (`avail_w >= 320`) or falling back to a centered vertical stack.
                let size_basis = avail_w.min(avail_h * 1.6);
                let scale = ((size_basis - 180.0) / 360.0).clamp(0.0, 1.0);
                let mut chip_font = 11.5 + 5.5 * scale;
                let mut chip_icon = 13.0 + 7.0 * scale;
                let mut chip_h = 28.0 + 16.0 * scale;
                let mut chip_pad_x = 10.0 + 6.0 * scale;
                let mut chip_gap = 6.0 + 4.0 * scale;

                let measure_widths = |font_sz: f32, icon_sz: f32, pad_x: f32| -> Vec<(f32, f32)> {
                    chips
                        .iter()
                        .map(|chip| {
                            let removable = chip.pinned_dev.is_some();
                            let dot_w = if chip.active { icon_sz * 0.65 } else { 0.0 };
                            let x_w = if removable { icon_sz * 1.15 + 4.0 } else { 0.0 };
                            let extra_w = pad_x * 2.0 + icon_sz + 8.0 + dot_w + x_w;
                            let nat_w = clip.layout_no_wrap(chip.label.clone(), theme::strong(font_sz), TEXT).size().x;
                            ((nat_w + extra_w).min(avail_w), extra_w)
                        })
                        .collect()
                };

                let mut measured = measure_widths(chip_font, chip_icon, chip_pad_x);
                let ideal_ws: Vec<f32> = measured.iter().map(|(w, _)| *w).collect();
                let mut rows = layout_pane_chips(&ideal_ws, avail_w, chip_gap);
                let auto_hint_h = if prof.is_auto() { 20.0 } else { 0.0 };
                let rows_h = |n: usize, ch: f32, gap: f32| -> f32 {
                    n as f32 * ch + (n.saturating_sub(1)) as f32 * gap
                };
                let needed_h = rows_h(rows.len(), chip_h, chip_gap) + auto_hint_h;
                if needed_h > avail_h && chip_h > 26.0 {
                    let shrink = ((avail_h - auto_hint_h).max(26.0) / rows_h(rows.len(), chip_h, chip_gap).max(1.0)).clamp(0.55, 1.0);
                    chip_h = (chip_h * shrink).max(26.0);
                    chip_font = (chip_font * shrink).max(11.0);
                    chip_icon = (chip_icon * shrink).max(12.5);
                    chip_pad_x = (chip_pad_x * shrink).max(9.0);
                    chip_gap = (chip_gap * shrink).max(5.0);
                    measured = measure_widths(chip_font, chip_icon, chip_pad_x);
                    let ws2: Vec<f32> = measured.iter().map(|(w, _)| *w).collect();
                    rows = layout_pane_chips(&ws2, avail_w, chip_gap);
                }

                let total_block_h = rows_h(rows.len(), chip_h, chip_gap) + auto_hint_h;
                let mut cy = (chips_top + (avail_h - total_block_h).max(0.0) * 0.5).max(chips_top);
                let chip_radius = (chip_h * 0.26).clamp(7.0, 11.0);
                let dot_r = (chip_icon * 0.21).clamp(2.6, 4.0);
                let x_btn_w = (chip_icon * 1.15).clamp(17.0, 24.0);

                for row in &rows {
                    if cy + chip_h > chips_bottom + 2.0 {
                        break;
                    }
                    let row_w: f32 = row.iter().map(|(_, w)| *w).sum::<f32>() + (row.len().saturating_sub(1)) as f32 * chip_gap;
                    let mut cx = (card.center().x - row_w * 0.5).max(card.left() + pad_in);
                    for &(idx, cw) in row {
                        let chip = &chips[idx];
                        let extra_w = measured[idx].1;
                        let removable = chip.pinned_dev.is_some();
                        let text_max = (cw - extra_w).max(24.0);
                        let mut cjob = egui::text::LayoutJob::simple_singleline(chip.label.clone(), theme::strong(chip_font), TEXT);
                        cjob.wrap = egui::text::TextWrapping::truncate_at_width(text_max);
                        let cgal = clip.layout_job(cjob);
                        let cr = Rect::from_min_size(pos2(cx, cy), vec2(cw, chip_h));
                        let x_rect = removable.then(|| Rect::from_min_size(pos2(cr.right() - x_btn_w - 4.0, cr.top() + 3.0), vec2(x_btn_w, (chip_h - 6.0).max(16.0))));
                        let x_hov = x_rect.is_some_and(|xr| !has_active_drag && xr.contains(cursor) && pointer_free);
                        let chip_hov = removable && !x_hov && !has_active_drag && cr.contains(cursor) && pointer_free;
                        if x_hov {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        } else if chip_hov {
                            ctx.set_cursor_icon(egui::CursorIcon::Grab);
                        }
                        let fill = Color32::from_rgba_unmultiplied(24, 30, 44, (232.0 * ease).round() as u8);
                        let stroke = if chip.active {
                            GOOD.gamma_multiply(0.90)
                        } else if chip_hov {
                            col
                        } else if removable {
                            chip.accent.gamma_multiply(0.62)
                        } else {
                            theme::line_strong()
                        };
                        clip.rect_filled(cr, chip_radius, fill);
                        clip.rect_stroke(cr, chip_radius, Stroke::new(1.15, stroke), StrokeKind::Inside);

                        let mut tx = cr.left() + chip_pad_x + chip_icon * 0.5;
                        chip.icon.paint(&clip, pos2(tx, cr.center().y), chip_icon, if chip.active { GOOD } else { chip.accent });
                        tx += chip_icon * 0.5 + 8.0;
                        if chip.active {
                            crate::ui::fx::dot(&clip, pos2(tx + dot_r, cr.center().y), dot_r, GOOD);
                            tx += chip_icon * 0.65;
                        }
                        clip.galley(pos2(tx, cr.center().y - cgal.size().y * 0.5), cgal, TEXT);

                        if let Some(xr) = x_rect {
                            if x_hov {
                                clip.rect_filled(xr, 5.0, Color32::from_white_alpha(26));
                            }
                            clip.text(xr.center(), Align2::CENTER_CENTER, "×", theme::strong((chip_font * 0.95).clamp(11.5, 16.0)), if x_hov { TEXT } else { TEXT3 });
                            if pressed_now && x_hov {
                                interactive_hit = true;
                                if let Some(ref pdev) = chip.pinned_dev {
                                    let (_, dlabel) = pdev.name_entry();
                                    actions.push(ShellAction::UnassignInputDevice { target: i, device: pdev.clone() });
                                    self.show_toast(t!("shell.inputs_toast_unassigned", dev = dlabel, n = i + 1), ACCENT_HI);
                                }
                            }
                        }
                        if pressed_now && chip_hov && self.input_drag.is_none() {
                            interactive_hit = true;
                            if let Some(ref pdev) = chip.pinned_dev {
                                self.input_drag = Some(InputDrag {
                                    device: pdev.clone(),
                                    from_pane: Some(i),
                                    origin: cr.center(),
                                    start_pos: cursor,
                                    ghost_pos: cr.center(),
                                    picked_at: None,
                                    active: false,
                                });
                                self.dirty = true;
                            }
                        }

                        cx += cw + chip_gap;
                    }
                    cy += chip_h + chip_gap;
                }
                if prof.is_auto() && cy + 16.0 <= chips_bottom {
                    let tag = t!("shell.inputs_auto_pin");
                    let tgal = clip.layout_no_wrap(tag.to_string(), theme::font((chip_font * 0.78).clamp(10.5, 13.0)), TEXT3);
                    clip.galley(pos2(card.center().x - tgal.size().x * 0.5, cy + 2.0), tgal, TEXT3);
                }
            }

            // --- Bottom floating target callout ("+ Assign to P{n}" / "⇄ Move to P{n}") ---
            if is_target_pane && let Some(ref dev) = drag_dev_clone {
                let is_move = owner_of_device(&profiles, dev).is_some_and(|(o, _)| o != i);
                let callout = if is_move {
                    t!("shell.inputs_move_to", n = i + 1)
                } else {
                    t!("shell.inputs_assign_to", n = i + 1)
                };
                let cgal = clip.layout_no_wrap(callout, theme::strong(12.0), Color32::WHITE);
                let cr = Rect::from_center_size(pos2(card.center().x, card.bottom() - 22.0), cgal.size() + vec2(22.0, 12.0));
                crate::ui::fx::shadow(&clip, cr, 8.0, 16, 4, (110.0 * ease) as u8);
                clip.rect_filled(cr, 8.0, col);
                clip.galley(cr.center() - cgal.size() * 0.5, cgal, Color32::WHITE);
            }

            // Click-to-assign on pane body when a device is selected.
            if pressed_now && !interactive_hit && !has_active_drag && card.contains(cursor) && pointer_free {
                if let Some(dev) = self.selected_device.take() {
                    let (_, label) = dev.name_entry();
                    let moved = owner_of_device(&profiles, &dev).is_some_and(|(o, _)| o != i);
                    actions.push(ShellAction::AssignInputDevice { target: i, device: dev });
                    self.spawn_drop_ripple(i, Some(cursor));
                    let msg = if moved {
                        t!("shell.inputs_toast_moved", dev = label, n = i + 1)
                    } else {
                        t!("shell.inputs_toast_assigned", dev = label, n = i + 1)
                    };
                    self.show_toast(msg, col);
                    self.pad_target_pane = None;
                    self.dirty = true;
                }
            }
        }

        // 4. Foreground FX layer: expanding drop ripples, snap-back ghosts, and active drag ghost card.
        let fx_layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("shell-inputs-fx"));
        let fx_p = ctx.layer_painter(fx_layer);

        for rip in &self.drop_ripples {
            let t = (rip.started_at.elapsed().as_secs_f32() / INPUT_DROP_RIPPLE_SECS).clamp(0.0, 1.0);
            let rease = 1.0 - (1.0 - t).powi(3);
            let radius = 14.0 + 72.0 * rease;
            let alpha = (1.0 - t).powi(2) * ease;
            fx_p.circle_stroke(rip.center, radius, Stroke::new(2.5 * (1.0 - t * 0.5), rip.color.gamma_multiply(alpha)));
            fx_p.circle_filled(rip.center, radius * 0.45, rip.color.gamma_multiply(0.16 * alpha));
        }

        for sb in &self.snap_backs {
            let t = (sb.started_at.elapsed().as_secs_f32() / INPUT_SNAP_BACK_SECS).clamp(0.0, 1.0);
            let sease = 1.0 - (1.0 - t).powi(3);
            let pos = pos2(sb.from.x + (sb.to.x - sb.from.x) * sease, sb.from.y + (sb.to.y - sb.from.y) * sease);
            let fade = (1.0 - t) * ease;
            draw_drag_ghost_card(&fx_p, pos, &sb.device, None, false, 1.0 - 0.08 * t, fade);
        }

        if let Some(drag) = self.input_drag.as_ref().filter(|d| d.active) {
            let pick_t = if self.animations {
                drag.picked_at.map_or(1.0, |at| (at.elapsed().as_secs_f32() / INPUT_DRAG_PICKUP_SECS).clamp(0.0, 1.0))
            } else {
                1.0
            };
            let pick_scale = 0.92 + 0.08 * (1.0 - (1.0 - pick_t).powi(3));
            let is_move = drag.from_pane.is_some()
                || hovered_drag_pane.is_some_and(|h| owner_of_device(&profiles, &drag.device).is_some_and(|(o, _)| o != h));
            let badge = match hovered_drag_pane {
                Some(h) if drag.from_pane != Some(h) => {
                    let prefix = if is_move { "⇄" } else { "→" };
                    Some((format!("{prefix} P{}", h + 1), PLAYER_COLORS[h % PLAYER_COLORS.len()]))
                }
                None if drag.from_pane.is_some() => Some((t!("shell.inputs_unassign").to_string(), WARN)),
                _ => None,
            };
            draw_drag_ghost_card(&fx_p, drag.ghost_pos, &drag.device, badge.as_ref().map(|(s, c)| (s.as_str(), *c)), true, pick_scale, ease);
        }
    }

    fn draw_performance_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, perf: &PerfSnapshot, actions: &mut Vec<ShellAction>) {
        ui.label(RichText::new(t!("shell.perf_title")).font(theme::strong(16.0)).color(TEXT));
        ui.label(RichText::new(t!("shell.perf_sub")).font(theme::font(11.5)).color(TEXT3));
        ui.add_space(10.0);

        // 1. Diagnostic Issue Callouts.
        if !perf.issues.is_empty() {
            for issue in &perf.issues {
                let col = match issue.severity {
                    IssueSeverity::Warning => WARN,
                    IssueSeverity::Info => ACCENT_HI,
                };
                let is_out = egui::Frame::new()
                    .fill(col.gamma_multiply(0.14))
                    .stroke(Stroke::new(1.0, col.gamma_multiply(0.65)))
                    .corner_radius(CornerRadius::same(R_MD))
                    .inner_margin(egui::Margin { left: 14, right: 10, top: 10, bottom: 10 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&issue.title).font(theme::strong(12.5)).color(col));
                        ui.add(egui::Label::new(RichText::new(&issue.detail).font(theme::font(11.5)).color(TEXT)).wrap());
                    });
                let ir = is_out.response.rect;
                let p = ui.painter();
                let bar = Rect::from_min_size(ir.min + vec2(1.0, 6.0), vec2(3.0, (ir.height() - 12.0).max(4.0)));
                p.rect_filled(bar, 1.5, col);
                let ihi = Rect::from_min_size(ir.min + vec2(R_MD as f32, 1.0), vec2((ir.width() - 2.0 * R_MD as f32).max(0.0), 1.0));
                p.rect_filled(ihi, 0.5, Color32::from_white_alpha(20));
                ui.add_space(5.0);
            }
        } else {
            let ok_out = egui::Frame::new()
                .fill(GOOD.gamma_multiply(0.12))
                .stroke(Stroke::new(1.0, GOOD.gamma_multiply(0.45)))
                .corner_radius(CornerRadius::same(R_MD))
                .inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 8 })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(t!("shell.perf_all_good")).font(theme::strong(12.0)).color(GOOD)).wrap());
                });
            let okr = ok_out.response.rect;
            let p = ui.painter();
            let bar = Rect::from_min_size(okr.min + vec2(1.0, 6.0), vec2(3.0, (okr.height() - 12.0).max(4.0)));
            p.rect_filled(bar, 1.5, GOOD);
            let okhi = Rect::from_min_size(okr.min + vec2(R_MD as f32, 1.0), vec2((okr.width() - 2.0 * R_MD as f32).max(0.0), 1.0));
            p.rect_filled(okhi, 0.5, Color32::from_white_alpha(20));
            ui.add_space(8.0);
        }

        // 2. System & GPU memory summary.
        let sys = &perf.system;
        let sys_hdr = t!("shell.sys_header", cores = sys.logical_cores, hz = sys.target_hz);
        shell_chrome::section_card(ui, Some(&sys_hdr), Some(Icon::Bolt), |ui| {
            if sys.vram_budget_mib > 0 {
                let frac = (sys.vram_used_mib as f32 / sys.vram_budget_mib as f32).clamp(0.0, 1.0);
                let col = if frac > 0.92 { theme::BAD } else if frac > 0.82 { WARN } else { ACCENT };
                shell_chrome::meter_bar(ui, t!("shell.gpu_vram"), &format!("{} / {} MiB", sys.vram_used_mib, sys.vram_budget_mib), frac, col);
            }
            if sys.ram_total_mib > 0 {
                let frac = (sys.ram_used_mib as f32 / sys.ram_total_mib as f32).clamp(0.0, 1.0);
                let col = if frac > 0.92 { theme::BAD } else if frac > 0.82 { WARN } else { ACCENT_HI };
                shell_chrome::meter_bar(ui, t!("shell.sys_ram"), &format!("{} / {} MiB", sys.ram_used_mib, sys.ram_total_mib), frac, col);
            }
        });
        ui.add_space(8.0);

        // 3. Per-copy live FPS, frame time, sparkline, CPU, threads, RAM, and capture mode.
        let target_fps = if view.fps_cap > 0 {
            f32::from(view.fps_cap)
        } else {
            let hz = sys.target_hz.max(30) as f32;
            match view.sync {
                StudioSync::Half => hz * 0.5,
                StudioSync::Third => hz / 3.0,
                _ => hz,
            }
        };
        shell_chrome::section_card(ui, Some(t!("shell.per_player_telemetry")), Some(Icon::Sliders), |ui| {
            for c in &perf.copies {
                let col = PLAYER_COLORS[c.index % PLAYER_COLORS.len()];
                widgets::action_row(
                    ui,
                    |ui| {
                        ui.label(RichText::new(c.capture.label()).font(theme::font(11.0)).color(TEXT3));
                    },
                    |ui| {
                        ui.label(RichText::new(format!("P{}", c.index + 1)).font(theme::strong(12.5)).color(col));
                        let (fps_str, fps_col) = if c.gone {
                            (t!("shell.closed").to_string(), TEXT3)
                        } else if c.fps >= 0.5 {
                            let fc = if c.fps < target_fps * 0.65 {
                                theme::BAD
                            } else if c.fps < target_fps * 0.85 {
                                WARN
                            } else if c.fps >= target_fps * 0.90 {
                                GOOD
                            } else {
                                TEXT
                            };
                            (format!("{:.0} FPS ({:.1} ms)", c.fps, c.frame_ms), fc)
                        } else {
                            (t!("studio.starting").to_string(), ACCENT_HI)
                        };
                        ui.label(RichText::new(fps_str).font(theme::strong(12.0)).color(fps_col));
                    },
                );
                if !c.gone {
                    ui.add_space(2.0);
                    let sr = shell_chrome::sparkline(ui, &c.fps_history, target_fps, super::perf::SAMPLE_SECS, col, 30.0);
                    if c.fps_history.len() >= 2 {
                        take_panel_focus(&sr, &mut self.focus_panel, false);
                    }
                    if widgets::is_focused(&sr) {
                        self.sparkline_focused = true;
                    }
                    ui.add_space(2.0);
                    let api_str = if c.api.is_empty() { String::new() } else { format!(" · {}", c.api.to_uppercase()) };
                    let vp_str = if c.viewport.0 > 0 { format!(" · {}×{}", c.viewport.0, c.viewport.1) } else { String::new() };
                    let tel = t!(
                        "shell.copy_telemetry",
                        cpu = format!("{:.1}", c.cpu_pct),
                        threads = c.threads,
                        ram = c.ram_mib,
                        mon = c.monitor + 1
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{tel}{api_str}{vp_str}"))
                                .font(theme::font(11.0))
                                .color(TEXT2),
                        )
                        .truncate(),
                    );
                }
                ui.add_space(6.0);
            }
        });
        ui.add_space(8.0);

        // 4. Live Pacing & Quality Controls.
        shell_chrome::section_card(ui, Some(t!("shell.live_pacing")), Some(Icon::Brush), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t!("shell.vsync")).font(theme::font(11.5)).color(TEXT2));
                for (lbl, mode) in [(t!("shell.vsync_full"), StudioSync::Full), ("1/2", StudioSync::Half), ("1/3", StudioSync::Third), (t!("common.off"), StudioSync::Off)] {
                    let r = shell_chrome::pill_button_resp(ui, lbl, view.sync == mode);
                    // Don't auto-scroll to Section 4 on tab entry so diagnostics and sparklines stay visible.
                    take_panel_focus(&r, &mut self.focus_panel, false);
                    if r.clicked() {
                        actions.push(ShellAction::SetSync(mode));
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t!("shell.fps_cap")).font(theme::font(11.5)).color(TEXT2));
                for (lbl, cap) in [(t!("shell.fps_auto"), 0u16), ("30", 30), ("45", 45), ("60", 60), ("120", 120)] {
                    if shell_chrome::pill_button(ui, lbl, view.fps_cap == cap) {
                        actions.push(ShellAction::SetFpsCap(cap));
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t!("shell.scale")).font(theme::font(11.5)).color(TEXT2));
                for pct in [100u8, 85, 75, 65] {
                    if shell_chrome::pill_button(ui, &format!("{pct}%"), view.render_scale == pct) {
                        actions.push(ShellAction::SetRenderScale(pct));
                    }
                }
                if shell_chrome::pill_button(ui, if view.upscale { t!("shell.cas_on") } else { t!("shell.cas_off") }, view.upscale) {
                    actions.push(ShellAction::SetUpscale(!view.upscale));
                }
            });
        });
    }
}

fn take_panel_focus(resp: &egui::Response, flag: &mut bool, scroll: bool) {
    if std::mem::take(flag) {
        resp.request_focus();
        if scroll {
            resp.scroll_to_me(Some(egui::Align::Center));
        }
    }
}

fn average_live_fps(perf: &PerfSnapshot) -> f32 {
    let mut sum = 0.0f32;
    let mut n = 0usize;
    for c in &perf.copies {
        if !c.gone && c.fps >= 0.5 {
            sum += c.fps;
            n += 1;
        }
    }
    if n == 0 { 0.0 } else { sum / n as f32 }
}

fn draw_gpu_cursor(ctx: &egui::Context, tip: Pos2, icon: egui::CursorIcon) {
    let shapes = super::render::cursor_shapes(tip, icon);
    if shapes.is_empty() {
        return;
    }
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Debug, egui::Id::unique("shell-gpu-cursor")));
    p.extend(shapes);
}

struct PaneChip {
    icon: Icon,
    label: String,
    active: bool,
    accent: Color32,
    pinned_dev: Option<StageDevice>,
}

fn effective_profiles(view: &ShellSessionView, count: usize) -> Vec<InstanceInputs> {
    let mut out = view.profiles.clone();
    out.resize_with(count, InstanceInputs::auto);
    out
}

fn owner_of_device(profiles: &[InstanceInputs], dev: &StageDevice) -> Option<(usize, Option<usize>)> {
    match dev {
        StageDevice::Keyboard { key, .. } => profiles
            .iter()
            .position(|p| p.keyboard == KbmDeviceBinding::Pinned(*key))
            .map(|i| (i, None)),
        StageDevice::Mouse { key, .. } => profiles
            .iter()
            .position(|p| p.mouse == KbmDeviceBinding::Pinned(*key))
            .map(|i| (i, None)),
        StageDevice::Pad { pin, .. } => {
            for (i, p) in profiles.iter().enumerate() {
                if let Some(port) = p.pads.iter().position(|b| *b == PadPortBinding::Pinned(*pin)) {
                    return Some((i, Some(port)));
                }
            }
            None
        }
    }
}

fn next_unassigned_pane(profiles: &[InstanceInputs], dev: &StageDevice, count: usize, pane_rects: &[(usize, Rect)]) -> usize {
    let total = count.max(1);
    let cur_owner = owner_of_device(profiles, dev).map(|(i, _)| i);
    let candidates: Vec<usize> = if !pane_rects.is_empty() {
        pane_rects.iter().map(|&(i, _)| i).collect()
    } else {
        (0..total).collect()
    };
    for &i in &candidates {
        if cur_owner == Some(i) {
            continue;
        }
        let Some(p) = profiles.get(i) else { return i };
        if p.mode == InstanceInputMode::WatchOnly {
            continue;
        }
        let free_for_kind = match dev {
            StageDevice::Keyboard { .. } => !matches!(p.keyboard, KbmDeviceBinding::Pinned(_)),
            StageDevice::Mouse { .. } => !matches!(p.mouse, KbmDeviceBinding::Pinned(_)),
            StageDevice::Pad { .. } => !p.pads.iter().any(|b| matches!(b, PadPortBinding::Pinned(_))),
        };
        if free_for_kind {
            return i;
        }
    }
    if let Some(o) = cur_owner
        && let Some(pos) = candidates.iter().position(|&i| i == o)
    {
        return candidates[(pos + 1) % candidates.len()];
    }
    candidates.first().copied().unwrap_or(0)
}

fn step_target_pane(current: usize, dir: u32, pane_rects: &[(usize, Rect)], count: usize) -> usize {
    let total = count.max(1);
    if pane_rects.len() == 1 {
        return pane_rects[0].0;
    }
    if pane_rects.len() >= 2 {
        let cur_idx = if pane_rects.iter().any(|(i, _)| *i == current) {
            current
        } else {
            pane_rects[0].0
        };
        if let Some((_, cur_r)) = pane_rects.iter().find(|(i, _)| *i == cur_idx) {
            let c = cur_r.center();
            let want_vec = if dir & super::pad::RIGHT != 0 {
                vec2(1.0, 0.0)
            } else if dir & super::pad::LEFT != 0 {
                vec2(-1.0, 0.0)
            } else if dir & super::pad::DOWN != 0 {
                vec2(0.0, 1.0)
            } else {
                vec2(0.0, -1.0)
            };
            let mut best: Option<(usize, f32)> = None;
            for &(idx, r) in pane_rects {
                if idx == cur_idx {
                    continue;
                }
                let d = r.center() - c;
                let primary = d.x * want_vec.x + d.y * want_vec.y;
                if primary <= 4.0 {
                    continue;
                }
                let cross = (d.x * want_vec.y - d.y * want_vec.x).abs();
                let score = primary + cross * 2.2;
                if best.is_none_or(|(_, b)| score < b) {
                    best = Some((idx, score));
                }
            }
            if let Some((idx, _)) = best {
                return idx;
            }
            if let Some(pos) = pane_rects.iter().position(|(i, _)| *i == cur_idx) {
                let next_pos = if dir & (super::pad::RIGHT | super::pad::DOWN) != 0 {
                    (pos + 1) % pane_rects.len()
                } else {
                    (pos + pane_rects.len() - 1) % pane_rects.len()
                };
                return pane_rects[next_pos].0;
            }
        }
    }
    if dir & (super::pad::RIGHT | super::pad::DOWN) != 0 {
        (current + 1) % total
    } else {
        (current + total - 1) % total
    }
}

fn kbm_info_for(key: u64, kind: KbmKind, kbm: &[KbmDeviceInfo]) -> (String, bool) {
    if let Some(dev) = kbm.iter().find(|d| d.key == key && d.kind == kind) {
        return (dev.label.clone(), dev.active);
    }
    let short = &format!("{key:016x}")[..4];
    let fallback = match kind {
        KbmKind::Keyboard => format!("Keyboard #{short}"),
        KbmKind::Mouse => format!("Mouse #{short}"),
    };
    (fallback, false)
}

fn draw_inputs_section_header(ui: &mut egui::Ui, icon: Icon, label: &str, count: usize) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (ir, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
        icon.paint(ui.painter(), ir.center(), 12.5, TEXT3);
        ui.label(RichText::new(label.to_uppercase()).font(theme::strong(10.5)).color(TEXT3));
        let badge = format!("{count}");
        let gal = ui.painter().layout_no_wrap(badge, theme::strong(9.5), TEXT2);
        let (br, _) = ui.allocate_exact_size(vec2(gal.size().x + 8.0, 15.0), Sense::hover());
        ui.painter().rect_filled(br, 4.0, Color32::from_white_alpha(12));
        ui.painter().galley(br.center() - gal.size() * 0.5, gal, TEXT2);
    });
    ui.add_space(4.0);
}

fn draw_drag_grip(p: &egui::Painter, center: Pos2, color: Color32) {
    let dx = 2.4;
    let dy = 3.8;
    for row in [-1.0, 0.0, 1.0] {
        for col in [-0.5, 0.5] {
            p.circle_filled(center + vec2(col * dx * 2.0, row * dy), 1.15, color);
        }
    }
}

fn draw_dashed_pill(p: &egui::Painter, rect: Rect, radius: f32, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(18, 24, 36, 120);
    p.rect_filled(rect, radius, bg);
    let st = Stroke::new(1.1, color);
    let dash = 6.0;
    let gap = 4.0;
    let step = dash + gap;
    let mut x = rect.left() + radius;
    while x < rect.right() - radius {
        let x2 = (x + dash).min(rect.right() - radius);
        p.line_segment([pos2(x, rect.top()), pos2(x2, rect.top())], st);
        p.line_segment([pos2(x, rect.bottom()), pos2(x2, rect.bottom())], st);
        x += step;
    }
    let mut y = rect.top() + radius;
    while y < rect.bottom() - radius {
        let y2 = (y + dash).min(rect.bottom() - radius);
        p.line_segment([pos2(rect.left(), y), pos2(rect.left(), y2)], st);
        p.line_segment([pos2(rect.right(), y), pos2(rect.right(), y2)], st);
        y += step;
    }
}

fn draw_drag_ghost_card(
    p: &egui::Painter,
    center: Pos2,
    dev: &StageDevice,
    badge: Option<(&str, Color32)>,
    show_glow: bool,
    scale: f32,
    alpha: f32,
) {
    let (icon, label) = match dev {
        StageDevice::Keyboard { label, .. } => (Icon::Keyboard, label.as_str()),
        StageDevice::Mouse { label, .. } => (Icon::Mouse, label.as_str()),
        StageDevice::Pad { label, .. } => (Icon::Gamepad, label.as_str()),
    };
    let accent = badge.map_or(ACCENT_HI, |(_, c)| c);
    let text_col = TEXT.gamma_multiply(alpha);
    let ngal = p.layout_no_wrap(label.to_string(), theme::strong(12.0), text_col);
    let badge_gal = badge.map(|(txt, c)| (p.layout_no_wrap(txt.to_string(), theme::strong(11.0), Color32::WHITE.gamma_multiply(alpha)), c));
    let badge_w = badge_gal.as_ref().map_or(0.0, |(g, _)| g.size().x + 18.0);
    let w = (36.0 + ngal.size().x.min(180.0) + badge_w + 14.0) * scale;
    let h = 34.0 * scale;
    let rect = Rect::from_center_size(center, vec2(w, h));
    if show_glow {
        crate::ui::fx::shadow(p, rect, 10.0, 26, 8, (150.0 * alpha) as u8);
        crate::ui::fx::glow(p, rect, 10.0, accent.gamma_multiply(0.28 * alpha), 12.0);
    }
    p.rect_filled(rect, 10.0, CARD_HI.gamma_multiply(alpha));
    p.rect_stroke(rect, 10.0, Stroke::new(1.5, accent.gamma_multiply(0.9 * alpha)), StrokeKind::Inside);
    icon.paint(p, pos2(rect.left() + 18.0 * scale, rect.center().y), 14.0 * scale, accent.gamma_multiply(alpha));
    let text_clip = Rect::from_min_max(
        pos2(rect.left() + 32.0 * scale, rect.top()),
        pos2((rect.right() - badge_w - 8.0).max(rect.left() + 48.0), rect.bottom()),
    );
    p.with_clip_rect(text_clip).galley(pos2(text_clip.left(), rect.center().y - ngal.size().y * 0.5), ngal, text_col);
    if let Some((bgal, bcol)) = badge_gal {
        let bw = bgal.size().x + 12.0;
        let br = Rect::from_min_size(pos2(rect.right() - bw - 6.0, rect.center().y - 10.0), vec2(bw, 20.0));
        p.rect_filled(br, 6.0, bcol.gamma_multiply(alpha));
        p.galley(br.center() - bgal.size() * 0.5, bgal, Color32::WHITE.gamma_multiply(alpha));
    }
}

/// Arranges dimmed-pane device chips into centered horizontal wrapped rows when the pane
/// is wide enough (`avail_w >= 320.0`) and at least two chips fit side-by-side comfortably;
/// otherwise falls back to a centered vertical stack (1 chip per row).
fn layout_pane_chips(widths: &[f32], avail_w: f32, gap: f32) -> Vec<Vec<(usize, f32)>> {
    if widths.is_empty() {
        return Vec::new();
    }
    let use_horizontal = avail_w >= 320.0 && widths.len() >= 2 && widths[0] + gap + widths[1] <= avail_w;
    if !use_horizontal {
        return widths.iter().enumerate().map(|(idx, &w)| vec![(idx, w.min(avail_w))]).collect();
    }
    let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
    let mut cur: Vec<(usize, f32)> = Vec::new();
    let mut cur_w = 0.0f32;
    for (idx, &raw_w) in widths.iter().enumerate() {
        let w = raw_w.min(avail_w);
        let needed = if cur.is_empty() { w } else { cur_w + gap + w };
        if !cur.is_empty() && needed > avail_w {
            rows.push(cur);
            cur = vec![(idx, w)];
            cur_w = w;
        } else {
            cur.push((idx, w));
            cur_w = needed;
        }
    }
    if !cur.is_empty() {
        rows.push(cur);
    }
    rows
}

fn draw_warn_card(ui: &mut egui::Ui, icon: Icon, color: Color32, title: &str, body: &str, right: impl FnOnce(&mut egui::Ui)) {
    let out = egui::Frame::new()
        .fill(color.gamma_multiply(0.13))
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.55)))
        .corner_radius(CornerRadius::same(R_MD))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            widgets::action_row(
                ui,
                right,
                |ui| {
                    let (ir, _) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::hover());
                    icon.paint(ui.painter(), ir.center(), 13.5, color);
                    ui.add(egui::Label::new(RichText::new(title).font(theme::strong(12.0)).color(color)).wrap());
                },
            );
            if !body.is_empty() {
                ui.add_space(2.0);
                ui.add(egui::Label::new(RichText::new(body).font(theme::font(11.0)).color(TEXT2)).wrap());
            }
        });
    let r = out.response.rect;
    let top_hi = Rect::from_min_size(r.min + vec2(R_MD as f32, 1.0), vec2((r.width() - 2.0 * R_MD as f32).max(0.0), 1.0));
    ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
}

fn ping_of(game: &super::ui::GameState, p: &super::ui::Peer) -> Option<String> {
    if !(p.public() || p.via == "room") {
        return None;
    }
    let (_, rtt, _, _, v6) = game.internet.iter().flat_map(|n| &n.peers).find(|x| x.0 == p.name)?;
    let ping = t!("overlay.d_ping", ms = (*rtt)?);
    Some(if *v6 { t!("overlay.d_ipv6", ping = ping) } else { ping })
}

fn ip_to_type(game: &super::ui::GameState, p: &super::ui::Peer) -> Option<String> {
    let (.., address, _) = game.internet.iter().flat_map(|n| &n.peers).find(|x| x.0 == p.name)?;
    (!address.is_empty() && address != "hidden").then(|| address.clone())
}

fn peer_connect_ip(game: &super::ui::GameState, p: &super::ui::Peer) -> Option<String> {
    p.shown_ip().or_else(|| ip_to_type(game, p))
}

fn peer_detail(game: &super::ui::GameState, p: &super::ui::Peer) -> String {
    let mut parts = vec![if p.server {
        t!("overlay.dedicated_server").to_string()
    } else if p.with_me {
        t!("overlay.in_your_lobby").to_string()
    } else if p.status.is_empty() {
        t!("overlay.playing").to_string()
    } else {
        p.status.clone()
    }];
    if p.public() {
        parts.push(t!("overlay.public_player").to_string());
        parts.extend(ip_to_type(game, p));
    } else if p.via == "room" {
        parts.push(t!("overlay.your_room").to_string());
        parts.extend(ip_to_type(game, p));
    } else if let Some(ip) = p.shown_ip() {
        parts.push(ip);
    }
    parts.extend(ping_of(game, p));
    if !p.same_build && !p.server {
        parts.push(t!("overlay.other_version").to_string());
    }
    parts.join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_rect_lerps_cleanly_between_fullscreen_and_framed_modes() {
        let screen = vec2(1920.0, 1080.0);
        let full = compute_stage_rect(screen, ShellTab::Players, 0.0);
        assert_eq!(full, Rect::from_min_size(Pos2::ZERO, screen));

        let inputs = compute_stage_rect(screen, ShellTab::Inputs, 1.0);
        assert!(inputs.left() > 0.0 && inputs.top() > TOP_BAR_H);
        assert!(inputs.width() < screen.x * 0.70 && inputs.width() > screen.x * 0.45);
        // Preserves 16:9 monitor aspect ratio accurately.
        let ratio = inputs.width() / inputs.height();
        assert!((ratio - 16.0 / 9.0).abs() < 0.02, "ratio={ratio}");

        let players = compute_stage_rect(screen, ShellTab::Players, 1.0);
        let settings = compute_stage_rect(screen, ShellTab::Settings, 1.0);
        assert_eq!(players, settings, "Players and Settings share the generous right-side panel geometry");
        assert!(players.width() < inputs.width(), "Players/Settings give a wider right panel than compact Inputs");

        let layout = compute_stage_rect(screen, ShellTab::Layout, 1.0);
        assert!(layout.width() > inputs.width(), "Layout tab should give a wider hero stage than side-panel tabs");
        assert!(layout.top() >= TOP_BAR_H + 60.0);

        let mid = compute_stage_rect(screen, ShellTab::Players, 0.5);
        assert!(mid.width() < full.width() && mid.width() > players.width());
    }

    #[test]
    fn shell_ui_renders_all_six_unified_tabs_and_animates_open_close() {
        let mut shell = ShellUi::new(true);
        let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
        shell.open(ShellTab::Performance, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, Some((600, 400)), 0, true);
        assert!(shell.is_visible());
        assert_eq!(shell.stage_t, 1.0);
        assert_eq!(shell.cursor, pos2(600.0, 400.0));

        let info = StudioInfo {
            screen: (1920, 1080),
            monitor_count: 2,
            players: vec![],
            keyboard: Some(0),
            zoomed: None,
            sync: StudioSync::Full,
            pictures: vec![None],
        };
        let view = ShellSessionView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            monitor_count: 2,
            render_scale: 100,
            upscale: true,
            ..Default::default()
        };
        let perf = PerfSnapshot::default();
        assert_eq!(ShellTab::tabs(true).len(), 6);
        for &tab in ShellTab::tabs(true) {
            shell.tab = tab;
            let (_, layer, stage_px) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
            assert!(layer.is_some(), "tab {tab:?} should emit a GPU layer");
            assert!(stage_px.is_some(), "tab {tab:?} should emit a stage rect");
            if let Some((_, mut td)) = layer {
                td.clear();
            }
        }
        let close_actions = shell.begin_close(&info);
        assert!(close_actions.iter().any(|a| matches!(a, ShellAction::Resume)));
        assert!(!shell.is_visible());
    }

    #[test]
    fn players_tab_renders_live_session_overlay_features_and_room_settings() {
        crate::i18n::set("en");
        let mut shell = ShellUi::new(true);
        let slots = vec![
            PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.0, 0.0, 0.5, 1.0)),
            PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.5, 0.0, 0.5, 1.0)),
        ];
        shell.open(ShellTab::Players, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, Some((900, 400)), 0, true);
        let info = StudioInfo {
            screen: (1920, 1080),
            monitor_count: 1,
            players: vec![],
            keyboard: Some(0),
            zoomed: None,
            sync: StudioSync::Full,
            pictures: vec![None, None],
        };
        let mut game = super::super::ui::GameState::from_json(&serde_json::json!({
            "t": "state",
            "me": {"id": "p1", "name": "Alice", "ip": "10.240.0.1"},
            "peers": [
                {"id": "lan1", "name": "Casey", "status": "In lobby", "with_me": false, "ip": "192.168.1.25", "same_build": true, "via": "lan"},
                {"id": "pub1", "name": "Morgan", "status": "Playing", "with_me": false, "same_build": true, "via": "public", "fp": "ABCD-1234"},
                {"id": "srv1", "name": "Frontier Dedicated", "status": "", "with_me": false, "ip": "192.168.1.50", "server": true, "via": "lan"}
            ],
            "lobby": {"id": "ROOM9", "kind": "photon.room", "max": 4, "members": [{"id": "p1", "name": "Alice", "owner": true}]},
            "can_invite": true,
            "codes": true,
            "sdks": ["Steam", "Photon"],
            "internet": [{"mode": "public", "online": true, "nat": "hole-punch friendly", "dht_nodes": 24, "found": 1, "peers": [{"name": "Morgan", "rtt_ms": 32, "ipv6": true}]}]
        }));
        game.voice_in_use = true;
        let view = ShellSessionView {
            game_name: "Starlight Co-op".into(),
            player_count: 2,
            total_players: 2,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "Alice".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    monitor: 0,
                    input_label: "Keyboard + Mouse".into(),
                    has_pad: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "Bob".into(),
                    gone: false,
                    visual_state: PaneVisualState::Starting,
                    muted: true,
                    zoomed: false,
                    monitor: 0,
                    input_label: "Controller".into(),
                    has_pad: true,
                    pad_pressed: false,
                },
            ],
            invites: vec![
                ShellInviteRow {
                    copy_idx: 0,
                    seq: 1,
                    from: "lan1".into(),
                    name: "Casey".into(),
                    kind: "invited you".into(),
                    code: String::new(),
                },
                ShellInviteRow {
                    copy_idx: 1,
                    seq: 2,
                    from: "pub1".into(),
                    name: "Morgan".into(),
                    kind: String::new(),
                    code: "XY77".into(),
                },
            ],
            game,
            firewall: Some(super::super::ui::Firewall {
                title: "Windows Firewall blocks game.exe".into(),
                detail: "Other players can't connect to you.".into(),
            }),
            monitor_count: 1,
            render_scale: 100,
            upscale: true,
            ..Default::default()
        };
        assert!(view.has_alerts());
        let perf = PerfSnapshot::default();
        let (_, layer, stage_px) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
        assert!(layer.is_some());
        assert!(stage_px.is_some());
        if let Some((_, mut td)) = layer {
            td.clear();
        }
    }

    #[test]
    fn players_tab_command_centre_deduplicates_local_peers_and_tracks_multi_copy_alerts() {
        crate::i18n::set("en");
        let mut shell = ShellUi::new(true);
        let slots = vec![
            PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.0, 0.0, 0.5, 1.0)),
            PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.5, 0.0, 0.5, 1.0)),
        ];
        shell.open(ShellTab::Players, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, Some((900, 400)), 0, true);
        let info = StudioInfo {
            screen: (1920, 1080),
            monitor_count: 1,
            players: vec![],
            keyboard: Some(0),
            zoomed: None,
            sync: StudioSync::Full,
            pictures: vec![None, None],
        };
        let copy0 = super::super::ui::GameState::from_json(&serde_json::json!({
            "t": "state",
            "me": {"id": "p1", "name": "Timber", "ip": "10.251.9.41"},
            "peers": [
                {"id": "p2_peer", "name": "Timber2", "status": "In menu", "with_me": false, "ip": "10.251.9.42", "this_pc": true, "same_build": true, "via": "lan"},
                {"id": "osrv1", "name": "Cloud Arena", "status": "", "with_me": false, "server": true, "via": "public", "fp": "CAFE-BEEF"}
            ],
            "can_invite": true,
            "codes": true
        }));
        let mut copy1 = super::super::ui::GameState::from_json(&serde_json::json!({
            "t": "state",
            "me": {"id": "p2", "name": "Timber2", "ip": "10.251.9.42"},
            "peers": [
                {"id": "p1_peer", "name": "Timber", "status": "In lobby", "with_me": false, "ip": "10.251.9.41", "this_pc": true, "same_build": true, "via": "lan"}
            ],
            "lobby": {"id": "ABCD", "kind": "photon.room", "max": 4, "members": [{"id": "p2", "name": "Timber2", "owner": true}]},
            "codes": true
        }));
        copy1.other_version = 1;
        let view = ShellSessionView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            total_players: 2,
            focus_copy: 1,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "Timber".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    monitor: 0,
                    input_label: String::new(),
                    has_pad: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "Timber2".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    monitor: 0,
                    input_label: String::new(),
                    has_pad: false,
                    pad_pressed: false,
                },
            ],
            game: copy0.clone(),
            copies: vec![copy0, copy1],
            monitor_count: 1,
            render_scale: 100,
            upscale: true,
            ..Default::default()
        };
        assert!(view.has_alerts(), "alerts on copy 1 must surface via has_alerts()");
        let perf = PerfSnapshot::default();
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
        assert!(layer.is_some());
        assert_eq!(shell.active_copy, 1, "active_copy should initialize to focus_copy on open");
        if let Some((_, mut td)) = layer {
            td.clear();
        }
    }

    #[test]
    fn launch_mode_starts_framed_on_players_tab_and_cancels_auto_zoom_on_tab_switch() {
        let mut shell = ShellUi::new(true);
        let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
        shell.open_launching(slots, StudioSync::Full, true, (1920, 1080), 1.0, 1.0, Some((600, 400)), 0);
        assert!(shell.is_visible());
        assert_eq!(shell.tab, ShellTab::Players);
        assert_eq!(shell.stage_t, 1.0);
        assert!(shell.auto_zoom_pending);
        assert!(shell.is_animating());

        let info = StudioInfo {
            screen: (1920, 1080),
            monitor_count: 1,
            players: vec![],
            keyboard: Some(0),
            zoomed: None,
            sync: StudioSync::Full,
            pictures: vec![None],
        };
        let view = ShellSessionView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            total_players: 2,
            monitor_count: 1,
            render_scale: 100,
            upscale: true,
            ..Default::default()
        };
        let perf = PerfSnapshot::default();
        // Switching away from Session cancels auto-zoom so user stays in the shell uninterrupted.
        shell.tab = ShellTab::Layout;
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
        assert!(!shell.auto_zoom_pending);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
    }

    #[test]
    fn unfocused_shell_ignores_input_and_syncs_cursor_on_return() {
        let mut shell = ShellUi::new(true);
        let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
        shell.open_launching(slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, Some((200, 150)), 0);
        let info = StudioInfo {
            screen: (1920, 1080),
            monitor_count: 1,
            players: vec![],
            keyboard: Some(0),
            zoomed: None,
            sync: StudioSync::Full,
            pictures: vec![None],
        };
        let view = ShellSessionView {
            game_name: "Test Co-op".into(),
            player_count: 2,
            total_players: 2,
            monitor_count: 1,
            render_scale: 100,
            upscale: true,
            ..Default::default()
        };
        let perf = PerfSnapshot::default();
        // While unfocused (a startup dialog owns foreground), gamepad Back/B must not close the shell.
        let b_pad = StudioPad { buttons: super::super::pad::BACK, ..StudioPad::default() };
        let (acts, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, b_pad, &info, &view, &perf, true, 0, false);
        assert!(acts.is_empty());
        assert!(shell.is_visible());
        assert!(shell.opening);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        // Returning focus re-syncs the software cursor to the real cursor position.
        shell.sync_cursor_rel((1920, 1080), Some((960, 540)));
        assert_eq!(shell.cursor, pos2(960.0, 540.0));
    }

    #[test]
    fn pane_placeholders_map_strictly_inside_stage_rect_at_125_dpi() {
        let ppp = 1.25f32;
        let screen_pt = vec2(3440.0 / ppp, 1440.0 / ppp);
        let stage = compute_stage_rect(screen_pt, ShellTab::Players, 1.0);
        let left_slot = PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.0, 0.0, 0.5, 1.0));
        let right_slot = PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.5, 0.0, 0.5, 1.0));

        let left = map_slot_to_stage(&left_slot, stage);
        let right = map_slot_to_stage(&right_slot, stage);

        assert!(stage.contains_rect(left), "left={left:?} stage={stage:?}");
        assert!(stage.contains_rect(right), "right={right:?} stage={stage:?}");
        assert!((left.right() - right.left()).abs() < 0.01);
        assert!((left.width() + right.width() - stage.width()).abs() < 0.5);
        assert!((left.height() - stage.height()).abs() < 0.5);
        assert!((right.height() - stage.height()).abs() < 0.5);
    }

    #[test]
    fn gpu_cursor_renders_all_contextual_icons() {
        let ctx = egui::Context::default();
        let icons = [
            egui::CursorIcon::Default,
            egui::CursorIcon::PointingHand,
            egui::CursorIcon::Text,
            egui::CursorIcon::Crosshair,
            egui::CursorIcon::ResizeHorizontal,
            egui::CursorIcon::ResizeVertical,
            egui::CursorIcon::ResizeNwSe,
            egui::CursorIcon::ResizeNeSw,
            egui::CursorIcon::Grab,
            egui::CursorIcon::Grabbing,
        ];
        for icon in icons {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
                ..Default::default()
            };
            let mut out = ctx.run_ui(input, |ui| {
                draw_gpu_cursor(ui.ctx(), pos2(120.0, 80.0), icon);
            });
            assert!(!out.shapes.is_empty(), "icon {icon:?} should emit cursor shapes");
            out.textures_delta.clear();
        }
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 300.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(input, |ui| {
            draw_gpu_cursor(ui.ctx(), pos2(120.0, 80.0), egui::CursorIcon::None);
        });
        assert!(out.shapes.is_empty(), "CursorIcon::None should emit no cursor shapes");
        out.textures_delta.clear();
    }

    fn sample_inputs_view() -> (Vec<PaneSlot>, StudioInfo, ShellSessionView) {
        let slots = vec![
            PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.0, 0.0, 0.5, 1.0)),
            PaneSlot::new(peerparty_protocol::session::NormRect::from_f32(0.5, 0.0, 0.5, 1.0)),
        ];
        let info = StudioInfo {
            screen: (1920, 1080),
            monitor_count: 1,
            players: vec![],
            keyboard: Some(0),
            zoomed: None,
            sync: StudioSync::Full,
            pictures: vec![None, None],
        };
        let view = ShellSessionView {
            game_name: "Starlight Co-op".into(),
            player_count: 2,
            total_players: 2,
            monitor_count: 1,
            render_scale: 100,
            upscale: true,
            inputs_ready: true,
            players: vec![
                ShellPlayerRow {
                    index: 0,
                    name: "Alice".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    monitor: 0,
                    input_label: "Keyboard + Mouse".into(),
                    has_pad: false,
                    pad_pressed: false,
                },
                ShellPlayerRow {
                    index: 1,
                    name: "Bob".into(),
                    gone: false,
                    visual_state: PaneVisualState::GpuLive,
                    muted: false,
                    zoomed: false,
                    monitor: 0,
                    input_label: "Xbox Controller".into(),
                    has_pad: true,
                    pad_pressed: false,
                },
            ],
            profiles: vec![InstanceInputs::auto(), InstanceInputs::auto()],
            kbm_devices: vec![
                KbmDeviceInfo {
                    key: 0x1111,
                    token: "kb:0000000000001111".into(),
                    kind: KbmKind::Keyboard,
                    label: "Mechanical Keyboard".into(),
                    badge: "USB".into(),
                    active: true,
                    last_activity: "W".into(),
                },
                KbmDeviceInfo {
                    key: 0x2222,
                    token: "mouse:0000000000002222".into(),
                    kind: KbmKind::Mouse,
                    label: "Optical Mouse".into(),
                    badge: "USB".into(),
                    active: false,
                    last_activity: String::new(),
                },
            ],
            pad_devices: vec![DeviceInfo {
                id: "xinput:0".into(),
                label: "Wireless Gamepad #1".into(),
                badge: "XInput #1".into(),
                kind: super::super::pad::DeviceKind::Gamepad,
                style: Style::Xbox,
                active: false,
            }],
            seated_pads: vec![vec![], vec!["Wireless Gamepad #1".into()]],
            ..Default::default()
        };
        (slots, info, view)
    }

    #[test]
    fn inputs_tab_renders_categorized_devices_and_dimmed_live_panes() {
        let mut shell = ShellUi::new(true);
        let (slots, info, view) = sample_inputs_view();
        shell.open(ShellTab::Inputs, slots, StudioSync::Full, true, (1920, 1080), 1.0, 1.0, Some((200, 200)), 0, true);
        shell.stage_t = 1.0;

        let perf = PerfSnapshot::default();
        let (acts, layer, stage_px) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
        assert!(acts.is_empty());
        assert!(layer.is_some());
        assert!(stage_px.is_some());
        assert_eq!(shell.pane_rects.len(), 2, "both dimmed live panes should be registered");
        assert!(shell.pane_rects[0].1.max.x <= shell.pane_rects[1].1.min.x + 1.0);
        assert!(shell.inputs_any_active, "active keyboard should keep Touch-to-Identify pulse alive");
        assert!(shell.is_animating());
        if let Some((_, mut td)) = layer {
            td.clear();
        }
    }

    #[test]
    fn inputs_tab_drag_drop_assigns_to_pane_and_snaps_back_on_miss() {
        let mut shell = ShellUi::new(true);
        let (slots, info, view) = sample_inputs_view();
        shell.open(ShellTab::Inputs, slots, StudioSync::Full, true, (1920, 1080), 1.0, 1.0, Some((1500, 300)), 0, true);
        shell.stage_t = 1.0;
        let perf = PerfSnapshot::default();
        // Initial frame populates `pane_rects`.
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        let p2_center = shell.pane_rects[1].1.center();
        let kb = StageDevice::Keyboard { key: 0x1111, label: "Mechanical Keyboard".into() };

        // Simulate active sidebar drag released directly onto P2's dimmed live pane.
        shell.input_drag = Some(InputDrag {
            device: kb.clone(),
            from_pane: None,
            origin: pos2(1500.0, 300.0),
            start_pos: pos2(1500.0, 300.0),
            ghost_pos: p2_center,
            picked_at: Some(Instant::now()),
            active: true,
        });
        shell.cursor = p2_center;
        shell.pointer_down = false;
        let mut actions = Vec::new();
        let stage_rect = compute_stage_rect(vec2(1920.0, 1080.0), ShellTab::Inputs, 1.0);
        shell.draw_inputs_stage_overlay(&shell.ctx.clone(), stage_rect, 1.0, &info, &view, p2_center, false, false, true, false, &mut actions);
        assert!(
            actions.iter().any(|a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)),
            "dropping onto P2 should emit AssignInputDevice"
        );
        assert_eq!(shell.drop_ripples.len(), 1, "drop should spawn an expanding ripple");

        // Simulate active sidebar drag released outside all panes -> snap-back animation.
        shell.input_drag = Some(InputDrag {
            device: kb.clone(),
            from_pane: None,
            origin: pos2(1500.0, 300.0),
            start_pos: pos2(1500.0, 300.0),
            ghost_pos: pos2(1600.0, 900.0),
            picked_at: Some(Instant::now()),
            active: true,
        });
        actions.clear();
        shell.draw_inputs_stage_overlay(&shell.ctx.clone(), stage_rect, 1.0, &info, &view, pos2(1600.0, 900.0), false, false, true, false, &mut actions);
        assert!(actions.is_empty(), "missing all panes from sidebar should not assign");
        assert_eq!(shell.snap_backs.len(), 1, "miss should trigger smooth snap-back");
    }

    #[test]
    fn inputs_tab_controller_pick_step_assign_and_cancel_flow() {
        let mut shell = ShellUi::new(true);
        let (slots, info, view) = sample_inputs_view();
        shell.open(ShellTab::Inputs, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, None, 0, false);
        let perf = PerfSnapshot::default();
        // Frame 1: focus lands on first device card (Mechanical Keyboard).
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        // Frame 2: press South (A) on focused device card -> enters pane-targeting mode on P1 (0).
        let pad_a = StudioPad { buttons: super::super::pad::SOUTH, connected: true, ..StudioPad::default() };
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.1, pad_a, &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        assert!(shell.selected_device.is_some(), "pressing A on device card should pick it up");
        assert_eq!(shell.pad_target_pane, Some(0), "initial target should be unassigned P1");

        // Release A, then press Right on D-pad -> target moves to P2 (1).
        let pad_idle = StudioPad { connected: true, ..StudioPad::default() };
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.2, pad_idle, &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        let pad_right = StudioPad { buttons: super::super::pad::RIGHT, connected: true, ..StudioPad::default() };
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.3, pad_right, &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        assert_eq!(shell.pad_target_pane, Some(1), "D-pad Right should move halo to P2");

        // Press B (East) -> cancels pane-targeting mode WITHOUT closing the shell!
        let pad_b = StudioPad { buttons: super::super::pad::EAST, connected: true, ..StudioPad::default() };
        let (acts, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.4, pad_b, &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        assert!(acts.is_empty());
        assert!(shell.opening, "B while targeting must cancel targeting, not close shell");
        assert!(shell.pad_target_pane.is_none());
        assert!(shell.selected_device.is_none());

        // Pick again and press A -> assigns to P2!
        let kb = StageDevice::Keyboard { key: 0x1111, label: "Mechanical Keyboard".into() };
        shell.selected_device = Some(kb.clone());
        shell.pad_target_pane = Some(1);
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.5, pad_idle, &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        let (acts, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.6, pad_a, &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        assert!(
            acts.iter().any(|a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)),
            "pressing A in pane-targeting mode should assign device to targeted pane"
        );
        assert!(shell.pad_target_pane.is_none());
        assert!(shell.selected_device.is_none());
    }

    #[test]
    fn inputs_tab_quick_assign_pills_toggle_assign_and_unassign() {
        let mut shell = ShellUi::new(true);
        let (slots, info, mut view) = sample_inputs_view();
        shell.open(ShellTab::Inputs, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, Some((200, 200)), 0, true);
        let perf = PerfSnapshot::default();
        let kb = StageDevice::Keyboard { key: 0x1111, label: "Mechanical Keyboard".into() };
        let (tok, _) = kb.name_entry();

        // Render twice so egui ScrollArea / Area layout settles before reading P1 pill rect.
        for t in [1.0, 1.05] {
            shell.dirty = true;
            let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, t, StudioPad::default(), &info, &view, &perf, true, 0, true);
            if let Some((_, mut td)) = layer {
                td.clear();
            }
        }
        let p1_rect = shell
            .ctx
            .data(|d| d.get_temp::<Rect>(egui::Id::unique(("shell-inputs-pill", &tok, 0usize))))
            .expect("P1 quick-assign pill rect recorded");

        // Click P1 pill when unassigned -> emits AssignInputDevice { target: 0 }.
        let mut actions = Vec::new();
        let click_at = |shell: &mut ShellUi, view: &ShellSessionView, pos: Pos2, t0: f64, actions: &mut Vec<ShellAction>| {
            let stage_rect = compute_stage_rect(vec2(1920.0, 1080.0), ShellTab::Inputs, 1.0);
            for (dt, down, pressed, released) in [(0.0, false, false, false), (0.05, true, true, false), (0.10, false, false, true)] {
                let mut evs = vec![egui::Event::PointerMoved(pos)];
                if pressed || released {
                    evs.push(egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed: down,
                        modifiers: Modifiers::NONE,
                    });
                }
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0))),
                    time: Some(t0 + dt),
                    focused: true,
                    events: evs,
                    ..Default::default()
                };
                let mut out = shell.ctx.clone().run_ui(raw, |ui| {
                    let mut sa = Vec::new();
                    let mut ask_close = false;
                    shell.draw_shell(ui, vec2(1920.0, 1080.0), stage_rect, &info, view, &perf, Style::Xbox, false, pos, down, pressed, released, false, &mut sa, actions, &mut ask_close);
                });
                out.textures_delta.clear();
            }
        };
        click_at(&mut shell, &view, p1_rect.center(), 1.2, &mut actions);
        assert!(
            actions.iter().any(|a| matches!(a, ShellAction::AssignInputDevice { target: 0, device } if device == &kb)),
            "clicking unassigned P1 pill should emit AssignInputDevice"
        );

        // Apply assignment to view and click P1 pill again -> emits UnassignInputDevice { target: 0 }.
        crate::ui::input_stage::assign_device_to_instance(&mut view.profiles, 0, &kb);
        actions.clear();
        click_at(&mut shell, &view, p1_rect.center(), 1.6, &mut actions);
        assert!(
            actions.iter().any(|a| matches!(a, ShellAction::UnassignInputDevice { target: 0, device } if device == &kb)),
            "clicking already-assigned P1 pill should toggle/unassign it"
        );
    }

    #[test]
    fn inputs_tab_single_esc_cancels_drag_or_selection_without_closing_shell() {
        let mut shell = ShellUi::new(true);
        let (slots, _, _) = sample_inputs_view();
        shell.open(ShellTab::Inputs, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, Some((200, 200)), 0, true);
        let kb = StageDevice::Keyboard { key: 0x1111, label: "Mechanical Keyboard".into() };

        // Active drag: calling handle_esc_dismiss twice with the same `esc_handled` guard
        // (simulating both `esc_now` polling and `Input::Key { vk: 0x1B }` arriving on one tick)
        // must cancel only the drag and leave the shell open.
        shell.input_drag = Some(InputDrag {
            device: kb.clone(),
            from_pane: None,
            origin: pos2(1500.0, 300.0),
            start_pos: pos2(1500.0, 300.0),
            ghost_pos: pos2(900.0, 400.0),
            picked_at: Some(Instant::now()),
            active: true,
        });
        let mut esc_handled = false;
        let mut events = Vec::new();
        let mut close_reason = None;
        shell.handle_esc_dismiss(&mut esc_handled, false, false, false, true, &mut events, &mut close_reason);
        shell.handle_esc_dismiss(&mut esc_handled, false, false, false, false, &mut events, &mut close_reason);
        assert!(shell.input_drag.is_none(), "Esc should cancel active drag");
        assert!(close_reason.is_none(), "single Esc press must not cascade into closing shell");

        // Selected device + pane targeting: same single-Esc guard cancels only targeting.
        shell.selected_device = Some(kb);
        shell.pad_target_pane = Some(0);
        esc_handled = false;
        shell.handle_esc_dismiss(&mut esc_handled, false, false, false, true, &mut events, &mut close_reason);
        shell.handle_esc_dismiss(&mut esc_handled, false, false, false, false, &mut events, &mut close_reason);
        assert!(shell.selected_device.is_none());
        assert!(shell.pad_target_pane.is_none());
        assert!(close_reason.is_none(), "single Esc press must not close shell while clearing selection");
    }

    #[test]
    fn inputs_tab_keyboard_pane_targeting_arrows_and_enter() {
        let mut shell = ShellUi::new(true);
        let (slots, info, view) = sample_inputs_view();
        shell.open(ShellTab::Inputs, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, None, 0, false);
        let perf = PerfSnapshot::default();
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        let kb = StageDevice::Keyboard { key: 0x1111, label: "Mechanical Keyboard".into() };
        shell.selected_device = Some(kb.clone());
        shell.pad_target_pane = Some(0);

        let mut actions = Vec::new();
        // Right arrow (0x27) steps from P1 (0) to P2 (1).
        assert!(shell.handle_inputs_targeting_key(0x27, &view, &mut actions));
        assert_eq!(shell.pad_target_pane, Some(1));
        assert!(actions.is_empty());

        // Enter (0x0D) commits assignment to P2 (1) and clears targeting.
        assert!(shell.handle_inputs_targeting_key(0x0D, &view, &mut actions));
        assert!(
            actions.iter().any(|a| matches!(a, ShellAction::AssignInputDevice { target: 1, device } if device == &kb)),
            "Enter in keyboard pane-targeting mode should assign device to targeted pane"
        );
        assert!(shell.pad_target_pane.is_none());
        assert!(shell.selected_device.is_none());
    }

    #[test]
    fn step_target_pane_stays_on_single_visible_pane() {
        let only_p2 = vec![(1usize, Rect::from_min_size(pos2(20.0, 60.0), vec2(800.0, 450.0)))];
        assert_eq!(step_target_pane(1, super::super::pad::RIGHT, &only_p2, 4), 1);
        assert_eq!(step_target_pane(0, super::super::pad::LEFT, &only_p2, 4), 1);
        let kb = StageDevice::Keyboard { key: 0x1111, label: "KB".into() };
        let profiles = vec![InstanceInputs::auto(); 4];
        assert_eq!(next_unassigned_pane(&profiles, &kb, 4, &only_p2), 1);
    }

    #[test]
    fn open_launching_warmup_passes_produce_deltas_and_final_layer() {
        let mut shell = ShellUi::new(true);
        let (slots, info, view) = sample_inputs_view();
        shell.open_launching(slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, None, 0);
        let perf = PerfSnapshot::default();
        let mut saw_font_delta = false;
        for pass in 0..3 {
            shell.mark_dirty();
            let (actions, frame, stage_px) = shell.tick(
                (1920, 1080),
                1.0,
                1.0,
                1.0 + pass as f64 * 0.016,
                StudioPad::default(),
                &info,
                &view,
                &perf,
                true,
                0,
                pass == 2,
            );
            assert!(actions.is_empty());
            assert!(stage_px.is_some());
            let (layer, mut delta) = frame.expect("marked-dirty launching pass must emit a GPU layer");
            assert!(!layer.shapes.is_empty());
            if !delta.set.is_empty() {
                saw_font_delta = true;
            }
            delta.clear();
        }
        assert!(saw_font_delta, "offscreen warm-up passes should emit initial font/texture deltas");
    }

    #[test]
    fn tracked_modifier_keys_drive_current_modifiers_for_shift_tab_close() {
        let mut shell = ShellUi::new(true);
        assert!(!shell.current_modifiers().shift);
        shell.shift_down = true;
        assert!(shell.current_modifiers().shift, "tracked Shift state must be visible to Shift+Tab close even when OS key_down is false");
        shell.ctrl_down = true;
        assert!(shell.current_modifiers().ctrl);
        shell.alt_down = true;
        assert!(shell.current_modifiers().alt);
        shell.shift_down = false;
        assert!(!shell.current_modifiers().shift);
    }

    #[test]
    fn inputs_tab_controller_nav_skips_player_mini_pills() {
        let mut shell = ShellUi::new(true);
        let (slots, info, view) = sample_inputs_view();
        shell.open(ShellTab::Inputs, slots, StudioSync::Full, false, (1920, 1080), 1.0, 1.0, None, 0, false);
        let perf = PerfSnapshot::default();
        let mut t = 1.0;
        // Frame 1 & 2: panel-first focus lands on the first device card (Mechanical Keyboard).
        for _ in 0..2 {
            let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, t, StudioPad::default(), &info, &view, &perf, true, 0, true);
            if let Some((_, mut td)) = layer {
                td.clear();
            }
            t += 0.05;
        }
        let kb = StageDevice::Keyboard { key: 0x1111, label: "Mechanical Keyboard".into() };
        let mouse = StageDevice::Mouse { key: 0x2222, label: "Optical Mouse".into() };
        assert_eq!(shell.focused_device, Some(kb), "initial panel-first focus should land on first device card");

        // Press D-pad Down once: must step straight to the second device card, never onto P1/P2 pills.
        let down = StudioPad { connected: true, buttons: super::super::pad::DOWN, ..StudioPad::default() };
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, t, down, &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        t += 0.05;
        let (_, layer, _) = shell.tick((1920, 1080), 1.0, 1.0, t, StudioPad::default(), &info, &view, &perf, true, 0, true);
        if let Some((_, mut td)) = layer {
            td.clear();
        }
        assert_eq!(
            shell.focused_device,
            Some(mouse),
            "D-pad Down should skip mouse-only P1..PN pills and move directly to the next device card"
        );
    }

    #[test]
    fn layout_pane_chips_adapts_between_horizontal_rows_and_vertical_stack() {
        // Wide pane with 2 chips that fit side-by-side -> 1 horizontal row.
        let rows = layout_pane_chips(&[180.0, 160.0], 520.0, 8.0);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0], vec![(0, 180.0), (1, 160.0)]);

        // Wide pane with 3 chips where first 2 fit on row 1 and 3rd wraps -> 2 rows.
        let rows = layout_pane_chips(&[180.0, 170.0, 190.0], 400.0, 8.0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec![(0, 180.0), (1, 170.0)]);
        assert_eq!(rows[1], vec![(2, 190.0)]);

        // Narrow pane (< 320) -> vertical stack (1 chip per row).
        let rows = layout_pane_chips(&[120.0, 120.0], 280.0, 8.0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec![(0, 120.0)]);
        assert_eq!(rows[1], vec![(1, 120.0)]);

        // Wide pane but long chip labels that don't fit side-by-side -> vertical stack.
        let rows = layout_pane_chips(&[260.0, 240.0], 420.0, 8.0);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0], vec![(0, 260.0)]);
        assert_eq!(rows[1], vec![(1, 240.0)]);
    }
}

//! Unified Zoom-Out Top-Tab Shell rendered directly on GPU Layer 2 (Windows D3D11)
//! or Vulkan overlay (Linux/SteamOS).
//!
//! When summoned during a split-screen session (`Shift+Tab`, Guide chord, or `Ctrl+Alt+E`),
//! the live Layer 1 game panes smoothly zoom out into a framed **Live Stage** via
//! `StageTransform` (zero `WM_SIZE` sent to games!) while the unified PeerParty shell glides
//! in with the exact same chrome, Library, Play Together, and Settings UI as out-of-game:
//! `Session` · `Layout` · `Inputs` · `Performance` | `Library` · `Play Together` · `Settings`
//! plus live status pills, bottom hint bar, and `▶ Resume`.

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Key, Modifiers, OutputCommand, Pos2, Rect, RichText, Stroke, StrokeKind, Vec2, pos2, vec2};
use peerparty_protocol::session::PaneSlot;

use super::layout_studio::{LayoutStudio, PLAYER_COLORS, StudioAction, StudioInfo, StudioPad, StudioSync};
use super::pad::Style;
use super::perf::{IssueSeverity, PerfSnapshot};
use super::render;
use crate::t;
use crate::ui::icons::{Glyph, Icon};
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
const SEAT_PULSE_SECS: f32 = 0.28;
const TOAST_SHOW_SECS: f32 = 2.0;
const TOAST_IN_SECS: f32 = 0.16;
const TOAST_OUT_SECS: f32 = 0.24;
/// How long to hold on the framed `Session` tab once all players are live before
/// smoothly zooming into fullscreen gameplay (user can still click to enter immediately).
const AUTO_ZOOM_READY_HOLD_SECS: f32 = 2.0;

struct ShellToast {
    text: String,
    color: Color32,
    at: Instant,
}

/// Unified top-level tabs in the in-game shell: global launcher tabs stay pinned on the
/// left in their exact idle positions, with live session tabs appearing to their right.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellTab {
    Library,
    Together,
    Settings,
    Session,
    Layout,
    Inputs,
    Performance,
}

impl ShellTab {
    pub const ALL: [ShellTab; 7] = [
        ShellTab::Library,
        ShellTab::Together,
        ShellTab::Settings,
        ShellTab::Session,
        ShellTab::Layout,
        ShellTab::Inputs,
        ShellTab::Performance,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ShellTab::Session => t!("shell.tab_session"),
            ShellTab::Layout => t!("shell.tab_layout"),
            ShellTab::Inputs => t!("shell.tab_inputs"),
            ShellTab::Performance => t!("shell.tab_performance"),
            ShellTab::Library => t!("nav.library"),
            ShellTab::Together => t!("nav.together"),
            ShellTab::Settings => t!("nav.settings"),
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            ShellTab::Session => Icon::People,
            ShellTab::Layout => Icon::Grid,
            ShellTab::Inputs => Icon::Gamepad,
            ShellTab::Performance => Icon::Bolt,
            ShellTab::Library => Icon::Library,
            ShellTab::Together => Icon::Globe,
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
    pub peers: Vec<ShellPeerRow>,
    pub invites: Vec<ShellInviteRow>,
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
    pub input_label: String,
    pub has_pad: bool,
    pub pad_pressed: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellPeerRow {
    pub id: String,
    pub name: String,
    pub remote: bool,
    pub in_lobby: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ShellInviteRow {
    pub copy_idx: usize,
    pub seq: u64,
    pub from: String,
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
    ToggleVoiceMute,
    AcceptInvite(usize, u64),
    DeclineInvite(usize, u64),
    InvitePeer(String),
    JoinPeer(String),
    SwapSeats(usize, usize),
    FreeSeat(usize),
    HandKbm(Option<usize>),
    ToggleKbmOff,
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
        ShellTab::Together | ShellTab::Settings => {
            // Full Play Together & Settings pages get a generous right-side panel while the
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
    shift_down: bool,
    ctrl_down: bool,
    alt_down: bool,
    esc_prev: bool,
    pad_prev: u32,
    pad_repeat: crate::ui::shared::RepeatTimer,
    focus_panel: bool,
    tab_anim_at: Option<Instant>,
    tab_slide_dir: f32,
    seat_pulse_at: [Option<Instant>; 8],
    toast: Option<ShellToast>,
    next_wakeup: Option<Instant>,
    sparkline_focused: bool,
    last_nav_was_pad: bool,
    mouse_logged: bool,
    gamebar_tip: bool,
    swap_from: Option<usize>,
    confirm_close: bool,
    confirm_close_focus: bool,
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
            tab: ShellTab::Session,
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
            shift_down: false,
            ctrl_down: false,
            alt_down: false,
            esc_prev: false,
            pad_prev: 0,
            pad_repeat: crate::ui::shared::RepeatTimer::default(),
            focus_panel: false,
            tab_anim_at: None,
            tab_slide_dir: 0.0,
            seat_pulse_at: [None; 8],
            toast: None,
            next_wakeup: None,
            sparkline_focused: false,
            last_nav_was_pad: false,
            mouse_logged: false,
            gamebar_tip: false,
            swap_from: None,
            confirm_close: false,
            confirm_close_focus: false,
            last_frame: now.checked_sub(Duration::from_secs(1)).unwrap_or(now),
            dirty: false,
            has_rendered_frame: false,
            last_tab: ShellTab::Session,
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

    /// True while the launch auto-zoom-in is still armed on the `Session` tab.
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
            || (self.animations
                && self.opening
                && self.tab == ShellTab::Inputs
                && self.seat_pulse_at.iter().any(|t| t.is_some_and(|at| at.elapsed() < Duration::from_secs_f32(SEAT_PULSE_SECS + 0.015))))
            || (self.animations
                && self.opening
                && self.toast.as_ref().is_some_and(|t| {
                    let age = t.at.elapsed().as_secs_f32();
                    age < TOAST_IN_SECS + 0.015 || (age >= TOAST_SHOW_SECS - TOAST_OUT_SECS - 0.015 && age < TOAST_SHOW_SECS + 0.015)
                }))
    }

    /// Next scheduled wakeup (e.g. a toast hold expiry or Layout Studio settle timer) so
    /// long-delay wakeups never stall when the host sleeps between idle shell frames.
    pub fn next_wakeup(&self) -> Option<Instant> {
        let studio = (self.tab == ShellTab::Layout).then(|| self.studio.notice_due()).flatten();
        match (self.next_wakeup, studio) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// True when the shell has pending animations, egui tweens, or held directional repeat.
    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    fn show_toast(&mut self, text: impl Into<String>, color: Color32) {
        self.toast = Some(ShellToast { text: text.into(), color, at: Instant::now() });
        self.dirty = true;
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
        self.seat_pulse_at = [None; 8];
        self.swap_from = None;
        self.confirm_close = false;
        self.confirm_close_focus = false;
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
        if matches!(self.tab, ShellTab::Library | ShellTab::Together | ShellTab::Settings) {
            self.ensure_app().request_embedded_focus();
            self.focus_panel = false;
        } else if self.tab == ShellTab::Layout {
            self.focus_panel = false;
        } else {
            self.focus_panel = true;
        }
    }

    /// Opens the unified shell immediately in framed `Session` launch mode (`stage_t = 1.0`,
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
        self.open(ShellTab::Session, slots, sync, animations, screen_px, dpi_scale, overlay_scale, cursor_rel_px, initial_pad, true);
        self.stage_t = 1.0;
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let screen = vec2(w as f32 / self.ppp, h as f32 / self.ppp);
        self.visual_stage = Some(compute_stage_rect(screen, ShellTab::Session, 1.0));
        self.stage_gliding = false;
        self.auto_zoom_pending = true;
        self.launch_started = Some(Instant::now());
        self.ready_since = None;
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
        self.pad_prev = initial_pad;
        self.pad_repeat.reset();
        self.tab_anim_at = None;
        self.tab_slide_dir = 0.0;
        self.seat_pulse_at = [None; 8];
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
        self.swap_from = None;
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
        self.shift_down = super::desktop::key_down(0x10);
        self.ctrl_down = super::desktop::key_down(0x11);
        self.alt_down = input::alt_down() || super::desktop::key_down(0x12);
        self.dirty = true;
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
        self.swap_from = None;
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
        self.swap_from = None;
        self.focus_panel = false;
        self.seat_pulse_at = [None; 8];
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
            let from = self.close_from.unwrap_or_else(|| compute_stage_rect(screen_pt, ShellTab::Session, 1.0));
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
        let ctrl = super::desktop::key_down(0x11);
        let shift = super::desktop::key_down(0x10);
        let alt = input::alt_down() || super::desktop::key_down(0x12);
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
        let embedded_changed = if matches!(self.tab, ShellTab::Library | ShellTab::Together | ShellTab::Settings) {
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

        if alt_now != self.alt_down {
            self.alt_down = alt_now;
            self.dirty = true;
        }
        if esc_now && !self.esc_prev {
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
            } else {
                close_reason = Some("Esc");
            }
        }
        self.esc_prev = esc_now;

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
                } else if self.confirm_close {
                    self.confirm_close = false;
                    self.confirm_close_focus = false;
                    self.dirty = true;
                } else if self.swap_from.is_some() {
                    self.swap_from = None;
                    self.dirty = true;
                } else {
                    close_reason = Some("controller B");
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
                    let mods = self.current_modifiers();
                    if down {
                        self.last_nav_was_pad = false;
                        if vk == 0x1B {
                            if modal_open {
                                if let Some(app) = self.app.as_mut() {
                                    app.dismiss_embedded_modal();
                                }
                            } else if popup_open {
                                events.push(egui::Event::Key { key: Key::Escape, physical_key: Some(Key::Escape), pressed: true, repeat: false, modifiers: Modifiers::NONE });
                            } else if wants_kb {
                                if let Some(id) = self.ctx.memory(|m| m.focused()) {
                                    self.ctx.memory_mut(|m| m.surrender_focus(id));
                                }
                            } else if self.confirm_close {
                                self.confirm_close = false;
                                self.confirm_close_focus = false;
                                self.dirty = true;
                            } else if self.swap_from.is_some() {
                                self.swap_from = None;
                                self.dirty = true;
                            } else {
                                close_reason = Some("Esc");
                            }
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
                            close_reason = Some("Shift+Tab");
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
                                0x31..=0x37 if !mods.shift && !modal_or_popup => {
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

        // Auto-zoom from the framed Session launch view into fullscreen gameplay once the
        // live game copies are rendering (cancelled immediately if the user switches tabs).
        if self.auto_zoom_pending && self.opening {
            if self.tab != ShellTab::Session {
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
            if gpu_mode && show_cursor {
                let icon = ui.ctx().output(|o| o.cursor_icon);
                draw_gpu_cursor(ui.ctx(), cursor, icon);
            }
        });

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
                    let mut clicked_mon_pill = false;
                    if view.monitor_count > 1 {
                        let mut mx = sr.left() + 10.0;
                        let my = sr.top() + 10.0;
                        for m in 0..view.monitor_count {
                            let active_m = self.studio.active_monitor == m;
                            let lbl = format!("M{}", m + 1);
                            let gal = bg_painter.layout_no_wrap(lbl, theme::strong(11.0), if active_m { Color32::WHITE } else { TEXT2 });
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
                            bg_painter.rect_filled(mr, 6.0, fill);
                            if active_m || hot > 0.05 {
                                let top_hi = Rect::from_min_size(mr.min + vec2(6.0, 1.0), vec2((mr.width() - 12.0).max(0.0), 1.0));
                                bg_painter.rect_filled(top_hi, 0.5, Color32::from_white_alpha(if active_m { 44 } else { (24.0 * hot) as u8 }));
                            }
                            bg_painter.rect_stroke(mr, 6.0, Stroke::new(1.0, if active_m { ACCENT_HI } else { theme::mix(theme::line_strong(), ACCENT_HI, hot * 0.6) }), StrokeKind::Inside);
                            bg_painter.galley(mr.center() - gal.size() * 0.5, gal, Color32::WHITE);
                            if pressed_now && hov_m {
                                self.studio.active_monitor = m;
                                clicked_mon_pill = true;
                            }
                            mx = mr.right() + 6.0;
                        }
                    }
                    let hovered_stage = sr.contains(cursor) && self.pointer_visible && !clicked_mon_pill && !egui::Popup::is_any_open(ui.ctx()) && !ui.ctx().is_pointer_over_egui();
                    if hovered_stage {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let resume_t = theme::anim(ui.ctx(), egui::Id::unique("stage-resume-pill"), hovered_stage && !self.auto_zoom_pending);
                    if self.auto_zoom_pending && self.tab == ShellTab::Session {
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
                            if tab == ShellTab::Session {
                                shell_chrome::top_bar_divider(ui);
                            }
                            let active = self.tab == tab;
                            let (badge, warn_badge) = match tab {
                                ShellTab::Session if !view.invites.is_empty() => (Some(view.invites.len().to_string()), false),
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
            ShellTab::Together | ShellTab::Settings => {
                let pad = (screen.x * 0.022).clamp(16.0, 32.0);
                let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
                let slide_x = if self.animations { 28.0 * (1.0 - ease) + tab_slide_x } else { 0.0 };
                let panel_rect = Rect::from_min_max(
                    pos2(screen.x - panel_w - pad + slide_x, TOP_BAR_H + 16.0),
                    pos2(screen.x - pad + slide_x, screen.y - BOTTOM_BAR_H - 14.0),
                );
                let tab = self.tab;
                let mut updated_prefs = None;
                egui::Area::new(egui::Id::unique(("shell-embedded-panel", tab as u8)))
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
                                updated_prefs = match tab {
                                    ShellTab::Together => self.ensure_app().draw_together_embedded(ui),
                                    ShellTab::Settings => self.ensure_app().draw_settings_embedded(ui),
                                    _ => None,
                                };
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
                                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                                    ShellTab::Session => self.draw_session_panel(ui, view, perf, actions),
                                    ShellTab::Inputs => self.draw_inputs_panel(ui, view, actions),
                                    ShellTab::Performance => self.draw_performance_panel(ui, view, perf, actions),
                                    _ => {}
                                });
                            });
                    });
            }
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

    fn draw_session_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, perf: &PerfSnapshot, actions: &mut Vec<ShellAction>) {
        ui.label(RichText::new(t!("shell.session_title")).font(theme::strong(16.0)).color(TEXT));
        ui.label(RichText::new(t!("shell.session_sub")).font(theme::font(11.5)).color(TEXT3));
        ui.add_space(10.0);

        if self.gamebar_tip {
            let gb_out = egui::Frame::new()
                .fill(WARN.gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, WARN.gamma_multiply(0.65)))
                .corner_radius(CornerRadius::same(R_MD))
                .inner_margin(egui::Margin::same(10))
                .show(ui, |ui| {
                    widgets::action_row(
                        ui,
                        |ui| {
                            let dr = shell_chrome::pill_button_resp(ui, t!("shell.dismiss"), false);
                            take_panel_focus(&dr, &mut self.focus_panel, true);
                            if dr.clicked() {
                                self.gamebar_tip = false;
                            }
                        },
                        |ui| {
                            ui.add(egui::Label::new(RichText::new(t!("shell.gamebar_title")).font(theme::strong(12.0)).color(WARN)).wrap());
                        },
                    );
                    ui.add(egui::Label::new(RichText::new(t!("shell.gamebar_body")).font(theme::font(11.0)).color(TEXT2)).wrap());
                });
            let gr = gb_out.response.rect;
            let top_hi = Rect::from_min_size(gr.min + vec2(R_MD as f32, 1.0), vec2((gr.width() - 2.0 * R_MD as f32).max(0.0), 1.0));
            ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
            ui.add_space(8.0);
        }

        if !view.invites.is_empty() {
            shell_chrome::section_card(ui, Some(t!("shell.pending_invites")), Some(Icon::Bell), |ui| {
                for inv in &view.invites {
                    widgets::action_row(
                        ui,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if shell_chrome::pill_button(ui, t!("shell.decline"), false) {
                                actions.push(ShellAction::DeclineInvite(inv.copy_idx, inv.seq));
                            }
                            let ar = shell_chrome::pill_button_resp(ui, t!("shell.accept"), true);
                            take_panel_focus(&ar, &mut self.focus_panel, true);
                            if ar.clicked() {
                                actions.push(ShellAction::AcceptInvite(inv.copy_idx, inv.seq));
                            }
                        },
                        |ui| {
                            ui.add(egui::Label::new(RichText::new(format!("{} → P{}", inv.from, inv.copy_idx + 1)).font(theme::strong(12.5)).color(TEXT)).truncate());
                        },
                    );
                }
            });
            ui.add_space(8.0);
        }

        shell_chrome::section_card(ui, Some(t!("shell.local_players")), Some(Icon::People), |ui| {
            for p in &view.players {
                let col = PLAYER_COLORS[p.index % PLAYER_COLORS.len()];
                let fps = perf.copies.iter().find(|c| c.index == p.index).map_or(0.0, |c| c.fps);
                let row_out = egui::Frame::new()
                    .fill(if p.zoomed { ACCENT.gamma_multiply(0.14) } else { CARD_HI.gamma_multiply(0.58) })
                    .stroke(Stroke::new(1.0, if p.zoomed { ACCENT.gamma_multiply(0.65) } else { theme::line() }))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        widgets::action_row(
                            ui,
                            |ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                if !p.gone {
                                    let zr = shell_chrome::pill_button_resp(ui, if p.zoomed { t!("shell.unzoom") } else { t!("shell.zoom") }, p.zoomed);
                                    take_panel_focus(&zr, &mut self.focus_panel, true);
                                    if zr.clicked() {
                                        actions.push(ShellAction::ToggleZoom(p.index));
                                    }
                                    if shell_chrome::pill_button(ui, if p.muted { t!("studio.muted") } else { t!("studio.sound") }, p.muted) {
                                        actions.push(ShellAction::ToggleMute(p.index));
                                    }
                                }
                            },
                            |ui| {
                                let (bar, _) = ui.allocate_exact_size(vec2(3.5, 22.0), egui::Sense::hover());
                                ui.painter().rect_filled(bar, 2.0, col);
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 1.0;
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        ui.label(RichText::new(format!("P{}", p.index + 1)).font(theme::strong(12.5)).color(col));
                                        let name = if p.gone { t!("shell.player_closed", name = p.name) } else { p.name.clone() };
                                        ui.add(egui::Label::new(RichText::new(name).font(theme::strong(12.5)).color(if p.gone { TEXT3 } else { TEXT })).truncate());
                                    });
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 5.0;
                                        if p.gone {
                                            ui.add(egui::Label::new(RichText::new(t!("shell.closed")).font(theme::font(10.5)).color(TEXT3)).truncate());
                                        } else if fps >= 0.5 {
                                            let (dr, _) = ui.allocate_exact_size(vec2(8.0, 12.0), egui::Sense::hover());
                                            crate::ui::fx::dot(ui.painter(), dr.center(), 2.8, GOOD);
                                            ui.add(egui::Label::new(RichText::new(format!("{:.0} FPS · {}", fps, p.input_label)).font(theme::font(10.5)).color(GOOD)).truncate());
                                        } else {
                                            widgets::spinner(ui, 10.5, col);
                                            ui.add(egui::Label::new(RichText::new(format!("{} · {}", t!("studio.starting"), p.input_label)).font(theme::font(10.5)).color(ACCENT_HI)).truncate());
                                        }
                                    });
                                });
                            },
                        );
                    });
                let rr = row_out.response.rect;
                let top_hi = Rect::from_min_size(rr.min + vec2(8.0, 1.0), vec2((rr.width() - 16.0).max(0.0), 1.0));
                ui.painter().rect_filled(top_hi, 0.5, Color32::from_white_alpha(if p.zoomed { 26 } else { 14 }));
                ui.add_space(4.0);
            }
        });

        ui.add_space(8.0);
        shell_chrome::section_card(ui, Some(t!("shell.network_peers")), Some(Icon::Wifi), |ui| {
            if view.peers.is_empty() {
                ui.add(egui::Label::new(RichText::new(t!("shell.no_peers")).font(theme::font(11.5)).color(TEXT3)).wrap());
                ui.add_space(4.0);
                let tr = shell_chrome::pill_button_resp(ui, t!("shell.open_together"), false);
                take_panel_focus(&tr, &mut self.focus_panel, true);
                if tr.clicked() {
                    self.switch_tab(ShellTab::Together, widgets::nav_mode());
                }
            } else {
                for peer in &view.peers {
                    widgets::action_row(
                        ui,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if peer.in_lobby && shell_chrome::pill_button(ui, t!("shell.join"), true) {
                                actions.push(ShellAction::JoinPeer(peer.id.clone()));
                            }
                            if shell_chrome::pill_button(ui, t!("shell.invite"), false) {
                                actions.push(ShellAction::InvitePeer(peer.id.clone()));
                                self.show_toast(t!("shell.toast_invited", name = peer.name), GOOD);
                            }
                        },
                        |ui| {
                            let tag = if peer.remote { t!("shell.peer_online") } else { t!("shell.peer_lan") };
                            ui.add(egui::Label::new(RichText::new(format!("{} · {tag}", peer.name)).font(theme::strong(12.0)).color(TEXT)).truncate());
                        },
                    );
                }
            }
        });

        ui.add_space(12.0);
        ui.horizontal(|ui| {
            let vr = shell_chrome::pill_button_resp(ui, if view.voice_muted { t!("shell.voice_muted") } else { t!("shell.voice_live") }, !view.voice_muted);
            take_panel_focus(&vr, &mut self.focus_panel, true);
            if vr.clicked() {
                actions.push(ShellAction::ToggleVoiceMute);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
            });
        });
    }

    fn draw_inputs_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, actions: &mut Vec<ShellAction>) {
        ui.label(RichText::new(t!("shell.inputs_title")).font(theme::strong(16.0)).color(TEXT));
        ui.label(RichText::new(t!("shell.inputs_sub")).font(theme::font(11.5)).color(TEXT3));
        ui.add_space(10.0);

        if let Some(src) = self.swap_from {
            let sw_out = egui::Frame::new()
                .fill(WARN.gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, WARN.gamma_multiply(0.65)))
                .corner_radius(CornerRadius::same(R_MD))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    widgets::action_row(
                        ui,
                        |ui| {
                            if shell_chrome::pill_button(ui, t!("common.cancel"), false) {
                                self.swap_from = None;
                            }
                        },
                        |ui| {
                            ui.add(egui::Label::new(RichText::new(t!("shell.swap_banner", n = src + 1)).font(theme::strong(12.0)).color(WARN)).wrap());
                        },
                    );
                });
            let sr = sw_out.response.rect;
            let shi = Rect::from_min_size(sr.min + vec2(R_MD as f32, 1.0), vec2((sr.width() - 2.0 * R_MD as f32).max(0.0), 1.0));
            ui.painter().rect_filled(shi, 0.5, Color32::from_white_alpha(20));
            ui.add_space(8.0);
        }

        shell_chrome::section_card(ui, Some(t!("shell.kbm_routing")), Some(Icon::Keyboard), |ui| {
            ui.horizontal_wrapped(|ui| {
                let kr = shell_chrome::pill_button_resp(ui, if view.kbm_off { t!("shell.kbm_off") } else { t!("shell.kbm_on") }, !view.kbm_off);
                take_panel_focus(&kr, &mut self.focus_panel, true);
                if kr.clicked() {
                    actions.push(ShellAction::ToggleKbmOff);
                }
                if !view.kbm_off {
                    let next_kbm = match view.kbm_player {
                        Some(k) if k + 1 < view.player_count => Some(k + 1),
                        _ => Some(0),
                    };
                    let lbl = match view.kbm_player {
                        Some(k) => t!("shell.kbm_player_next", n = k + 1),
                        None => t!("shell.kbm_assign_p1").to_string(),
                    };
                    if shell_chrome::pill_button(ui, &lbl, view.kbm_player.is_some()) {
                        actions.push(ShellAction::HandKbm(next_kbm));
                    }
                }
            });
        });

        ui.add_space(8.0);
        let now = Instant::now();
        for p in &view.players {
            let col = PLAYER_COLORS[p.index % PLAYER_COLORS.len()];
            let slot = p.index;
            if p.pad_pressed && self.animations && slot < self.seat_pulse_at.len() {
                self.seat_pulse_at[slot] = Some(now);
            }
            let pulse = if p.pad_pressed {
                1.0
            } else if self.animations && slot < self.seat_pulse_at.len() {
                match self.seat_pulse_at[slot] {
                    Some(at) => {
                        let elapsed = at.elapsed().as_secs_f32();
                        if elapsed < SEAT_PULSE_SECS {
                            (1.0 - elapsed / SEAT_PULSE_SECS).powi(2)
                        } else {
                            self.seat_pulse_at[slot] = None;
                            0.0
                        }
                    }
                    None => 0.0,
                }
            } else {
                0.0
            };
            let swap_sel = self.swap_from == Some(p.index);
            let fill = theme::mix(CARD, col.gamma_multiply(0.22), pulse);
            let stroke_w = if swap_sel { 1.8 } else { 1.0 + 0.8 * pulse };
            let stroke_col = if swap_sel { WARN } else { theme::mix(theme::line(), col, pulse) };
            let seat_bg = ui.painter().add(egui::Shape::Noop);
            let seat_out = egui::Frame::new()
                .corner_radius(CornerRadius::same(R_MD))
                .inner_margin(egui::Margin::symmetric(12, 9))
                .show(ui, |ui| {
                    widgets::action_row(
                        ui,
                        |ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if p.has_pad && shell_chrome::pill_button(ui, t!("shell.free"), false) {
                                actions.push(ShellAction::FreeSeat(p.index));
                                self.show_toast(t!("shell.toast_seat_freed", n = p.index + 1), ACCENT_HI);
                            }
                            let swap_lbl = match self.swap_from {
                                Some(a) if a == p.index => t!("common.cancel"),
                                Some(_) => t!("shell.swap_here"),
                                None => t!("shell.swap"),
                            };
                            if shell_chrome::pill_button(ui, swap_lbl, swap_sel) {
                                match self.swap_from.take() {
                                    Some(a) if a == p.index => {}
                                    Some(a) => {
                                        actions.push(ShellAction::SwapSeats(a, p.index));
                                        self.show_toast(t!("shell.toast_swapped", a = a + 1, b = p.index + 1), GOOD);
                                    }
                                    None => self.swap_from = Some(p.index),
                                }
                            }
                        },
                        |ui| {
                            let (bar, _) = ui.allocate_exact_size(vec2(3.5, 20.0), egui::Sense::hover());
                            ui.painter().rect_filled(bar, 2.0, col);
                            ui.label(RichText::new(format!("P{}", p.index + 1)).font(theme::strong(13.0)).color(col));
                            ui.add(egui::Label::new(RichText::new(&p.name).font(theme::strong(12.5)).color(TEXT)).truncate());
                        },
                    );
                    ui.add_space(2.0);
                    widgets::action_row(
                        ui,
                        |ui| {
                            if pulse > 0.06 {
                                ui.label(RichText::new(t!("shell.active_badge")).font(theme::strong(10.5)).color(GOOD.gamma_multiply(pulse)));
                            }
                        },
                        |ui| {
                            ui.add(egui::Label::new(RichText::new(&p.input_label).font(theme::font(11.5)).color(TEXT2)).truncate());
                        },
                    );
                });
            let sr = seat_out.response.rect;
            let r = R_MD as f32;
            let top_hi = Rect::from_min_size(sr.min + vec2(r, 1.0), vec2((sr.width() - 2.0 * r).max(0.0), 1.0));
            let mut shapes = vec![
                egui::Shadow { offset: [0, 2], blur: 8, spread: 0, color: Color32::from_black_alpha(42) }.as_shape(sr, r).into(),
            ];
            if pulse > 0.05 {
                shapes.push(crate::ui::fx::glow_shape(sr, r, col.gamma_multiply(0.26 * pulse), 7.0));
            }
            shapes.push(egui::Shape::rect_filled(sr, r, fill));
            shapes.push(egui::Shape::rect_filled(top_hi, 0.5, Color32::from_white_alpha((18.0 + 18.0 * pulse) as u8)));
            shapes.push(egui::Shape::rect_stroke(sr, r, Stroke::new(stroke_w, stroke_col), StrokeKind::Inside));
            ui.painter().set(seat_bg, egui::Shape::Vec(shapes));
            ui.add_space(5.0);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_rect_lerps_cleanly_between_fullscreen_and_framed_modes() {
        let screen = vec2(1920.0, 1080.0);
        let full = compute_stage_rect(screen, ShellTab::Session, 0.0);
        assert_eq!(full, Rect::from_min_size(Pos2::ZERO, screen));

        let session = compute_stage_rect(screen, ShellTab::Session, 1.0);
        assert!(session.left() > 0.0 && session.top() > TOP_BAR_H);
        assert!(session.width() < screen.x * 0.70 && session.width() > screen.x * 0.45);
        // Preserves 16:9 monitor aspect ratio accurately.
        let ratio = session.width() / session.height();
        assert!((ratio - 16.0 / 9.0).abs() < 0.02, "ratio={ratio}");

        let settings = compute_stage_rect(screen, ShellTab::Settings, 1.0);
        assert!(settings.width() < session.width(), "Settings/Together give a wider right panel than compact Session");

        let layout = compute_stage_rect(screen, ShellTab::Layout, 1.0);
        assert!(layout.width() > session.width(), "Layout tab should give a wider hero stage than side-panel tabs");
        assert!(layout.top() >= TOP_BAR_H + 60.0);

        let mid = compute_stage_rect(screen, ShellTab::Session, 0.5);
        assert!(mid.width() < full.width() && mid.width() > session.width());
    }

    #[test]
    fn shell_ui_renders_all_seven_unified_tabs_and_animates_open_close() {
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
        assert_eq!(ShellTab::tabs(true).len(), 7);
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
    fn launch_mode_starts_framed_on_session_tab_and_cancels_auto_zoom_on_tab_switch() {
        let mut shell = ShellUi::new(true);
        let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
        shell.open_launching(slots, StudioSync::Full, true, (1920, 1080), 1.0, 1.0, Some((600, 400)), 0);
        assert!(shell.is_visible());
        assert_eq!(shell.tab, ShellTab::Session);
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
        let stage = compute_stage_rect(screen_pt, ShellTab::Session, 1.0);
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
}

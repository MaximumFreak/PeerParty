//! Unified Zoom-Out Top-Tab Shell rendered directly on GPU Layer 2 (Windows D3D11)
//! or Vulkan overlay (Linux/SteamOS).
//!
//! When summoned during a split-screen session (`Shift+Tab`, Guide chord, or `Ctrl+Alt+E`),
//! the live Layer 1 game panes smoothly zoom out into a framed **Live Stage** via
//! `StageTransform` (zero `WM_SIZE` sent to games!) while a unified top tab bar glides in:
//! `Session` · `Layout` · `Inputs` · `Performance` · `[Library]` · `Play Together` · `Settings`
//! plus a live status pill and `▶ Resume`.

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use peerparty_protocol::session::PaneSlot;

use super::layout_studio::{LayoutStudio, PLAYER_COLORS, StudioAction, StudioInfo, StudioPad, StudioSync};
use super::perf::{IssueSeverity, PerfSnapshot};
use super::render;
use crate::ui::icons::{self, Glyph};
use crate::ui::theme::{self, ACCENT, ACCENT_HI, BG, CARD, CARD_HI, GOOD, TEXT, TEXT2, TEXT3, WARN};

const BORDER: Color32 = Color32::from_rgb(50, 56, 74);
const DANGER: Color32 = Color32::from_rgb(220, 68, 72);

#[cfg(windows)]
use super::input;
#[cfg(unix)]
use super::unix::input;

const ZOOM_OUT_MS: f32 = 190.0;
const ZOOM_IN_MS: f32 = 155.0;
const TOP_BAR_H: f32 = 46.0;

/// Unified top-level tabs shared between idle and in-session modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellTab {
    Session,
    Layout,
    Inputs,
    Performance,
    Library,
    Together,
    Settings,
}

impl ShellTab {
    pub fn label(self) -> &'static str {
        match self {
            ShellTab::Session => "Session",
            ShellTab::Layout => "Layout",
            ShellTab::Inputs => "Inputs",
            ShellTab::Performance => "Performance",
            ShellTab::Library => "Library",
            ShellTab::Together => "Play Together",
            ShellTab::Settings => "Settings",
        }
    }

    pub fn tabs(has_library: bool) -> &'static [ShellTab] {
        if has_library {
            &[
                ShellTab::Session,
                ShellTab::Layout,
                ShellTab::Inputs,
                ShellTab::Performance,
                ShellTab::Library,
                ShellTab::Together,
                ShellTab::Settings,
            ]
        } else {
            &[
                ShellTab::Session,
                ShellTab::Layout,
                ShellTab::Inputs,
                ShellTab::Performance,
                ShellTab::Together,
                ShellTab::Settings,
            ]
        }
    }
}

/// Snapshot of live session state displayed across the unified shell tabs.
#[derive(Clone, Debug, Default)]
pub struct ShellSessionView {
    pub game_name: String,
    pub player_count: usize,
    pub players: Vec<ShellPlayerRow>,
    pub peers: Vec<ShellPeerRow>,
    pub invites: Vec<ShellInviteRow>,
    pub room_code: Option<String>,
    pub public_on: bool,
    pub internet_paused: bool,
    pub voice_muted: bool,
    pub kbm_off: bool,
    pub kbm_player: Option<usize>,
    pub sync: StudioSync,
    pub fps_cap: u16,
    pub upscale: bool,
    pub render_scale: u8,
    pub animations: bool,
    pub auto_accept: bool,
    pub monitor_count: usize,
    #[allow(dead_code)]
    pub active_monitor: usize,
    #[allow(dead_code)]
    pub pad_active_mask: u32,
}

#[derive(Clone, Debug)]
pub struct ShellPlayerRow {
    pub index: usize,
    pub name: String,
    pub gone: bool,
    pub muted: bool,
    pub zoomed: bool,
    #[allow(dead_code)]
    pub monitor: u8,
    pub input_label: String,
    pub has_pad: bool,
    pub pad_pressed: bool,
}

#[derive(Clone, Debug)]
pub struct ShellPeerRow {
    pub id: String,
    pub name: String,
    pub remote: bool,
    pub in_lobby: bool,
}

#[derive(Clone, Debug)]
pub struct ShellInviteRow {
    pub copy_idx: usize,
    pub seq: u64,
    pub from: String,
}

/// Actions emitted by the unified shell back to `SessionHost` / the unified app loop.
#[derive(Clone, Debug)]
pub enum ShellAction {
    Studio(StudioAction),
    Resume,
    CloseSession,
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
    CreateRoom,
    LeaveRoom,
    CopyRoomCode(String),
    ToggleInternetPause,
    TogglePublic,
    ToggleAnimations,
    ToggleAutoAccept,
    SwitchStageMonitor(usize),
    OpenLibrary,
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
            let pad_x = (screen.x * 0.05).clamp(20.0, 64.0);
            let top = TOP_BAR_H + 62.0;
            let bottom = 52.0;
            let avail_w = (screen.x - pad_x * 2.0).max(240.0);
            let avail_h = (screen.y - top - bottom).max(160.0);
            let (w, h) = fit_in(avail_w, avail_h, aspect);
            let x = (screen.x - w) * 0.5;
            let y = top + (avail_h - h) * 0.5;
            Rect::from_min_size(pos2(x, y), vec2(w, h))
        }
        ShellTab::Library => {
            // Compact live picture-in-picture strip is not needed when full library is open;
            // shrink stage cleanly behind the top area.
            Rect::from_min_size(pos2(screen.x * 0.5, TOP_BAR_H), vec2(1.0, 1.0))
        }
        _ => {
            let pad = (screen.x * 0.025).clamp(16.0, 36.0);
            let top = TOP_BAR_H + 18.0;
            let panel_w = (screen.x * 0.35).clamp(320.0, 480.0);
            let avail_w = (screen.x - panel_w - pad * 3.0).max(240.0);
            let avail_h = (screen.y - top - pad * 1.4).max(160.0);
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

/// Interactive Unified Zoom-Out Shell state driving Layer 2 GPU rendering + zoom animation.
pub struct ShellUi {
    pub active: bool,
    pub tab: ShellTab,
    /// True while zooming out or open; false while zooming back in toward `stage_t == 0`.
    opening: bool,
    pub stage_t: f32,
    anim_at: Instant,
    animations: bool,
    has_library: bool,
    pub studio: LayoutStudio,
    ctx: egui::Context,
    #[cfg_attr(windows, allow(dead_code))]
    render: render::Renderer,
    fonts: bool,
    ppp: f32,
    cursor: Pos2,
    pointer_visible: bool,
    pointer_down: bool,
    shift_down: bool,
    alt_down: bool,
    esc_prev: bool,
    pad_prev: u32,
    mouse_logged: bool,
    gamebar_tip: bool,
    swap_from: Option<usize>,
    confirm_close: bool,
    pub last_frame: Instant,
    dirty: bool,
}

impl Default for ShellUi {
    fn default() -> ShellUi {
        ShellUi::new(false)
    }
}

impl ShellUi {
    pub fn new(has_library: bool) -> ShellUi {
        ShellUi {
            active: false,
            tab: ShellTab::Session,
            opening: false,
            stage_t: 0.0,
            anim_at: Instant::now(),
            animations: true,
            has_library,
            studio: LayoutStudio::new(),
            ctx: egui::Context::default(),
            render: render::Renderer::default(),
            fonts: false,
            ppp: 1.0,
            cursor: pos2(400.0, 300.0),
            pointer_visible: true,
            pointer_down: false,
            shift_down: false,
            alt_down: false,
            esc_prev: false,
            pad_prev: 0,
            mouse_logged: false,
            gamebar_tip: false,
            swap_from: None,
            confirm_close: false,
            last_frame: Instant::now() - Duration::from_secs(1),
            dirty: false,
        }
    }

    #[allow(dead_code)]
    pub fn set_has_library(&mut self, has: bool) {
        self.has_library = has;
    }

    /// True whenever the shell is open OR still animating back into fullscreen.
    pub fn is_visible(&self) -> bool {
        self.active || self.stage_t > 0.001
    }

    /// True while the zoom animation is actively easing.
    pub fn is_animating(&self) -> bool {
        (self.opening && self.stage_t < 0.999) || (!self.opening && self.stage_t > 0.001)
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
        overlay_scale: f32,
        cursor_rel_px: Option<(i32, i32)>,
        initial_pad: u32,
        show_pointer: bool,
    ) {
        self.tab = tab;
        self.active = true;
        self.opening = true;
        self.animations = animations;
        self.anim_at = Instant::now();
        if !animations {
            self.stage_t = 1.0;
        }
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let ppp = ((h as f32 / 1080.0).clamp(0.75, 2.5) * overlay_scale.clamp(0.75, 1.5)).clamp(0.75, 3.0);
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
        self.alt_down = input::alt_down() || super::desktop::key_down(0x12);
        self.pad_prev = initial_pad;
        self.mouse_logged = false;
        self.confirm_close = false;
        self.swap_from = None;
        self.esc_prev = super::desktop::key_down(0x1B);
        let dummy = super::desktop::Rect { left: 0, top: 0, right: w as i32, bottom: h as i32 };
        let init_pad = StudioPad { buttons: initial_pad, ..StudioPad::default() };
        self.studio.open(slots, 0, sync, dummy, overlay_scale, init_pad);
        self.dirty = true;
    }

    /// Syncs held controller buttons while Game Bar temporarily owns input so buttons
    /// pressed inside Game Bar never fire on the shell once Game Bar closes.
    pub fn sync_pad_held(&mut self, buttons: u32) {
        self.pad_prev = buttons;
        self.esc_prev = super::desktop::key_down(0x1B);
        self.pointer_down = false;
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
        self.opening = false;
        self.confirm_close = false;
        self.swap_from = None;
        self.anim_at = Instant::now();
        if !self.animations {
            self.stage_t = 0.0;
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
        self.confirm_close = false;
        self.swap_from = None;
        self.studio.close();
    }

    /// Evicts any cached images/textures inside this shell's `egui::Context` so RAM/VRAM
    /// returns to zero the instant gameplay resumes or the user leaves Library.
    pub fn forget_cached_images(&self) {
        self.ctx.forget_all_images();
    }

    /// Advances the zoom animation clock and returns the current stage rectangle in
    /// **physical pixels** `[x, y, w, h]` for `CompositorWindow::set_stage_transform`,
    /// or `None` once fully zoomed back in.
    pub fn advance_stage_px(&mut self, screen_px: (u32, u32), ppp: f32) -> Option<[f32; 4]> {
        let now = Instant::now();
        let dt_ms = now.saturating_duration_since(self.anim_at).as_secs_f32() * 1000.0;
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
                self.active = false;
                self.studio.close();
                return None;
            }
        }
        let screen_pt = vec2(screen_px.0.max(1) as f32 / ppp, screen_px.1.max(1) as f32 / ppp);
        let r = compute_stage_rect(screen_pt, self.tab, self.stage_t);
        Some([r.left() * ppp, r.top() * ppp, r.width() * ppp, r.height() * ppp])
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
        theme::install_fonts(&self.ctx);
        theme::apply(&self.ctx);
        self.fonts = true;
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
        overlay_scale: f32,
        time: f64,
        pad: StudioPad,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        gpu_mode: bool,
    ) -> (Vec<ShellAction>, Option<(super::gpu_egui::EguiLayer, egui::TexturesDelta)>, Option<[f32; 4]>) {
        if !self.is_visible() {
            return (Vec::new(), None, None);
        }
        self.ensure_fonts();
        let w = screen_px.0.max(1);
        let h = screen_px.1.max(1);
        let ppp = ((h as f32 / 1080.0).clamp(0.75, 2.5) * overlay_scale.clamp(0.75, 1.5)).clamp(0.75, 3.0);
        self.ppp = ppp;
        let screen = vec2(w as f32 / ppp, h as f32 / ppp);
        let stage_px = self.advance_stage_px((w, h), ppp);
        if !self.is_visible() {
            return (Vec::new(), None, None);
        }
        let stage_rect = compute_stage_rect(screen, self.tab, self.stage_t);

        let mut actions = Vec::new();
        let mut events = Vec::new();
        let mut pressed_now = false;
        let mut released_now = false;
        let mut moved_now = false;
        let mut close_reason: Option<&'static str> = None;

        let alt_now = input::alt_down() || super::desktop::key_down(0x12);
        if alt_now != self.alt_down {
            self.alt_down = alt_now;
            self.dirty = true;
        }
        let esc_now = super::desktop::key_down(0x1B);
        if esc_now && !self.esc_prev {
            close_reason = Some("Esc");
        }
        self.esc_prev = esc_now;

        // Controller LB / RB switch tabs cleanly across the top bar; B / Start resumes.
        // Note: Xbox / Guide button NEVER closes the shell.
        let pressed_pad = pad.buttons & !self.pad_prev;
        self.pad_prev = pad.buttons;
        if self.opening {
            let tabs = ShellTab::tabs(self.has_library);
            if pressed_pad & super::pad::LB != 0 {
                let idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
                self.tab = tabs[(idx + tabs.len() - 1) % tabs.len()];
                self.dirty = true;
            } else if pressed_pad & super::pad::RB != 0 {
                let idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
                self.tab = tabs[(idx + 1) % tabs.len()];
                self.dirty = true;
            } else if pressed_pad & (super::pad::EAST | super::pad::START) != 0 {
                close_reason = Some("controller B/Start");
            }
        }

        for ev in input::take() {
            match ev {
                input::Input::Key { vk: 0x10 | 0xA0 | 0xA1, down } => {
                    self.shift_down = down;
                }
                input::Input::Key { vk, down } if down => match vk {
                    0x1B => close_reason = Some("Esc"),
                    0x09 if self.shift_down || super::desktop::key_down(0x10) => close_reason = Some("Shift+Tab"),
                    0x52 if self.tab == ShellTab::Layout => {
                        let mut sa = Vec::new();
                        self.studio.rotate_selected(&mut sa);
                        actions.extend(sa.into_iter().map(ShellAction::Studio));
                        self.dirty = true;
                    }
                    0x4D if self.tab == ShellTab::Layout => {
                        let mut sa = Vec::new();
                        self.studio.move_selected_monitor(studio_info.monitor_count, &mut sa);
                        actions.extend(sa.into_iter().map(ShellAction::Studio));
                        self.dirty = true;
                    }
                    _ => {}
                },
                input::Input::Key { .. } => {}
                input::Input::Move { dx, dy } => {
                    self.cursor.x = (self.cursor.x + dx as f32 / ppp).clamp(0.0, (screen.x - 1.0).max(0.0));
                    self.cursor.y = (self.cursor.y + dy as f32 / ppp).clamp(0.0, (screen.y - 1.0).max(0.0));
                    self.pointer_visible = true;
                    moved_now = true;
                    if !self.mouse_logged {
                        self.mouse_logged = true;
                        crate::launch::shell_note(&format!("shell_ui: received mouse move dx={dx} dy={dy} -> cursor=({:.0},{:.0}) screen={:.0}x{:.0}", self.cursor.x, self.cursor.y, screen.x, screen.y));
                    }
                    events.push(egui::Event::PointerMoved(self.cursor));
                    self.dirty = true;
                }
                input::Input::Button { left: true, down } => {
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
                        modifiers: egui::Modifiers::NONE,
                    });
                    self.dirty = true;
                }
                input::Input::Button { left: false, down } => {
                    self.pointer_visible = true;
                    events.push(egui::Event::PointerButton {
                        pos: self.cursor,
                        button: egui::PointerButton::Secondary,
                        pressed: down,
                        modifiers: egui::Modifiers::NONE,
                    });
                    self.dirty = true;
                }
                input::Input::Wheel(delta) => {
                    self.pointer_visible = true;
                    events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, delta * 0.4),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: egui::Modifiers::NONE,
                    });
                    self.dirty = true;
                }
            }
        }
        // Keep egui's pointer position synced even on frames with clicks/hover but no delta move.
        if !moved_now && self.pointer_visible {
            events.insert(0, egui::Event::PointerMoved(self.cursor));
        }

        if let Some(why) = close_reason && self.opening {
            crate::launch::shell_note(&format!("shell_ui: begin_close triggered by {why}"));
            actions.extend(self.begin_close(studio_info));
        }

        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
            time: Some(time),
            events,
            ..Default::default()
        };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(ppp);

        let cursor = self.cursor;
        let show_cursor = self.pointer_visible && self.opening;
        let pointer_down = self.pointer_down;
        let alt_down = self.alt_down;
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
                draw_gpu_cursor(ui.ctx(), cursor);
            }
        });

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
            actions.push(ShellAction::SwitchStageMonitor(self.studio.active_monitor));
        }
        if ask_close_shell && self.opening {
            crate::launch::shell_note("shell_ui: begin_close triggered by UI Resume / stage click");
            actions.extend(self.begin_close(studio_info));
        }

        self.last_frame = Instant::now();
        self.dirty = self.is_animating();

        if gpu_mode {
            let shapes = self.ctx.tessellate(out.shapes, ppp);
            let layer = super::gpu_egui::EguiLayer { shapes, pixels_per_point: ppp };
            (actions, Some((layer, out.textures_delta)), stage_px)
        } else {
            self.render.resize(w as usize, h as usize);
            let mut rects = Vec::new();
            self.render.draw(&self.ctx, out, |_| Vec::new(), &mut rects);
            if show_cursor {
                self.render.pointer_on(&self.ctx, self.cursor, self.ppp, &mut rects);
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
        cursor: Pos2,
        pointer_down: bool,
        pressed_now: bool,
        released_now: bool,
        alt_down: bool,
        studio_actions: &mut Vec<StudioAction>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let ease = 1.0 - (1.0 - self.stage_t.clamp(0.0, 1.0)).powi(3);
        let bg_a = (224.0 * ease).round() as u8;
        let backdrop = Color32::from_rgba_unmultiplied(11, 13, 18, bg_a);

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

            // Crisp stage frame bezel + subtle monitor tag.
            if ease > 0.05 {
                let border_col = ACCENT.gamma_multiply(0.55 * ease);
                bg_painter.rect_stroke(sr.expand(1.5), CornerRadius::same(10), Stroke::new(2.0, border_col), egui::StrokeKind::Outside);
                if self.tab != ShellTab::Layout && sr.width() > 180.0 {
                    let hovered_stage = sr.contains(cursor);
                    if hovered_stage {
                        let pill_bg = Color32::from_rgba_unmultiplied(18, 22, 32, (220.0 * ease) as u8);
                        let lbl = "▶ Click to Resume";
                        let gal = bg_painter.layout_no_wrap(lbl.into(), theme::strong(13.0), TEXT);
                        let pr = Rect::from_center_size(pos2(sr.center().x, sr.bottom() - 24.0), gal.size() + vec2(22.0, 12.0));
                        bg_painter.rect_filled(pr, 9.0, pill_bg);
                        bg_painter.rect_stroke(pr, 9.0, Stroke::new(1.0, ACCENT), egui::StrokeKind::Inside);
                        bg_painter.galley(pr.center() - gal.size() * 0.5, gal, TEXT);
                        if pressed_now {
                            *ask_close_shell = true;
                        }
                    }
                    if view.monitor_count > 1 {
                        let m_lbl = format!("Monitor {} Live", self.studio.active_monitor + 1);
                        let gal = bg_painter.layout_no_wrap(m_lbl, theme::strong(11.0), TEXT2);
                        let mr = Rect::from_min_size(pos2(sr.left() + 10.0, sr.top() + 10.0), gal.size() + vec2(14.0, 8.0));
                        bg_painter.rect_filled(mr, 6.0, Color32::from_rgba_unmultiplied(18, 22, 32, 200));
                        bg_painter.galley(mr.center() - gal.size() * 0.5, gal, TEXT2);
                    }
                }
            }
        }

        // Wait until the zoom has progressed slightly before popping full chrome panels in.
        if ease < 0.25 {
            return;
        }

        // 2. Unified Top Tab Bar.
        let top_y = (ease - 1.0) * TOP_BAR_H;
        egui::Area::new(egui::Id::unique("shell-top-bar"))
            .order(egui::Order::Foreground)
            .fixed_pos(pos2(0.0, top_y))
            .show(ui.ctx(), |ui| {
                ui.set_width(screen.x);
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(18, 20, 27, 245))
                    .stroke(Stroke::new(1.0, BORDER))
                    .inner_margin(egui::Margin::symmetric(16, 7))
                    .show(ui, |ui| {
                        ui.set_min_height(TOP_BAR_H - 14.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 6.0;
                            // Compact PeerParty brand dot + game title.
                            let title = if view.game_name.is_empty() { "PeerParty".to_string() } else { view.game_name.clone() };
                            ui.label(egui::RichText::new("●").color(GOOD).font(theme::strong(12.0)));
                            ui.add(egui::Label::new(egui::RichText::new(title).font(theme::strong(13.5)).color(TEXT)).truncate());
                            ui.separator();

                            let (lb_r, _) = ui.allocate_exact_size(vec2(24.0, 18.0), egui::Sense::hover());
                            icons::glyph(ui.painter(), lb_r.center(), Glyph::Lb, crate::host::pad::Style::Xbox);
                            for &tab in ShellTab::tabs(self.has_library) {
                                let active = self.tab == tab;
                                let mut badge = tab.label().to_string();
                                if tab == ShellTab::Performance && !perf.issues.is_empty() {
                                    badge = format!("{} ({})", tab.label(), perf.issues.len());
                                } else if tab == ShellTab::Session && !view.invites.is_empty() {
                                    badge = format!("{} ({})", tab.label(), view.invites.len());
                                }
                                let fill = if active { ACCENT } else { Color32::TRANSPARENT };
                                let fg = if active { Color32::WHITE } else if tab == ShellTab::Performance && !perf.issues.is_empty() { WARN } else { TEXT2 };
                                let btn = egui::Button::new(egui::RichText::new(badge).font(theme::strong(12.5)).color(fg))
                                    .fill(fill)
                                    .stroke(if active { Stroke::NONE } else { Stroke::new(1.0, BORDER) })
                                    .corner_radius(CornerRadius::same(7));
                                if ui.add(btn).clicked() {
                                    self.tab = tab;
                                    if tab == ShellTab::Library {
                                        actions.push(ShellAction::OpenLibrary);
                                    }
                                    self.dirty = true;
                                }
                            }
                            let (rb_r, _) = ui.allocate_exact_size(vec2(24.0, 18.0), egui::Sense::hover());
                            icons::glyph(ui.painter(), rb_r.center(), Glyph::Rb, crate::host::pad::Style::Xbox);

                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                let resume_btn = egui::Button::new(egui::RichText::new("▶ Resume").font(theme::strong(12.5)).color(Color32::WHITE))
                                    .fill(ACCENT)
                                    .corner_radius(CornerRadius::same(7));
                                if ui.add(resume_btn).clicked() {
                                    *ask_close_shell = true;
                                }
                                let avg_fps = average_live_fps(perf);
                                let status = if avg_fps >= 1.0 {
                                    format!("{}P · {:.0} FPS", view.player_count, avg_fps)
                                } else {
                                    format!("{}P Live", view.player_count)
                                };
                                ui.label(egui::RichText::new(status).font(theme::font(11.5)).color(TEXT2));
                                if let Some(code) = &view.room_code {
                                    ui.label(egui::RichText::new(format!("Room {code}")).font(theme::strong(11.5)).color(ACCENT_HI));
                                }
                            });
                        });
                    });
            });

        // 3. Tab body content.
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
                self.draw_library_notice(ui, screen, view, actions, ask_close_shell);
            }
            _ => {
                let pad = (screen.x * 0.025).clamp(16.0, 36.0);
                let panel_w = (screen.x * 0.35).clamp(320.0, 480.0);
                let panel_rect = Rect::from_min_max(
                    pos2(screen.x - panel_w - pad, TOP_BAR_H + 18.0),
                    pos2(screen.x - pad, screen.y - pad),
                );
                egui::Area::new(egui::Id::unique(("shell-side-panel", self.tab as u8)))
                    .order(egui::Order::Foreground)
                    .fixed_pos(panel_rect.min)
                    .show(ui.ctx(), |ui| {
                        ui.set_min_size(panel_rect.size());
                        ui.set_max_size(panel_rect.size());
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(22, 25, 34, 245))
                            .stroke(Stroke::new(1.0, BORDER))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(egui::Margin::same(14))
                            .show(ui, |ui| {
                                egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.tab {
                                    ShellTab::Session => self.draw_session_panel(ui, view, actions),
                                    ShellTab::Inputs => self.draw_inputs_panel(ui, view, actions),
                                    ShellTab::Performance => self.draw_performance_panel(ui, view, perf, actions),
                                    ShellTab::Together => self.draw_together_panel(ui, view, actions),
                                    ShellTab::Settings => self.draw_settings_panel(ui, view, actions),
                                    ShellTab::Layout | ShellTab::Library => {}
                                });
                            });
                    });
            }
        }
    }

    fn draw_session_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, actions: &mut Vec<ShellAction>) {
        ui.label(egui::RichText::new("Session & Players").font(theme::strong(15.0)).color(TEXT));
        ui.add_space(6.0);

        if self.gamebar_tip {
            egui::Frame::new()
                .fill(WARN.gamma_multiply(0.14))
                .stroke(Stroke::new(1.0, WARN.gamma_multiply(0.65)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new("Xbox Game Bar opened too").font(theme::strong(12.0)).color(WARN));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if small_btn(ui, "Dismiss", false) {
                                self.gamebar_tip = false;
                            }
                        });
                    });
                    ui.label(
                        egui::RichText::new("Turn off \"Open Game Bar using this button on a controller\" in Windows Settings -> Gaming -> Game Bar so the Xbox button opens only PeerParty.")
                            .font(theme::font(11.0))
                            .color(TEXT2),
                    );
                });
            ui.add_space(6.0);
        }

        if !view.invites.is_empty() {
            section_card(ui, |ui| {
                ui.label(egui::RichText::new("Pending Invites").font(theme::strong(12.5)).color(ACCENT_HI));
                for inv in &view.invites {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(format!("{} → P{}", inv.from, inv.copy_idx + 1)).color(TEXT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if small_btn(ui, "Decline", false) {
                                actions.push(ShellAction::DeclineInvite(inv.copy_idx, inv.seq));
                            }
                            if small_btn(ui, "Accept", true) {
                                actions.push(ShellAction::AcceptInvite(inv.copy_idx, inv.seq));
                            }
                        });
                    });
                }
            });
            ui.add_space(6.0);
        }

        section_card(ui, |ui| {
            ui.label(egui::RichText::new("Local Players").font(theme::strong(12.5)).color(TEXT2));
            ui.add_space(4.0);
            for p in &view.players {
                let col = PLAYER_COLORS[p.index % PLAYER_COLORS.len()];
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("P{}", p.index + 1)).font(theme::strong(12.5)).color(col));
                    let name = if p.gone { format!("{} (closed)", p.name) } else { p.name.clone() };
                    ui.add(egui::Label::new(egui::RichText::new(name).color(if p.gone { TEXT3 } else { TEXT })).truncate());
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if !p.gone {
                            if small_btn(ui, if p.zoomed { "Unzoom" } else { "Zoom" }, p.zoomed) {
                                actions.push(ShellAction::ToggleZoom(p.index));
                            }
                            if small_btn(ui, if p.muted { "Muted" } else { "Sound" }, p.muted) {
                                actions.push(ShellAction::ToggleMute(p.index));
                            }
                        }
                    });
                });
            }
        });

        ui.add_space(6.0);
        section_card(ui, |ui| {
            ui.label(egui::RichText::new("Network Peers").font(theme::strong(12.5)).color(TEXT2));
            if view.peers.is_empty() {
                ui.label(egui::RichText::new("No other PCs found on LAN / room yet.").font(theme::font(11.5)).color(TEXT3));
            } else {
                for peer in &view.peers {
                    ui.horizontal(|ui| {
                        let tag = if peer.remote { "Online" } else { "LAN" };
                        ui.label(egui::RichText::new(format!("{} · {tag}", peer.name)).color(TEXT));
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if peer.in_lobby && small_btn(ui, "Join", true) {
                                actions.push(ShellAction::JoinPeer(peer.id.clone()));
                            }
                            if small_btn(ui, "Invite", false) {
                                actions.push(ShellAction::InvitePeer(peer.id.clone()));
                            }
                        });
                    });
                }
            }
        });

        ui.add_space(10.0);
        ui.horizontal(|ui| {
            if small_btn(ui, if view.voice_muted { "Voice: Muted" } else { "Voice: Live" }, !view.voice_muted) {
                actions.push(ShellAction::ToggleVoiceMute);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let lbl = if self.confirm_close { "Confirm Close All" } else { "Close Session" };
                let btn = egui::Button::new(egui::RichText::new(lbl).font(theme::strong(12.0)).color(Color32::WHITE))
                    .fill(if self.confirm_close { DANGER } else { CARD_HI })
                    .corner_radius(CornerRadius::same(7));
                if ui.add(btn).clicked() {
                    if self.confirm_close {
                        actions.push(ShellAction::CloseSession);
                        self.confirm_close = false;
                    } else {
                        self.confirm_close = true;
                    }
                }
            });
        });
    }

    fn draw_inputs_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, actions: &mut Vec<ShellAction>) {
        ui.label(egui::RichText::new("Live Input Seats").font(theme::strong(15.0)).color(TEXT));
        ui.label(egui::RichText::new("Press any button on a controller to light up its seat beside the live screens.").font(theme::font(11.5)).color(TEXT3));
        ui.add_space(8.0);

        section_card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if small_btn(ui, if view.kbm_off { "KB+M in Games: Off" } else { "KB+M in Games: On" }, !view.kbm_off) {
                    actions.push(ShellAction::ToggleKbmOff);
                }
                if !view.kbm_off {
                    let next_kbm = match view.kbm_player {
                        Some(k) if k + 1 < view.player_count => Some(k + 1),
                        _ => Some(0),
                    };
                    let lbl = match view.kbm_player {
                        Some(k) => format!("KB+M: P{} (Next)", k + 1),
                        None => "KB+M: Assign P1".into(),
                    };
                    if small_btn(ui, &lbl, view.kbm_player.is_some()) {
                        actions.push(ShellAction::HandKbm(next_kbm));
                    }
                }
            });
        });

        ui.add_space(6.0);
        for p in &view.players {
            let col = PLAYER_COLORS[p.index % PLAYER_COLORS.len()];
            let lit = p.pad_pressed;
            let swap_sel = self.swap_from == Some(p.index);
            egui::Frame::new()
                .fill(if lit { col.gamma_multiply(0.22) } else { CARD })
                .stroke(Stroke::new(if lit || swap_sel { 1.8 } else { 1.0 }, if swap_sel { WARN } else if lit { col } else { BORDER }))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(egui::Margin::symmetric(10, 8))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(egui::RichText::new(format!("P{}", p.index + 1)).font(theme::strong(13.0)).color(col));
                        ui.label(egui::RichText::new(&p.name).font(theme::strong(12.5)).color(TEXT));
                        if lit {
                            ui.label(egui::RichText::new("● ACTIVE").font(theme::strong(10.5)).color(GOOD));
                        }
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if p.has_pad && small_btn(ui, "Free", false) {
                                actions.push(ShellAction::FreeSeat(p.index));
                            }
                            let swap_lbl = match self.swap_from {
                                Some(a) if a == p.index => "Cancel",
                                Some(_) => "Swap Here",
                                None => "Swap",
                            };
                            if small_btn(ui, swap_lbl, swap_sel) {
                                match self.swap_from.take() {
                                    Some(a) if a == p.index => {}
                                    Some(a) => actions.push(ShellAction::SwapSeats(a, p.index)),
                                    None => self.swap_from = Some(p.index),
                                }
                            }
                        });
                    });
                    ui.label(egui::RichText::new(&p.input_label).font(theme::font(11.5)).color(TEXT2));
                });
            ui.add_space(4.0);
        }
    }

    fn draw_performance_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, perf: &PerfSnapshot, actions: &mut Vec<ShellAction>) {
        ui.label(egui::RichText::new("Live Performance").font(theme::strong(15.0)).color(TEXT));
        ui.add_space(6.0);

        // 1. Diagnostic Issue Callouts (e.g. uneven framerates, VRAM pressure, CPU contention).
        if !perf.issues.is_empty() {
            for issue in &perf.issues {
                let col = match issue.severity {
                    IssueSeverity::Warning => WARN,
                    IssueSeverity::Info => ACCENT_HI,
                };
                egui::Frame::new()
                    .fill(col.gamma_multiply(0.14))
                    .stroke(Stroke::new(1.2, col))
                    .corner_radius(CornerRadius::same(9))
                    .inner_margin(egui::Margin::same(10))
                    .show(ui, |ui| {
                        ui.label(egui::RichText::new(&issue.title).font(theme::strong(12.5)).color(col));
                        ui.label(egui::RichText::new(&issue.detail).font(theme::font(11.5)).color(TEXT));
                    });
                ui.add_space(4.0);
            }
        } else {
            egui::Frame::new()
                .fill(GOOD.gamma_multiply(0.12))
                .stroke(Stroke::new(1.0, GOOD.gamma_multiply(0.5)))
                .corner_radius(CornerRadius::same(9))
                .inner_margin(egui::Margin::symmetric(10, 7))
                .show(ui, |ui| {
                    ui.label(egui::RichText::new("✓ All copies pacing evenly — no bottlenecks detected").font(theme::strong(12.0)).color(GOOD));
                });
            ui.add_space(6.0);
        }

        // 2. System & GPU memory summary.
        section_card(ui, |ui| {
            let sys = &perf.system;
            ui.label(egui::RichText::new(format!("System · {} logical cores · {} Hz display", sys.logical_cores, sys.target_hz)).font(theme::strong(12.0)).color(TEXT2));
            if sys.vram_budget_mib > 0 {
                let frac = (sys.vram_used_mib as f32 / sys.vram_budget_mib as f32).clamp(0.0, 1.0);
                meter_row(ui, "GPU VRAM", &format!("{} / {} MiB", sys.vram_used_mib, sys.vram_budget_mib), frac, if frac > 0.88 { WARN } else { ACCENT });
            }
            if sys.ram_total_mib > 0 {
                let frac = (sys.ram_used_mib as f32 / sys.ram_total_mib as f32).clamp(0.0, 1.0);
                meter_row(ui, "System RAM", &format!("{} / {} MiB", sys.ram_used_mib, sys.ram_total_mib), frac, ACCENT_HI);
            }
        });
        ui.add_space(6.0);

        // 3. Per-copy live FPS, frame time, CPU, threads, RAM, and capture mode.
        section_card(ui, |ui| {
            ui.label(egui::RichText::new("Per-Player Telemetry").font(theme::strong(12.0)).color(TEXT2));
            ui.add_space(4.0);
            for c in &perf.copies {
                let col = PLAYER_COLORS[c.index % PLAYER_COLORS.len()];
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(format!("P{}", c.index + 1)).font(theme::strong(12.5)).color(col));
                    let fps_str = if c.gone {
                        "Closed".into()
                    } else if c.fps >= 0.5 {
                        format!("{:.0} FPS ({:.1} ms)", c.fps, c.frame_ms)
                    } else {
                        "Starting…".into()
                    };
                    ui.label(egui::RichText::new(fps_str).font(theme::strong(12.0)).color(TEXT));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(egui::RichText::new(c.capture.label()).font(theme::font(11.0)).color(TEXT3));
                    });
                });
                if !c.gone {
                    let api_str = if c.api.is_empty() { String::new() } else { format!(" · {}", c.api.to_uppercase()) };
                    let vp_str = if c.viewport.0 > 0 { format!(" · {}×{}", c.viewport.0, c.viewport.1) } else { String::new() };
                    ui.label(
                        egui::RichText::new(format!("CPU {:.1}% · {} threads · {} MiB RAM · M{}{api_str}{vp_str}", c.cpu_pct, c.threads, c.ram_mib, c.monitor + 1))
                            .font(theme::font(11.0))
                            .color(TEXT2),
                    );
                }
                ui.add_space(3.0);
            }
        });
        ui.add_space(6.0);

        // 4. Live Pacing & Quality Controls.
        section_card(ui, |ui| {
            ui.label(egui::RichText::new("Live Pacing & Quality").font(theme::strong(12.0)).color(TEXT2));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("VSync:").font(theme::font(11.5)).color(TEXT2));
                for (lbl, mode) in [("Full", StudioSync::Full), ("1/2", StudioSync::Half), ("1/3", StudioSync::Third), ("Off", StudioSync::Off)] {
                    if small_btn(ui, lbl, view.sync == mode) {
                        actions.push(ShellAction::SetSync(mode));
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("FPS Cap:").font(theme::font(11.5)).color(TEXT2));
                for (lbl, cap) in [("Auto", 0u16), ("30", 30), ("45", 45), ("60", 60), ("120", 120)] {
                    if small_btn(ui, lbl, view.fps_cap == cap) {
                        actions.push(ShellAction::SetFpsCap(cap));
                    }
                }
            });
            ui.add_space(3.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(egui::RichText::new("Scale:").font(theme::font(11.5)).color(TEXT2));
                for pct in [100u8, 85, 75, 65] {
                    if small_btn(ui, &format!("{pct}%"), view.render_scale == pct) {
                        actions.push(ShellAction::SetRenderScale(pct));
                    }
                }
                if small_btn(ui, if view.upscale { "Sharp CAS: On" } else { "Sharp CAS: Off" }, view.upscale) {
                    actions.push(ShellAction::SetUpscale(!view.upscale));
                }
            });
        });
    }

    fn draw_together_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, actions: &mut Vec<ShellAction>) {
        ui.label(egui::RichText::new("Play Together").font(theme::strong(15.0)).color(TEXT));
        ui.add_space(6.0);
        section_card(ui, |ui| {
            ui.label(egui::RichText::new("Friends Online (Room Code)").font(theme::strong(12.5)).color(TEXT2));
            ui.add_space(4.0);
            if let Some(code) = &view.room_code {
                ui.horizontal(|ui| {
                    ui.label(egui::RichText::new(code).font(theme::strong(18.0)).color(ACCENT_HI));
                    if small_btn(ui, "Copy", true) {
                        actions.push(ShellAction::CopyRoomCode(code.clone()));
                    }
                    if small_btn(ui, "Leave", false) {
                        actions.push(ShellAction::LeaveRoom);
                    }
                });
            } else if small_btn(ui, "Create Room Code", true) {
                actions.push(ShellAction::CreateRoom);
            }
        });
        ui.add_space(6.0);
        section_card(ui, |ui| {
            ui.label(egui::RichText::new("Online Discovery").font(theme::strong(12.5)).color(TEXT2));
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if small_btn(ui, if view.public_on { "Public Sessions: On" } else { "Public Sessions: Off" }, view.public_on) {
                    actions.push(ShellAction::TogglePublic);
                }
                if small_btn(ui, if view.internet_paused { "Internet: Paused" } else { "Internet: Active" }, !view.internet_paused) {
                    actions.push(ShellAction::ToggleInternetPause);
                }
            });
        });
    }

    fn draw_settings_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, actions: &mut Vec<ShellAction>) {
        ui.label(egui::RichText::new("Live Session Settings").font(theme::strong(15.0)).color(TEXT));
        ui.add_space(6.0);
        section_card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                if small_btn(ui, if view.animations { "Zoom Animations: On" } else { "Zoom Animations: Off" }, view.animations) {
                    actions.push(ShellAction::ToggleAnimations);
                }
                if small_btn(ui, if view.auto_accept { "Auto-Accept Invites: On" } else { "Auto-Accept Invites: Off" }, view.auto_accept) {
                    actions.push(ShellAction::ToggleAutoAccept);
                }
            });
            ui.add_space(6.0);
            ui.label(egui::RichText::new("Changes here apply immediately to the live session and save to ui.json.").font(theme::font(11.5)).color(TEXT3));
        });
    }

    fn draw_library_notice(&mut self, ui: &mut egui::Ui, screen: Vec2, view: &ShellSessionView, actions: &mut Vec<ShellAction>, ask_close_shell: &mut bool) {
        let rect = Rect::from_min_max(pos2(24.0, TOP_BAR_H + 18.0), pos2(screen.x - 24.0, screen.y - 24.0));
        egui::Area::new(egui::Id::unique("shell-library-embedded"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .show(ui.ctx(), |ui| {
                ui.set_min_size(rect.size());
                ui.set_max_size(rect.size());
                egui::Frame::new()
                    .fill(BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::same(18))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.label(egui::RichText::new(format!("{} is live in the background", view.game_name)).font(theme::strong(14.0)).color(TEXT));
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                if small_btn(ui, "▶ Return to Game", true) {
                                    *ask_close_shell = true;
                                }
                                if small_btn(ui, "Close Session & Switch Game", false) {
                                    actions.push(ShellAction::CloseSession);
                                }
                            });
                        });
                    });
            });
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

fn section_card(ui: &mut egui::Ui, body: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new()
        .fill(CARD)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(9))
        .inner_margin(egui::Margin::same(10))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            body(ui);
        });
}

fn small_btn(ui: &mut egui::Ui, label: &str, active: bool) -> bool {
    let btn = egui::Button::new(egui::RichText::new(label).font(theme::strong(11.5)).color(if active { Color32::WHITE } else { TEXT }))
        .fill(if active { ACCENT } else { CARD_HI })
        .stroke(if active { Stroke::NONE } else { Stroke::new(1.0, BORDER) })
        .corner_radius(CornerRadius::same(6));
    ui.add(btn).clicked()
}

fn draw_gpu_cursor(ctx: &egui::Context, tip: Pos2) {
    let p = ctx.layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::unique("shell-gpu-cursor")));
    // Two convex parts so the arrow's notch stays sharp instead of being filled by a convex fan.
    let head = vec![tip, tip + vec2(0.0, 17.5), tip + vec2(5.0, 13.0), tip + vec2(12.5, 12.2)];
    let tail = vec![tip + vec2(4.4, 12.5), tip + vec2(7.6, 19.6), tip + vec2(10.3, 18.3), tip + vec2(7.1, 11.6)];
    let shadow_off = vec2(1.2, 1.4);
    let shadow = Color32::from_rgba_unmultiplied(0, 0, 0, 140);
    p.add(egui::Shape::convex_polygon(head.iter().map(|&v| v + shadow_off).collect(), shadow, Stroke::NONE));
    p.add(egui::Shape::convex_polygon(tail.iter().map(|&v| v + shadow_off).collect(), shadow, Stroke::NONE));
    p.add(egui::Shape::convex_polygon(tail, Color32::WHITE, Stroke::new(1.2, Color32::BLACK)));
    p.add(egui::Shape::convex_polygon(head, Color32::WHITE, Stroke::new(1.4, Color32::BLACK)));
}

fn meter_row(ui: &mut egui::Ui, label: &str, value: &str, frac: f32, color: Color32) {
    ui.add_space(3.0);
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(label).font(theme::font(11.5)).color(TEXT2));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(egui::RichText::new(value).font(theme::strong(11.5)).color(TEXT));
        });
    });
    let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), 6.0), egui::Sense::hover());
    ui.painter().rect_filled(r, 3.0, CARD_HI);
    let fill = Rect::from_min_size(r.min, vec2(r.width() * frac.clamp(0.0, 1.0), r.height()));
    ui.painter().rect_filled(fill, 3.0, color);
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
        assert!(session.width() < screen.x * 0.70 && session.width() > screen.x * 0.50);
        // Preserves 16:9 monitor aspect ratio accurately.
        let ratio = session.width() / session.height();
        assert!((ratio - 16.0 / 9.0).abs() < 0.02, "ratio={ratio}");

        let layout = compute_stage_rect(screen, ShellTab::Layout, 1.0);
        assert!(layout.width() > session.width(), "Layout tab should give a wider hero stage than side-panel tabs");
        assert!(layout.top() >= TOP_BAR_H + 60.0);

        let mid = compute_stage_rect(screen, ShellTab::Session, 0.5);
        assert!(mid.width() < full.width() && mid.width() > session.width());
    }

    #[test]
    fn shell_ui_renders_all_tabs_and_animates_open_close() {
        let mut shell = ShellUi::new(true);
        let slots = vec![PaneSlot::new(peerparty_protocol::session::NormRect::FULL)];
        shell.open(ShellTab::Performance, slots, StudioSync::Full, false, (1920, 1080), 1.0, Some((600, 400)), 0, true);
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
            animations: false,
            monitor_count: 2,
            render_scale: 100,
            upscale: true,
            ..Default::default()
        };
        let perf = PerfSnapshot::default();
        for &tab in ShellTab::tabs(true) {
            shell.tab = tab;
            let (_, layer, stage_px) = shell.tick((1920, 1080), 1.0, 1.0, StudioPad::default(), &info, &view, &perf, true);
            assert!(layer.is_some());
            assert!(stage_px.is_some());
            if let Some((_, mut td)) = layer {
                td.clear();
            }
        }
        let close_actions = shell.begin_close(&info);
        assert!(close_actions.iter().any(|a| matches!(a, ShellAction::Resume)));
        assert!(!shell.is_visible());
    }
}

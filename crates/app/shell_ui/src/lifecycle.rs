//! Shell lifecycle methods (`open`, `open_launching`, `begin_close`, `close_now`,
//! `advance_stage`, OS sync helpers, and texture eviction) extracted from `lib.rs`.

use std::time::Instant;

use eframe::egui::{self, Key, Modifiers, Pos2, Rect, pos2, vec2};
use peerparty_protocol::session::PaneSlot;

use super::inputs::{owner_of_device, step_target_pane};
use super::{
    ShellAction, ShellMode, ShellPhase, ShellSessionView, ShellTab, ShellUi, ZOOM_IN_MS,
    ZOOM_OUT_MS, compute_stage_rect, compute_stage_rect_for_aspect, input,
};
use peerparty_layout::{StudioInfo, StudioPad, StudioSync};
use peerparty_rt::t;
use peerparty_ui_kit::theme::ACCENT_HI;
use peerparty_ui_kit::widgets;

pub(super) struct EscDismissFlags {
    pub(super) modal_open: bool,
    pub(super) popup_open: bool,
    pub(super) wants_kb: bool,
    pub(super) push_release: bool,
}

/// Parameters for [`ShellUi::open`] and [`ShellUi::open_launching`].
pub struct ShellOpenArgs {
    /// Initial layout pane slots.
    pub slots: Vec<PaneSlot>,
    /// Initial Layout Studio synchronization mode (reserved; `ShellUi::open` currently
    /// leaves sync owned by the host's `ShellPerfView`).
    pub sync: StudioSync,
    /// Whether zoom/glide animations are enabled.
    pub animations: bool,
    /// Host monitor client size in physical pixels.
    pub screen_px: (u32, u32),
    /// Host monitor DPI scaling factor.
    pub dpi_scale: f32,
    /// User overlay scaling multiplier.
    pub overlay_scale: f32,
    /// Cursor position relative to the host monitor in physical pixels.
    pub cursor_rel_px: Option<(i32, i32)>,
    /// Initially held controller buttons bitmask.
    pub initial_pad: u32,
    /// Whether to show the pointer cursor on open.
    pub show_pointer: bool,
}

impl ShellUi {
    /// Opens the unified shell immediately in framed `Players` launch mode (`stage_t = 1.0`,
    /// zero jump from the desktop launching bridge) and arms automatic zoom-in once the
    /// live game panes start rendering.
    pub fn open_launching(&mut self, args: ShellOpenArgs) {
        let screen_px = args.screen_px;
        self.open(ShellTab::Players, args);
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
    pub fn open(&mut self, tab: ShellTab, args: ShellOpenArgs) {
        let ShellOpenArgs {
            slots,
            sync: _,
            animations,
            screen_px,
            dpi_scale,
            overlay_scale,
            cursor_rel_px,
            initial_pad,
            show_pointer,
        } = args;
        self.mode = ShellMode::Session;
        self.tab = if self.tabs().contains(&tab) {
            tab
        } else {
            ShellTab::Players
        };
        self.active = true;
        self.phase = ShellPhase::Open {
            gliding: false,
            launch_started: None,
        };
        self.feedback.animations = animations;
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
        let dummy = peerparty_display::desktop::Rect {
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
        self.studio.open(slots, 0, dummy, overlay_scale, init_pad);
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
            self.input.mods.shift_down = peerparty_display::desktop::key_down(0x10);
            self.input.mods.ctrl_down = peerparty_display::desktop::key_down(0x11);
            self.input.mods.shift_from_os = self.input.mods.shift_down;
            self.input.mods.ctrl_from_os = self.input.mods.ctrl_down;
            self.input.mods.alt_down =
                input::alt_down() || peerparty_display::desktop::key_down(0x12);
            self.input.tab_armed = !peerparty_display::desktop::key_down(0x09);
        } else {
            self.input.mods.shift_down = false;
            self.input.mods.ctrl_down = false;
            self.input.mods.shift_from_os = false;
            self.input.mods.ctrl_from_os = false;
            self.input.mods.alt_down = false;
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
    pub fn begin_close(&mut self, _info: &StudioInfo) -> Vec<ShellAction> {
        let mut out: Vec<ShellAction> = self
            .studio
            .save_actions()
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
        if !self.feedback.animations {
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
        self.input.mods.shift_from_os = false;
        self.input.mods.ctrl_from_os = false;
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
    pub(super) fn advance_stage(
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
            if self.feedback.animations {
                self.stage_t = (self.stage_t + dt_ms / ZOOM_OUT_MS).min(1.0);
            } else {
                self.stage_t = 1.0;
            }
        } else {
            if self.feedback.animations {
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
            if self.feedback.animations && self.stage_t >= 0.999 && self.tab != ShellTab::Library {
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
        c: &peerparty_gfx::raster::Canvas,
    ) -> Option<std::sync::Arc<peerparty_gfx::vkblit::OverlayPixels>> {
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
        Some(std::sync::Arc::new(peerparty_gfx::vkblit::OverlayPixels {
            width: c.w as u32,
            height: c.h as u32,
            rgba,
        }))
    }

    /// Returns the cached premultiplied RGBA8 overlay pixels only when the software canvas
    /// was redrawn or invalidated since the last call, avoiding per-tick CPU swizzling and
    /// full-screen Vulkan re-uploads while idle on Linux/SteamOS.
    #[cfg(unix)]
    pub fn take_overlay_pixels(
        &mut self,
    ) -> Option<std::sync::Arc<peerparty_gfx::vkblit::OverlayPixels>> {
        if !self.cache.overlay_dirty {
            return None;
        }
        self.cache.overlay_dirty = false;
        self.cache.overlay_rgba.clone()
    }

    pub(super) fn current_modifiers(&self) -> Modifiers {
        let global = input::allow_global_key_poll();
        let ctrl =
            self.input.mods.ctrl_down || (global && peerparty_display::desktop::key_down(0x11));
        let shift =
            self.input.mods.shift_down || (global && peerparty_display::desktop::key_down(0x10));
        let alt = self.input.mods.alt_down
            || (global && (input::alt_down() || peerparty_display::desktop::key_down(0x12)));
        Modifiers {
            alt,
            ctrl,
            shift,
            mac_cmd: false,
            command: ctrl,
        }
    }

    pub(super) fn dismiss_topmost(
        &mut self,
        flags: EscDismissFlags,
        events: &mut Vec<egui::Event>,
        reason: &'static str,
        close_reason: &mut Option<&'static str>,
    ) {
        let EscDismissFlags {
            modal_open,
            popup_open,
            wants_kb,
            push_release,
        } = flags;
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
            *close_reason = Some(reason);
        }
    }

    pub(super) fn handle_esc_dismiss(
        &mut self,
        esc_handled: &mut bool,
        flags: EscDismissFlags,
        events: &mut Vec<egui::Event>,
        close_reason: &mut Option<&'static str>,
    ) {
        if *esc_handled {
            return;
        }
        *esc_handled = true;
        self.dismiss_topmost(flags, events, "Esc", close_reason);
    }

    pub(super) fn handle_inputs_targeting_key(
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
            0x25 => Some(peerparty_input::pad::LEFT),
            0x26 => Some(peerparty_input::pad::UP),
            0x27 => Some(peerparty_input::pad::RIGHT),
            0x28 => Some(peerparty_input::pad::DOWN),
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

    pub(super) fn commit_target_pane_unassign(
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
}

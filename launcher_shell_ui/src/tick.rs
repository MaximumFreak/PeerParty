use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Modifiers, OutputCommand, Pos2, Rect, pos2, vec2};

use super::chrome::draw_gpu_cursor;
use super::geometry::{vk_to_key, vk_to_text};
use super::inputs::{owner_of_device, step_target_pane};
use super::{
    AUTO_ZOOM_READY_HOLD_SECS, ShellAction, ShellPhase, ShellSessionView, ShellTab, ShellUi,
};
use peerparty_launcher_display::desktop;
use peerparty_launcher_gfx::gpu_egui;
use peerparty_launcher_input::pad;
use peerparty_launcher_layout::{StudioAction, StudioInfo, StudioPad};
use peerparty_launcher_perf::PerfSnapshot;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::theme::ACCENT_HI;
use peerparty_launcher_ui_kit::widgets;

#[cfg(unix)]
use peerparty_launcher_display::unix::input;
#[cfg(windows)]
use peerparty_launcher_input::input;

#[derive(Clone, Copy)]
struct TickUiState {
    accept_input: bool,
    wants_kb: bool,
    popup_open: bool,
    modal_open: bool,
    modal_or_popup: bool,
    pad_scrolling: bool,
    stick_active: bool,
}

struct TickDispatch<'a> {
    events: &'a mut Vec<egui::Event>,
    actions: &'a mut Vec<ShellAction>,
    close_reason: &'a mut Option<&'static str>,
}

struct RawInputEnv<'a> {
    screen: egui::Vec2,
    ppp: f32,
    hwnd: usize,
    studio_info: &'a StudioInfo,
    view: &'a ShellSessionView,
}

#[derive(Default)]
struct PointerStep {
    pressed_now: bool,
    released_now: bool,
    moved_now: bool,
}

const PREP_ACCEPT_INPUT: u8 = 1 << 0;
const PREP_GLOBAL_POLL: u8 = 1 << 1;
const PREP_ALT_NOW: u8 = 1 << 2;
const PREP_ESC_NOW: u8 = 1 << 3;
const PREP_PAD_SCROLLING: u8 = 1 << 4;
const PREP_STICK_ACTIVE: u8 = 1 << 5;
const PREP_CLOSE_HOLDING: u8 = 1 << 6;
const PREP_NON_GEN_DIRTY: u8 = 1 << 7;

/// Pre-checked shell frame state produced by [`ShellUi::prepare_tick`] when a redraw or
/// view/perf comparison is needed. Returning `None` from `prepare_tick` lets the host skip
/// constructing `StudioInfo` and `ShellSessionView` on idle 30 Hz Full Menu ticks.
pub struct PreparedTick {
    screen_px: (u32, u32),
    w: u32,
    h: u32,
    ppp: f32,
    pad: StudioPad,
    raw_inputs: Vec<input::Input>,
    flags: u8,
    view_gen: Option<u64>,
    perf_gen: Option<u64>,
}

impl<A: crate::embedded::EmbeddedApp> ShellUi<A> {
    /// Checks whether the Unified Zoom-Out Shell needs a frame update given lightweight
    /// input/display state and monotonic `(view_gen, perf_gen)` counters.
    ///
    /// Returns `None` on idle ticks when nothing changed since the last rendered frame,
    /// allowing the host to skip building and deep-cloning `StudioInfo` and `ShellSessionView`.
    pub fn prepare_tick(
        &mut self,
        screen_px: (u32, u32),
        dpi_scale: f32,
        overlay_scale: f32,
        pad: StudioPad,
        view_gen: u64,
        perf_gen: u64,
        accept_input: bool,
    ) -> Option<PreparedTick> {
        self.prepare_tick_inner(
            screen_px,
            dpi_scale,
            overlay_scale,
            pad,
            Some((view_gen, perf_gen)),
            accept_input,
        )
    }

    fn prepare_tick_inner(
        &mut self,
        screen_px: (u32, u32),
        dpi_scale: f32,
        overlay_scale: f32,
        pad: StudioPad,
        gens: Option<(u64, u64)>,
        accept_input: bool,
    ) -> Option<PreparedTick> {
        if !self.is_visible() {
            return None;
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
        let embedded_changed = if matches!(
            self.tab,
            ShellTab::Library | ShellTab::Players | ShellTab::Settings
        ) {
            let ctx_step = self.ctx.clone();
            self.ensure_app().step_embedded(&ctx_step)
        } else {
            false
        };
        let global_poll = input::allow_global_key_poll();
        let alt_now = if !accept_input {
            false
        } else if global_poll {
            input::alt_down() || desktop::key_down(0x12)
        } else {
            self.input.alt_down
        };
        let esc_now = if accept_input {
            input::global_esc_down()
        } else {
            false
        };
        let wakeup_due = self.next_wakeup().is_some_and(|at| Instant::now() >= at);
        let pad_scrolling = accept_input
            && self.is_opening()
            && self.tab != ShellTab::Layout
            && pad.ry.abs() > 0.25;
        let stick_active = (accept_input
            && self.tab == ShellTab::Layout
            && (pad.rx.abs() > 0.15 || pad.ry.abs() > 0.15))
            || pad_scrolling;
        let close_holding = accept_input
            && self.is_opening()
            && self.tab == ShellTab::Players
            && self.confirm_close.is_some()
            && self.input.last_nav_was_pad
            && ((pad.buttons & pad::SOUTH != 0) || self.close_hold.is_animating(Instant::now()));
        let non_gen_dirty = !self.cache.has_rendered_frame
            || self.cache.dirty
            || self.is_animating()
            || self.tab != self.cache.last_tab
            || accept_input != self.cache.last_accept_input
            || !raw_inputs.is_empty()
            || alt_now != self.input.alt_down
            || (esc_now && !self.input.esc_prev)
            || (accept_input && pad != self.cache.last_pad)
            || stick_active
            || close_holding
            || screen_px != self.cache.last_screen_px
            || ppp.to_bits() != self.cache.last_ppp_bits
            || wakeup_due
            || embedded_changed;
        if let Some((view_gen, perf_gen)) = gens {
            let gen_dirty = self.cache.last_view_gen != Some(view_gen)
                || self.cache.last_perf_gen != Some(perf_gen);
            if !non_gen_dirty && !gen_dirty {
                self.input.esc_prev = esc_now;
                return None;
            }
        }
        let mut flags = 0u8;
        if accept_input {
            flags |= PREP_ACCEPT_INPUT;
        }
        if global_poll {
            flags |= PREP_GLOBAL_POLL;
        }
        if alt_now {
            flags |= PREP_ALT_NOW;
        }
        if esc_now {
            flags |= PREP_ESC_NOW;
        }
        if pad_scrolling {
            flags |= PREP_PAD_SCROLLING;
        }
        if stick_active {
            flags |= PREP_STICK_ACTIVE;
        }
        if close_holding {
            flags |= PREP_CLOSE_HOLDING;
        }
        if non_gen_dirty {
            flags |= PREP_NON_GEN_DIRTY;
        }
        Some(PreparedTick {
            screen_px,
            w,
            h,
            ppp,
            pad,
            raw_inputs,
            flags,
            view_gen: gens.map(|(v, _)| v),
            perf_gen: gens.map(|(_, p)| p),
        })
    }

    /// Runs one interactive frame of the Unified Zoom-Out Shell.
    ///
    /// Returns `(actions, gpu_layer_and_delta, stage_rect_px)`. On Windows (`gpu_mode == true`),
    /// returns the tessellated `(EguiLayer, TexturesDelta)` for zero-copy HDR/SDR D3D11 Layer 2;
    /// on Linux (`gpu_mode == false`), renders into `self.render.canvas` for `take_overlay_pixels()`.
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
    ) -> (
        Vec<ShellAction>,
        Option<(gpu_egui::EguiLayer, egui::TexturesDelta)>,
        Option<[f32; 4]>,
    ) {
        let Some(prepared) =
            self.prepare_tick_inner(screen_px, dpi_scale, overlay_scale, pad, None, accept_input)
        else {
            return (Vec::new(), None, None);
        };
        self.finish_tick(prepared, time, studio_info, view, perf, gpu_mode, hwnd)
    }

    /// Completes a frame previously gated by [`Self::prepare_tick`].
    pub fn finish_tick(
        &mut self,
        prepared: PreparedTick,
        time: f64,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        gpu_mode: bool,
        hwnd: usize,
    ) -> (
        Vec<ShellAction>,
        Option<(gpu_egui::EguiLayer, egui::TexturesDelta)>,
        Option<[f32; 4]>,
    ) {
        let accept_input = prepared.flags & PREP_ACCEPT_INPUT != 0;
        let global_poll = prepared.flags & PREP_GLOBAL_POLL != 0;
        let alt_now = prepared.flags & PREP_ALT_NOW != 0;
        let esc_now = prepared.flags & PREP_ESC_NOW != 0;
        let pad_scrolling = prepared.flags & PREP_PAD_SCROLLING != 0;
        let stick_active = prepared.flags & PREP_STICK_ACTIVE != 0;
        let close_holding = prepared.flags & PREP_CLOSE_HOLDING != 0;
        let non_gen_dirty = prepared.flags & PREP_NON_GEN_DIRTY != 0;
        let PreparedTick {
            screen_px,
            w,
            h,
            ppp,
            pad,
            raw_inputs,
            view_gen,
            perf_gen,
            ..
        } = prepared;
        let needs_redraw = non_gen_dirty
            || self.cache.last_view.as_ref() != Some(view)
            || self.cache.last_studio_info.as_ref() != Some(studio_info)
            || self.cache.last_perf.as_ref() != Some(perf);
        if !needs_redraw {
            self.input.esc_prev = esc_now;
            self.cache.last_view_gen = view_gen;
            self.cache.last_perf_gen = perf_gen;
            return (Vec::new(), None, self.cache.last_stage_px);
        }

        let screen = vec2(w as f32 / ppp, h as f32 / ppp);
        let Some((stage_rect, stage_px)) = self.advance_stage((w, h), studio_info.screen, ppp)
        else {
            self.cache.has_rendered_frame = false;
            self.cache.last_stage_px = None;
            return (Vec::new(), None, None);
        };
        let stage_px = Some(stage_px);

        let mut actions = Vec::new();
        let mut events = Vec::new();
        let mut close_reason: Option<&'static str> = None;
        let prev_mon = self.studio.active_monitor;

        let wants_kb = widgets::focused_is_text_edit(&self.ctx);
        let popup_open = egui::Popup::is_any_open(&self.ctx);
        let modal_open = self.app.as_ref().is_some_and(|a| a.has_embedded_modal());
        let modal_or_popup = popup_open || modal_open;
        let ui_state = TickUiState {
            accept_input,
            wants_kb,
            popup_open,
            modal_open,
            modal_or_popup,
            pad_scrolling,
            stick_active,
        };

        if !accept_input {
            self.input.shift_down = false;
            self.input.ctrl_down = false;
            self.input.shift_from_os = false;
            self.input.ctrl_from_os = false;
            self.input.tab_armed = true;
        } else if global_poll {
            if !self.input.tab_armed && !desktop::key_down(0x09) {
                self.input.tab_armed = true;
            }
            if self.input.shift_from_os && !desktop::key_down(0x10) {
                self.input.shift_down = false;
                self.input.shift_from_os = false;
            }
            if self.input.ctrl_from_os && !desktop::key_down(0x11) {
                self.input.ctrl_down = false;
                self.input.ctrl_from_os = false;
            }
        }
        if alt_now != self.input.alt_down {
            self.input.alt_down = alt_now;
            self.cache.dirty = true;
        }
        let mut esc_handled = false;
        if accept_input {
            if esc_now && !self.input.esc_prev {
                self.handle_esc_dismiss(
                    &mut esc_handled,
                    modal_open,
                    popup_open,
                    wants_kb,
                    true,
                    &mut events,
                    &mut close_reason,
                );
            }
            self.input.esc_prev = esc_now;
        }

        let held_dirs = {
            let mut out = TickDispatch {
                events: &mut events,
                actions: &mut actions,
                close_reason: &mut close_reason,
            };
            self.handle_pad_input(pad, studio_info, view, ui_state, &mut out)
        };
        let ptr = {
            let env = RawInputEnv {
                screen,
                ppp,
                hwnd,
                studio_info,
                view,
            };
            let mut out = TickDispatch {
                events: &mut events,
                actions: &mut actions,
                close_reason: &mut close_reason,
            };
            self.handle_raw_inputs(raw_inputs, &env, ui_state, &mut esc_handled, &mut out)
        };
        if (ptr.moved_now || ptr.pressed_now) && self.studio.is_pad_adjusting() {
            self.studio.exit_pad_adjust();
        }
        // Keep egui's pointer position synced even on frames with clicks/hover but no delta move.
        if accept_input && !ptr.moved_now && self.pointer.visible {
            events.insert(0, egui::Event::PointerMoved(self.pointer.cursor));
        }
        self.studio.set_using_pad(self.input.last_nav_was_pad);
        widgets::set_pad_mode(&self.ctx, self.input.last_nav_was_pad);
        if !widgets::nav_mode() || self.ctx.memory(|m| m.focused()).is_none() {
            widgets::reset_focus_scroll(&self.ctx);
        }
        if let Some(app) = self.app.as_mut() {
            app.set_embedded_pad_mode(self.input.last_nav_was_pad);
        }

        self.update_auto_zoom(view, perf, &mut close_reason);

        if let Some(why) = close_reason
            && self.is_opening()
            && !view.closing
        {
            peerparty_launcher_rt::logging::shell_note(&format!(
                "shell_ui: begin_close triggered by {why}"
            ));
            actions.extend(self.begin_close(studio_info));
        }

        let mut raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, screen)),
            time: Some(time),
            focused: accept_input,
            events,
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);

        let cursor = self.pointer.cursor;
        let show_cursor = accept_input && self.pointer.visible && self.is_opening();
        let pointer_down = accept_input && self.pointer.down;
        let alt_down = accept_input && self.input.alt_down;
        let mut studio_actions = Vec::new();
        let prev_tab = self.tab;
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
                ptr.pressed_now,
                ptr.released_now,
                alt_down,
                &mut studio_actions,
                &mut actions,
                &mut ask_close_shell,
            );
            if gpu_mode && show_cursor && !self.pointer.hw_cursor {
                let icon = ui.ctx().output(|o| o.cursor_icon);
                draw_gpu_cursor(ui.ctx(), cursor, icon);
            }
        });
        self.pointer.last_cursor_icon = out.platform_output.cursor_icon;
        let value_changed = widgets::take_value_changed(&self.ctx);
        if std::mem::take(&mut self.input.nav_haptic_armed)
            && (self.ctx.memory(|m| m.focused()) != self.input.nav_prev_focus || value_changed)
        {
            self.emit_haptic(pad::Haptic::Tick, &mut actions);
        }
        if !accept_input || !self.is_opening() {
            self.close_hold.reset();
        }

        Self::handle_platform_commands(&out.platform_output.commands, hwnd, &mut actions);
        ask_close_shell |= self.handle_post_frame_transitions(
            studio_actions,
            prev_tab,
            prev_mon,
            studio_info,
            &mut actions,
        );
        if ask_close_shell && self.is_opening() && !view.closing {
            peerparty_launcher_rt::logging::shell_note(
                "shell_ui: begin_close triggered by UI Resume / stage click",
            );
            actions.extend(self.begin_close(studio_info));
        }

        self.last_frame = Instant::now();
        let repaint_delay = out
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.repaint_delay);
        let egui_animating = repaint_delay.is_some_and(|d| d < Duration::from_secs(1));
        self.cache.egui_fast_anim = repaint_delay.is_some_and(|d| d <= Duration::from_millis(16));
        let wakeup_due = self.next_wakeup.is_some_and(|at| self.last_frame >= at);
        self.cache.dirty = self.is_animating()
            || egui_animating
            || wakeup_due
            || (self.is_opening() && (held_dirs != 0 || stick_active || close_holding));
        self.cache.has_rendered_frame = true;
        self.cache.last_tab = self.tab;
        self.cache.last_stage_px = stage_px;
        self.cache.last_screen_px = screen_px;
        self.cache.last_ppp_bits = ppp.to_bits();
        self.cache.last_pad = pad;
        self.cache.last_view = Some(view.clone());
        self.cache.last_studio_info = Some(studio_info.clone());
        self.cache.last_perf = Some(perf.clone());
        self.cache.last_view_gen = view_gen;
        self.cache.last_perf_gen = perf_gen;
        self.cache.last_accept_input = accept_input;

        let gpu_out = self.finalize_frame_output(out, gpu_mode, (w, h), ppp, show_cursor);
        (actions, gpu_out, stage_px)
    }

    fn handle_pad_input(
        &mut self,
        pad: StudioPad,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        ui_state: TickUiState,
        out: &mut TickDispatch<'_>,
    ) -> u32 {
        // Controller LB / RB switch tabs cleanly across the top bar; B / Start resumes.
        // D-pad and left stick (already folded into UP/DOWN/LEFT/RIGHT by `Pads::poll`)
        // drive panel-first navigation with hold-to-repeat. Xbox / Guide NEVER closes the shell.
        let dir_mask = pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT;
        let pressed_pad = if ui_state.accept_input {
            pad.buttons & !self.input.pad_prev
        } else {
            0
        };
        self.input.pad_prev = pad.buttons;
        let held_dirs = if ui_state.accept_input {
            pad.buttons & dir_mask
        } else {
            0
        };
        let repeat_pad =
            if ui_state.accept_input && self.is_opening() && self.tab != ShellTab::Layout {
                self.input.pad_repeat.step(held_dirs, Instant::now())
            } else {
                self.input.pad_repeat.reset();
                0
            };
        let mut nav_fire = pressed_pad | repeat_pad;
        let layout_adjusting = self.tab == ShellTab::Layout && self.studio.is_pad_adjusting();
        let can_pad_scroll = ui_state.pad_scrolling
            && !ui_state.wants_kb
            && (!ui_state.modal_or_popup
                || (!ui_state.popup_open && self.input_stage_allows_scroll()));
        self.input.pad_scroll_y = if can_pad_scroll {
            let norm = ((pad.ry.abs() - 0.25) / 0.75).clamp(0.0, 1.0);
            pad.ry.signum() * norm.powf(1.5) * 1400.0
        } else {
            0.0
        };
        if let Some(app) = self.app.as_mut() {
            app.set_embedded_pad_scroll(self.input.pad_scroll_y);
        }
        if !(ui_state.accept_input && self.is_opening()) {
            return held_dirs;
        }
        let layout_pad_active =
            self.tab == ShellTab::Layout && (pad.lt || pad.rt || ui_state.stick_active);
        if nav_fire != 0 || layout_pad_active || can_pad_scroll {
            widgets::set_nav_mode(true);
            if !self.input.last_nav_was_pad {
                self.pointer.pad_pointer_anchor = Some(self.pointer.cursor);
            }
            self.input.last_nav_was_pad = true;
            self.pointer.visible = false;
        }
        let now_hold = Instant::now();
        let close_target = if self.tab == ShellTab::Players && self.input.last_nav_was_pad {
            self.confirm_close
                .as_ref()
                .and_then(|c| c.btn_id)
                .filter(|&id| self.ctx.memory(|m| m.focused()) == Some(id))
        } else {
            None
        };
        match self
            .close_hold
            .step_target(close_target, pad.buttons & pad::SOUTH != 0, now_hold)
        {
            peerparty_launcher_ui_kit::shared::HoldStep::Idle => {
                if self.close_hold.is_animating(now_hold) {
                    self.ctx.request_repaint_after(Duration::from_millis(16));
                    self.cache.dirty = true;
                }
            }
            peerparty_launcher_ui_kit::shared::HoldStep::Holding(haptic) => {
                if let Some(h) = haptic {
                    self.emit_haptic(h, out.actions);
                }
                self.ctx.request_repaint_after(Duration::from_millis(16));
                self.cache.dirty = true;
            }
            peerparty_launcher_ui_kit::shared::HoldStep::Completed => {
                self.emit_haptic(pad::Haptic::Launch, out.actions);
                out.actions.push(ShellAction::CloseSession);
                self.confirm_close = None;
                self.cache.dirty = true;
            }
        }
        if close_target.is_some() {
            nav_fire &= !pad::SOUTH;
        }
        if pressed_pad & pad::SOUTH != 0
            && !ui_state.modal_or_popup
            && ui_state.wants_kb
            && self.trigger_osk_now()
        {
            // Consume SOUTH so egui doesn't also see Key::Enter and unfocus the TextEdit.
            nav_fire &= !pad::SOUTH;
        }
        let tabs = ShellTab::tabs(true);
        let allow_tab_switch = !ui_state.modal_or_popup && !layout_adjusting;
        if allow_tab_switch && pressed_pad & pad::LB != 0 {
            let idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
            let next = tabs[(idx + tabs.len() - 1) % tabs.len()];
            self.studio.exit_pad_adjust();
            self.switch_tab(next, true);
            self.emit_haptic(pad::Haptic::Tick, out.actions);
        } else if allow_tab_switch && pressed_pad & pad::RB != 0 {
            let idx = tabs.iter().position(|&t| t == self.tab).unwrap_or(0);
            let next = tabs[(idx + 1) % tabs.len()];
            self.studio.exit_pad_adjust();
            self.switch_tab(next, true);
            self.emit_haptic(pad::Haptic::Tick, out.actions);
        } else if !ui_state.modal_or_popup && self.tab == ShellTab::Layout {
            if layout_adjusting
                && studio_info.monitor_count > 1
                && pressed_pad & (pad::LB | pad::RB) != 0
            {
                let mut sa = Vec::new();
                self.studio
                    .move_selected_monitor(studio_info.monitor_count, &mut sa);
                out.actions.extend(sa.into_iter().map(ShellAction::Studio));
                self.emit_haptic(pad::Haptic::Tick, out.actions);
                self.cache.dirty = true;
            } else if !layout_adjusting
                && studio_info.monitor_count > 1
                && pressed_pad & pad::BACK != 0
            {
                let mc = studio_info.monitor_count;
                self.studio
                    .set_active_monitor((self.studio.active_monitor + 1) % mc, mc);
                self.emit_haptic(pad::Haptic::Tick, out.actions);
                self.cache.dirty = true;
            } else {
                let mut studio_pad = pad;
                // LB / RB are reserved for top-level tab switching (Browse) or monitor moves (Adjust).
                studio_pad.buttons &= !(pad::LB | pad::RB);
                if studio_info.monitor_count > 1 {
                    // BACK cycles the active monitor on multi-monitor setups (matching other ShellUi tabs).
                    studio_pad.buttons &= !pad::BACK;
                }
                let mut sa = Vec::new();
                let studio_close = self.studio.handle_pad(studio_pad, studio_info, &mut sa);
                out.actions.extend(sa.into_iter().map(ShellAction::Studio));
                if pressed_pad & pad::START != 0 {
                    self.studio.exit_pad_adjust();
                    *out.close_reason = Some("controller Start");
                } else if studio_close {
                    self.studio.exit_pad_adjust();
                    *out.close_reason = Some("controller B");
                }
                if self.studio.dirty {
                    self.cache.dirty = true;
                }
            }
        } else if !ui_state.modal_or_popup
            && !ui_state.wants_kb
            && self.tab == ShellTab::Library
            && pressed_pad & pad::BACK != 0
        {
            self.ensure_app().focus_library_search();
            self.emit_haptic(pad::Haptic::Tick, out.actions);
            self.cache.dirty = true;
        } else if !ui_state.modal_or_popup && view.monitor_count > 1 && pressed_pad & pad::BACK != 0
        {
            let mc = view.monitor_count;
            self.studio
                .set_active_monitor((self.studio.active_monitor + 1) % mc, mc);
            self.emit_haptic(pad::Haptic::Tick, out.actions);
            self.cache.dirty = true;
        } else if pressed_pad & pad::START != 0 {
            *out.close_reason = Some("controller Start");
        } else if pressed_pad & pad::EAST != 0 {
            if ui_state.modal_open {
                if let Some(app) = self.app.as_mut() {
                    app.dismiss_embedded_modal();
                }
            } else if ui_state.popup_open {
                out.events.push(egui::Event::Key {
                    key: Key::Escape,
                    physical_key: Some(Key::Escape),
                    pressed: true,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
                out.events.push(egui::Event::Key {
                    key: Key::Escape,
                    physical_key: Some(Key::Escape),
                    pressed: false,
                    repeat: false,
                    modifiers: Modifiers::NONE,
                });
            } else if ui_state.wants_kb {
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
            } else {
                *out.close_reason = Some("controller B");
            }
        } else if self.tab == ShellTab::Inputs
            && self.inputs_tab.pad_target_pane.is_some()
            && self.inputs_tab.selected_device.is_some()
        {
            // Controller pane-targeting mode: D-pad moves the glowing target halo between
            // dimmed live panes, South (A) assigns + ripples, West (X) unassigns if owned.
            let total_players = view.total_players.max(view.player_count).max(1);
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
            if nav_fire & dir_mask != 0 {
                let next = step_target_pane(
                    cur_pane,
                    nav_fire & dir_mask,
                    &self.inputs_tab.pane_rects,
                    total_players,
                );
                if next != cur_pane {
                    self.emit_haptic(pad::Haptic::Tick, out.actions);
                }
                self.inputs_tab.pad_target_pane = Some(next);
                self.cache.dirty = true;
            } else if pressed_pad & pad::SOUTH != 0 {
                self.commit_target_pane_assign(cur_pane, view, out.actions);
                self.emit_haptic(pad::Haptic::Launch, out.actions);
            } else if pressed_pad & pad::WEST != 0 {
                self.commit_target_pane_unassign(view, out.actions);
                self.emit_haptic(pad::Haptic::Tick, out.actions);
            }
        } else if self.tab == ShellTab::Inputs && pressed_pad & pad::WEST != 0 {
            // Pressing X (West) on a focused device card in the sidebar unassigns it cleanly.
            if let Some(dev) = self
                .inputs_tab
                .focused_device
                .clone()
                .or_else(|| self.inputs_tab.selected_device.clone())
                && let Some((owner, _)) = owner_of_device(&view.profiles, &dev)
            {
                let (_, label) = dev.name_entry();
                out.actions.push(ShellAction::UnassignInputDevice {
                    target: owner,
                    device: dev,
                });
                self.show_toast(
                    t!("shell.inputs_toast_unassigned", dev = label, n = owner + 1),
                    ACCENT_HI,
                );
                self.emit_haptic(pad::Haptic::Tick, out.actions);
                self.cache.dirty = true;
            }
        } else if self.tab != ShellTab::Layout && nav_fire != 0 {
            // When nothing is focused yet, arm panel-first focus so the focus ring lands
            // directly on the active side panel's first interactive control instead of the
            // top bar. Once focused, forward D-pad / left stick (with hold-to-repeat) and
            // South (Enter) directly to egui.
            if nav_fire & dir_mask != 0 && self.ctx.memory(|m| m.focused()).is_none() {
                self.input.nav_prev_focus = None;
                self.input.nav_haptic_armed = true;
                self.arm_panel_focus();
                self.cache.dirty = true;
            } else {
                if nav_fire & dir_mask != 0 && !ui_state.wants_kb {
                    self.input.nav_prev_focus = self.ctx.memory(|m| m.focused());
                    self.input.nav_haptic_armed = true;
                }
                for (bit, dir, key) in [
                    (
                        pad::UP,
                        peerparty_launcher_ui_kit::nav::NavDir::Up,
                        Key::ArrowUp,
                    ),
                    (
                        pad::DOWN,
                        peerparty_launcher_ui_kit::nav::NavDir::Down,
                        Key::ArrowDown,
                    ),
                    (
                        pad::LEFT,
                        peerparty_launcher_ui_kit::nav::NavDir::Left,
                        Key::ArrowLeft,
                    ),
                    (
                        pad::RIGHT,
                        peerparty_launcher_ui_kit::nav::NavDir::Right,
                        Key::ArrowRight,
                    ),
                ] {
                    if nav_fire & bit != 0 {
                        match peerparty_launcher_ui_kit::nav::step(&self.ctx, dir) {
                            peerparty_launcher_ui_kit::nav::StepOutcome::Moved(_) => {
                                self.cache.dirty = true
                            }
                            peerparty_launcher_ui_kit::nav::StepOutcome::Blocked => {}
                            peerparty_launcher_ui_kit::nav::StepOutcome::PassThrough
                            | peerparty_launcher_ui_kit::nav::StepOutcome::Unhandled => {
                                out.events.push(egui::Event::Key {
                                    key,
                                    physical_key: Some(key),
                                    pressed: true,
                                    repeat: false,
                                    modifiers: Modifiers::NONE,
                                });
                                out.events.push(egui::Event::Key {
                                    key,
                                    physical_key: Some(key),
                                    pressed: false,
                                    repeat: false,
                                    modifiers: Modifiers::NONE,
                                });
                                self.cache.dirty = true;
                            }
                        }
                    }
                }
                if nav_fire & pad::SOUTH != 0 {
                    out.events.push(egui::Event::Key {
                        key: Key::Enter,
                        physical_key: Some(Key::Enter),
                        pressed: true,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                    out.events.push(egui::Event::Key {
                        key: Key::Enter,
                        physical_key: Some(Key::Enter),
                        pressed: false,
                        repeat: false,
                        modifiers: Modifiers::NONE,
                    });
                    self.cache.dirty = true;
                }
            }
        }
        held_dirs
    }

    fn handle_raw_inputs(
        &mut self,
        raw_inputs: Vec<input::Input>,
        env: &RawInputEnv<'_>,
        ui_state: TickUiState,
        esc_handled: &mut bool,
        out: &mut TickDispatch<'_>,
    ) -> PointerStep {
        let mut ptr = PointerStep::default();
        for ev in raw_inputs {
            match ev {
                input::Input::Key {
                    vk: 0x10 | 0xA0 | 0xA1,
                    down,
                } => {
                    self.input.shift_down = down;
                    self.input.shift_from_os = false;
                }
                input::Input::Key {
                    vk: 0x11 | 0xA2 | 0xA3,
                    down,
                } => {
                    self.input.ctrl_down = down;
                    self.input.ctrl_from_os = false;
                }
                input::Input::Key {
                    vk: 0x12 | 0xA4 | 0xA5,
                    down,
                } => {
                    if self.input.alt_down != down {
                        self.input.alt_down = down;
                        self.cache.dirty = true;
                    }
                }
                input::Input::Key { vk, down } => {
                    if !down && vk == 0x09 {
                        self.input.tab_armed = true;
                    }
                    let mods = self.current_modifiers();
                    if down {
                        self.input.last_nav_was_pad = false;
                        if vk == 0x1B {
                            self.handle_esc_dismiss(
                                esc_handled,
                                ui_state.modal_open,
                                ui_state.popup_open,
                                ui_state.wants_kb,
                                false,
                                out.events,
                                out.close_reason,
                            );
                            continue;
                        }
                        if !ui_state.modal_or_popup
                            && self.handle_inputs_targeting_key(vk, env.view, out.actions)
                        {
                            continue;
                        }
                        if vk == 0x09 && mods.ctrl && !mods.alt {
                            if !ui_state.modal_or_popup {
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
                            if self.input.tab_armed {
                                *out.close_reason = Some("Shift+Tab");
                            }
                            continue;
                        }
                        if !ui_state.wants_kb && self.tab == ShellTab::Layout {
                            if vk == 0x52 {
                                let mut sa = Vec::new();
                                self.studio
                                    .rotate_selected(env.studio_info.monitor_count, &mut sa);
                                out.actions.extend(sa.into_iter().map(ShellAction::Studio));
                                self.cache.dirty = true;
                                continue;
                            }
                            if vk == 0x4D {
                                let mut sa = Vec::new();
                                self.studio
                                    .move_selected_monitor(env.studio_info.monitor_count, &mut sa);
                                out.actions.extend(sa.into_iter().map(ShellAction::Studio));
                                self.cache.dirty = true;
                                continue;
                            }
                        }
                        if !ui_state.modal_or_popup && self.tab == ShellTab::Library {
                            if !ui_state.wants_kb
                                && !mods.ctrl
                                && !mods.alt
                                && !mods.shift
                                && vk == 0xBF
                            {
                                self.ensure_app().focus_library_search();
                                self.cache.dirty = true;
                                continue;
                            }
                            if !mods.ctrl && !mods.alt && !mods.shift && vk == 0x74 {
                                self.ensure_app().rescan_embedded();
                                self.cache.dirty = true;
                                continue;
                            }
                        }
                        if mods.ctrl && !mods.alt {
                            match vk {
                                0x43 => out.events.push(egui::Event::Copy),
                                0x58 => out.events.push(egui::Event::Cut),
                                0x46 if !mods.shift && !ui_state.modal_or_popup => {
                                    if self.tab != ShellTab::Library {
                                        self.switch_tab(ShellTab::Library, false);
                                    }
                                    self.ensure_app().focus_library_search();
                                    self.cache.dirty = true;
                                    continue;
                                }
                                0x52 if !mods.shift
                                    && !ui_state.modal_or_popup
                                    && self.tab == ShellTab::Library =>
                                {
                                    self.ensure_app().rescan_embedded();
                                    self.cache.dirty = true;
                                    continue;
                                }
                                0x31..=0x36 if !mods.shift && !ui_state.modal_or_popup => {
                                    let tabs = ShellTab::tabs(true);
                                    if let Some(&target) = tabs.get((vk - 0x31) as usize) {
                                        widgets::set_nav_mode(true);
                                        self.switch_tab(target, true);
                                    }
                                    continue;
                                }
                                0x56 => {
                                    #[cfg(windows)]
                                    if let Some(txt) = crate::platform::read_clipboard_text(
                                        env.hwnd as windows_sys::Win32::Foundation::HWND,
                                    ) {
                                        out.events.push(egui::Event::Paste(txt));
                                    }
                                    #[cfg(not(windows))]
                                    let _ = env.hwnd;
                                }
                                _ => {}
                            }
                        }
                        if let Some(text) = vk_to_text(vk, mods.shift, mods.ctrl, mods.alt) {
                            out.events.push(egui::Event::Text(text));
                        }
                    }
                    if let Some(key) = vk_to_key(vk) {
                        if down
                            && matches!(
                                key,
                                Key::Tab
                                    | Key::ArrowUp
                                    | Key::ArrowDown
                                    | Key::ArrowLeft
                                    | Key::ArrowRight
                            )
                        {
                            widgets::set_nav_mode(true);
                        }
                        out.events.push(egui::Event::Key {
                            key,
                            physical_key: Some(key),
                            pressed: down,
                            repeat: false,
                            modifiers: mods,
                        });
                    }
                    self.cache.dirty = true;
                }
                input::Input::Move { dx, dy } => {
                    if dx == 0 && dy == 0 {
                        continue;
                    }
                    let next = pos2(
                        (self.pointer.cursor.x + dx as f32 / env.ppp)
                            .clamp(0.0, (env.screen.x - 1.0).max(0.0)),
                        (self.pointer.cursor.y + dy as f32 / env.ppp)
                            .clamp(0.0, (env.screen.y - 1.0).max(0.0)),
                    );
                    if self.input.last_nav_was_pad {
                        let anchor = *self
                            .pointer
                            .pad_pointer_anchor
                            .get_or_insert(self.pointer.cursor);
                        self.pointer.cursor = next;
                        if anchor.distance(next)
                            < peerparty_launcher_ui_kit::shared::POINTER_EXIT_PAD_DIST
                        {
                            continue;
                        }
                        self.pointer.pad_pointer_anchor = Some(next);
                    } else {
                        self.pointer.cursor = next;
                    }
                    widgets::set_nav_mode(false);
                    self.input.last_nav_was_pad = false;
                    self.pointer.visible = true;
                    ptr.moved_now = true;
                    if !self.pointer.mouse_logged {
                        self.pointer.mouse_logged = true;
                        peerparty_launcher_rt::logging::shell_note(&format!(
                            "shell_ui: received mouse move dx={dx} dy={dy} -> cursor=({:.0},{:.0}) screen={:.0}x{:.0}",
                            self.pointer.cursor.x,
                            self.pointer.cursor.y,
                            env.screen.x,
                            env.screen.y
                        ));
                    }
                    out.events
                        .push(egui::Event::PointerMoved(self.pointer.cursor));
                    self.cache.dirty = true;
                }
                input::Input::Pos { x, y } => {
                    let lx = (x - self.pointer.mon_origin.0) as f32 / env.ppp;
                    let ly = (y - self.pointer.mon_origin.1) as f32 / env.ppp;
                    let next = pos2(
                        lx.clamp(0.0, (env.screen.x - 1.0).max(0.0)),
                        ly.clamp(0.0, (env.screen.y - 1.0).max(0.0)),
                    );
                    if self.input.last_nav_was_pad {
                        match self.pointer.pad_pointer_anchor {
                            None => {
                                self.pointer.pad_pointer_anchor = Some(next);
                                self.pointer.cursor = next;
                                continue;
                            }
                            Some(anchor)
                                if anchor.distance(next)
                                    < peerparty_launcher_ui_kit::shared::POINTER_EXIT_PAD_DIST =>
                            {
                                continue;
                            }
                            Some(_) => {
                                self.pointer.pad_pointer_anchor = Some(next);
                            }
                        }
                    }
                    widgets::set_nav_mode(false);
                    self.input.last_nav_was_pad = false;
                    self.pointer.cursor = next;
                    self.pointer.visible = true;
                    ptr.moved_now = true;
                    if !self.pointer.mouse_logged {
                        self.pointer.mouse_logged = true;
                        peerparty_launcher_rt::logging::shell_note(&format!(
                            "shell_ui: received hardware mouse pos ({x},{y}) -> cursor=({:.0},{:.0}) screen={:.0}x{:.0}",
                            self.pointer.cursor.x,
                            self.pointer.cursor.y,
                            env.screen.x,
                            env.screen.y
                        ));
                    }
                    out.events
                        .push(egui::Event::PointerMoved(self.pointer.cursor));
                    self.cache.dirty = true;
                }
                input::Input::Button { left: true, down } => {
                    widgets::set_nav_mode(false);
                    self.input.last_nav_was_pad = false;
                    self.pointer.visible = true;
                    if down && !self.pointer.down {
                        ptr.pressed_now = true;
                        if !self.pointer.mouse_logged {
                            self.pointer.mouse_logged = true;
                            peerparty_launcher_rt::logging::shell_note(&format!(
                                "shell_ui: received mouse left-down at ({:.0},{:.0})",
                                self.pointer.cursor.x, self.pointer.cursor.y
                            ));
                        }
                    } else if !down && self.pointer.down {
                        ptr.released_now = true;
                    }
                    self.pointer.down = down;
                    out.events.push(egui::Event::PointerButton {
                        pos: self.pointer.cursor,
                        button: egui::PointerButton::Primary,
                        pressed: down,
                        modifiers: self.current_modifiers(),
                    });
                    self.cache.dirty = true;
                }
                input::Input::Button { left: false, down } => {
                    self.input.last_nav_was_pad = false;
                    self.pointer.visible = true;
                    out.events.push(egui::Event::PointerButton {
                        pos: self.pointer.cursor,
                        button: egui::PointerButton::Secondary,
                        pressed: down,
                        modifiers: self.current_modifiers(),
                    });
                    self.cache.dirty = true;
                }
                input::Input::Wheel(delta) => {
                    self.input.last_nav_was_pad = false;
                    self.pointer.visible = true;
                    // Match `shell_win.rs` (120 logical points per detent) and keep modifiers
                    // clear: every ShellUi scroll area is vertical, so a lingering Shift from
                    // `Shift+Tab` must never redirect vertical wheel scrolling sideways.
                    out.events.push(egui::Event::MouseWheel {
                        unit: egui::MouseWheelUnit::Point,
                        delta: vec2(0.0, delta * 120.0),
                        phase: egui::TouchPhase::Move,
                        source: egui::MouseWheelSource::Wheel,
                        modifiers: Modifiers::NONE,
                    });
                    self.cache.dirty = true;
                }
            }
        }
        ptr
    }

    fn update_auto_zoom(
        &mut self,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        close_reason: &mut Option<&'static str>,
    ) {
        // Auto-zoom from the framed Players launch view into fullscreen gameplay once the
        // live game copies are rendering (cancelled immediately if the user switches tabs).
        if self.tab != ShellTab::Players {
            self.phase.cancel_auto_zoom();
        } else if let ShellPhase::AutoZoom {
            launch_started,
            ready_since,
            ..
        } = &mut self.phase
        {
            let target = view.total_players.max(view.player_count).max(1);
            let gone = perf.copies.iter().filter(|c| c.gone).count();
            let effective_target = target.saturating_sub(gone).max(1);
            let live = perf
                .copies
                .iter()
                .filter(|c| !c.gone && c.fps >= 0.5)
                .count();
            let elapsed = launch_started.elapsed();
            let all_live = live >= effective_target;
            let partial_wait = if effective_target >= 2 {
                Duration::from_secs(18)
            } else {
                Duration::from_secs(5)
            };
            let total_wait = if effective_target >= 2 {
                Duration::from_secs(24)
            } else {
                Duration::from_secs(12)
            };
            let fallback_ready = (live >= 1 && elapsed >= partial_wait) || elapsed >= total_wait;
            if all_live || fallback_ready {
                let since = *ready_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_secs_f32(AUTO_ZOOM_READY_HOLD_SECS) {
                    close_reason.get_or_insert("launch ready auto-zoom");
                }
            } else {
                *ready_since = None;
            }
        }
    }

    fn handle_platform_commands(
        commands: &[OutputCommand],
        hwnd: usize,
        actions: &mut Vec<ShellAction>,
    ) {
        #[cfg(not(windows))]
        let _ = hwnd;
        // Handle clipboard copy and external links emitted by embedded Library / Together / Settings.
        for cmd in commands {
            match cmd {
                OutputCommand::CopyText(s) if !s.is_empty() => {
                    #[cfg(windows)]
                    crate::platform::write_clipboard_text(
                        hwnd as windows_sys::Win32::Foundation::HWND,
                        s,
                    );
                    actions.push(ShellAction::CopyRoomCode(s.clone()));
                }
                OutputCommand::OpenUrl(u) => {
                    crate::platform::open_url(&u.url);
                }
                _ => {}
            }
        }
    }

    fn handle_post_frame_transitions(
        &mut self,
        studio_actions: Vec<StudioAction>,
        prev_tab: ShellTab,
        prev_mon: usize,
        studio_info: &StudioInfo,
        actions: &mut Vec<ShellAction>,
    ) -> bool {
        let mut ask_close_shell = false;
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
        if self.tab == ShellTab::Layout && prev_tab != ShellTab::Layout {
            self.studio
                .sync_selected_to_monitor(studio_info.monitor_count);
        }
        if self.studio.active_monitor != prev_mon {
            self.studio
                .sync_selected_to_monitor(studio_info.monitor_count);
            let mon = self.studio.active_monitor;
            self.inputs_tab.pad_target_pane = None;
            actions.push(ShellAction::SwitchStageMonitor(mon));
            self.show_toast(t!("shell.toast_monitor", n = mon + 1), ACCENT_HI);
        }
        ask_close_shell
    }

    fn finalize_frame_output(
        &mut self,
        out: egui::FullOutput,
        gpu_mode: bool,
        size: (u32, u32),
        ppp: f32,
        show_cursor: bool,
    ) -> Option<(gpu_egui::EguiLayer, egui::TexturesDelta)> {
        if gpu_mode {
            let shapes = self.ctx.tessellate(out.shapes, ppp);
            let layer = gpu_egui::EguiLayer {
                shapes,
                pixels_per_point: ppp,
            };
            Some((layer, out.textures_delta))
        } else {
            self.render.resize(size.0 as usize, size.1 as usize);
            let mut rects = Vec::new();
            self.render.pointer_off(&mut rects);
            let cursor_icon = out.platform_output.cursor_icon;
            self.render.draw(&self.ctx, out, |_| Vec::new(), &mut rects);
            if show_cursor {
                self.render.pointer_on(
                    &self.ctx,
                    self.pointer.cursor,
                    self.ppp,
                    cursor_icon,
                    &mut rects,
                );
            }
            #[cfg(unix)]
            {
                self.cache.overlay_rgba = Self::build_overlay_rgba(&self.render.canvas);
                self.cache.overlay_dirty = self.cache.overlay_rgba.is_some();
            }
            None
        }
    }
}

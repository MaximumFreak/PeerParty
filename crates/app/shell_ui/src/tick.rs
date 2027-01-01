use std::time::{Duration, Instant};

use eframe::egui::{self, OutputCommand, Pos2, Rect, pos2, vec2};

use super::chrome::draw_gpu_cursor;
use crate::app::{AUTO_ZOOM_READY_HOLD_SECS, ShellUi};
use crate::state::ShellPhase;
use crate::types::{ShellAction, ShellSessionView, ShellTab};
use peerparty_display::desktop;
use peerparty_gfx::gpu_egui;
use peerparty_input::pad;
use peerparty_layout::{StudioAction, StudioInfo, StudioPad};
use peerparty_perf::PerfSnapshot;
use peerparty_rt::t;
use peerparty_ui_kit::nav;
use peerparty_ui_kit::theme::ACCENT_HI;
use peerparty_ui_kit::widgets;

#[cfg(unix)]
use peerparty_display::unix::input;
#[cfg(windows)]
use peerparty_input::input;

type ShellTickOutput = (
    Vec<ShellAction>,
    Option<(gpu_egui::EguiLayer, egui::TexturesDelta)>,
    Option<[f32; 4]>,
);

#[derive(Clone, Copy)]
pub(super) struct TickUiState {
    pub(super) accept_input: bool,
    pub(super) wants_kb: bool,
    pub(super) popup_open: bool,
    pub(super) modal_open: bool,
    pub(super) modal_or_popup: bool,
    pub(super) pad_scrolling: bool,
    pub(super) stick_active: bool,
}

pub(super) struct TickDispatch<'a> {
    pub(super) events: &'a mut Vec<egui::Event>,
    pub(super) actions: &'a mut Vec<ShellAction>,
    pub(super) close_reason: &'a mut Option<&'static str>,
}

pub(super) struct RawInputEnv<'a> {
    pub(super) screen: egui::Vec2,
    pub(super) ppp: f32,
    pub(super) hwnd: usize,
    pub(super) studio_info: &'a StudioInfo,
    pub(super) view: &'a ShellSessionView,
}

#[derive(Default)]
pub(super) struct PointerStep {
    pub(super) pressed_now: bool,
    pub(super) released_now: bool,
    pub(super) moved_now: bool,
}

const PREP_ACCEPT_INPUT: u8 = 1 << 0;
const PREP_GLOBAL_POLL: u8 = 1 << 1;
const PREP_ALT_NOW: u8 = 1 << 2;
const PREP_ESC_NOW: u8 = 1 << 3;
const PREP_PAD_SCROLLING: u8 = 1 << 4;
const PREP_STICK_ACTIVE: u8 = 1 << 5;
const PREP_CLOSE_HOLDING: u8 = 1 << 6;
const PREP_NON_GEN_DIRTY: u8 = 1 << 7;

fn update_cached<T: Clone + PartialEq>(slot: &mut Option<T>, value: &T) {
    match slot {
        Some(prev) => {
            if prev != value {
                prev.clone_from(value);
            }
        }
        None => *slot = Some(value.clone()),
    }
}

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

/// Parameters for [`ShellUi::prepare_tick`].
pub struct ShellPrepareTickArgs {
    /// Host monitor client size in physical pixels.
    pub screen_px: (u32, u32),
    /// Host monitor DPI scaling factor.
    pub dpi_scale: f32,
    /// User overlay scaling multiplier.
    pub overlay_scale: f32,
    /// Current controller state.
    pub pad: StudioPad,
    /// Monotonic view generation counter.
    pub view_gen: u64,
    /// Monotonic performance snapshot generation counter.
    pub perf_gen: u64,
    /// Whether the shell currently owns input.
    pub accept_input: bool,
}

/// Parameters for [`ShellUi::tick`].
pub struct ShellTickArgs<'a> {
    /// Host monitor client size in physical pixels.
    pub screen_px: (u32, u32),
    /// Host monitor DPI scaling factor.
    pub dpi_scale: f32,
    /// User overlay scaling multiplier.
    pub overlay_scale: f32,
    /// Elapsed session time in seconds.
    pub time: f64,
    /// Current controller state.
    pub pad: StudioPad,
    /// Layout Studio display/session metadata.
    pub studio_info: &'a StudioInfo,
    /// Current shell session view snapshot.
    pub view: &'a ShellSessionView,
    /// Current performance telemetry snapshot.
    pub perf: &'a PerfSnapshot,
    /// Whether to return GPU tessellated layers instead of software raster output.
    pub gpu_mode: bool,
    /// Native compositor window handle for clipboard operations.
    pub hwnd: usize,
    /// Whether the shell currently owns input.
    pub accept_input: bool,
}

/// Parameters for [`ShellUi::finish_tick`].
pub struct ShellFinishTickArgs<'a> {
    /// Prepared frame state returned by [`ShellUi::prepare_tick`].
    pub prepared: PreparedTick,
    /// Elapsed session time in seconds.
    pub time: f64,
    /// Layout Studio display/session metadata.
    pub studio_info: &'a StudioInfo,
    /// Current shell session view snapshot.
    pub view: &'a ShellSessionView,
    /// Current performance telemetry snapshot.
    pub perf: &'a PerfSnapshot,
    /// Whether to return GPU tessellated layers instead of software raster output.
    pub gpu_mode: bool,
    /// Native compositor window handle for clipboard operations.
    pub hwnd: usize,
}

impl ShellUi {
    /// Checks whether the Unified Zoom-Out Shell needs a frame update given lightweight
    /// input/display state and monotonic `(view_gen, perf_gen)` counters.
    ///
    /// Returns `None` on idle ticks when nothing changed since the last rendered frame,
    /// allowing the host to skip building and deep-cloning `StudioInfo` and `ShellSessionView`.
    pub fn prepare_tick(&mut self, args: ShellPrepareTickArgs) -> Option<PreparedTick> {
        self.prepare_tick_inner(
            args.screen_px,
            args.dpi_scale,
            args.overlay_scale,
            args.pad,
            Some((args.view_gen, args.perf_gen)),
            args.accept_input,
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
            self.ensure_desktop_with(|d| d.step_embedded(&ctx_step))
        } else {
            false
        };
        let global_poll = input::allow_global_key_poll();
        let alt_now = if !accept_input {
            false
        } else if global_poll {
            input::alt_down() || desktop::key_down(0x12)
        } else {
            self.input.mods.alt_down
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
            && pad.ry.abs() > nav::STICK_SCROLL_DEADZONE;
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
            || (!accept_input
                && (self.pointer.down
                    || self.inputs_tab.input_drag.is_some()
                    || self.ctx.input(|i| i.pointer.any_down())))
            || !raw_inputs.is_empty()
            || alt_now != self.input.mods.alt_down
            || self.input.esc_prev.would_rise(esc_now)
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
                self.input.esc_prev.set(esc_now);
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
    pub fn tick(&mut self, args: ShellTickArgs<'_>) -> ShellTickOutput {
        let Some(prepared) = self.prepare_tick_inner(
            args.screen_px,
            args.dpi_scale,
            args.overlay_scale,
            args.pad,
            None,
            args.accept_input,
        ) else {
            return (Vec::new(), None, None);
        };
        self.finish_tick(ShellFinishTickArgs {
            prepared,
            time: args.time,
            studio_info: args.studio_info,
            view: args.view,
            perf: args.perf,
            gpu_mode: args.gpu_mode,
            hwnd: args.hwnd,
        })
    }

    /// Completes a frame previously gated by [`Self::prepare_tick`].
    pub fn finish_tick(&mut self, args: ShellFinishTickArgs<'_>) -> ShellTickOutput {
        let ShellFinishTickArgs {
            prepared,
            time,
            studio_info,
            view,
            perf,
            gpu_mode,
            hwnd,
        } = args;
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
            self.input.esc_prev.set(esc_now);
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

        let ui_state = self.snapshot_tick_ui_state(accept_input, pad_scrolling, stick_active);
        let synthetic_release =
            self.sync_focus_and_modifiers(accept_input, global_poll, alt_now, &mut events);

        let mut esc_handled = false;
        if accept_input && self.input.esc_prev.update(esc_now) {
            self.handle_esc_dismiss(
                &mut esc_handled,
                super::lifecycle::EscDismissFlags {
                    modal_open: ui_state.modal_open,
                    popup_open: ui_state.popup_open,
                    wants_kb: ui_state.wants_kb,
                    push_release: true,
                },
                &mut events,
                &mut close_reason,
            );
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
        self.sync_pad_and_embedded_state();
        self.update_auto_zoom(view, perf, &mut close_reason);

        if let Some(why) = close_reason
            && self.is_opening()
            && !view.session.closing
        {
            peerparty_rt::logging::shell_note(&format!("shell_ui: begin_close triggered by {why}"));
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
        let alt_down = accept_input && self.input.mods.alt_down;
        let mut studio_actions = Vec::new();
        let prev_tab = self.tab;
        let mut ask_close_shell = false;

        let ctx = self.ctx.clone();
        ctx.set_pixels_per_point(ppp);
        let out = ctx.run_ui(raw, |ui| {
            self.draw_shell(
                ui,
                super::chrome::DrawShellArgs {
                    screen,
                    stage_rect,
                    studio_info,
                    view,
                    perf,
                    pad_style: pad.style,
                    pad_connected: pad.connected,
                    cursor,
                    pointer_down,
                    pressed_now: ptr.pressed_now,
                    released_now: ptr.released_now || synthetic_release,
                    alt_down,
                },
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
        if ask_close_shell && self.is_opening() && !view.session.closing {
            peerparty_rt::logging::shell_note(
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
        update_cached(&mut self.cache.last_view, view);
        update_cached(&mut self.cache.last_studio_info, studio_info);
        update_cached(&mut self.cache.last_perf, perf);
        self.cache.last_view_gen = view_gen;
        self.cache.last_perf_gen = perf_gen;
        self.cache.last_accept_input = accept_input;

        let gpu_out = self.finalize_frame_output(out, gpu_mode, (w, h), ppp, show_cursor);
        (actions, gpu_out, stage_px)
    }

    fn snapshot_tick_ui_state(
        &self,
        accept_input: bool,
        pad_scrolling: bool,
        stick_active: bool,
    ) -> TickUiState {
        let wants_kb = widgets::focused_is_text_edit(&self.ctx);
        let popup_open = egui::Popup::is_any_open(&self.ctx);
        let modal_open = self
            .with_desktop_ref(|d| d.has_embedded_modal())
            .unwrap_or(false);
        TickUiState {
            accept_input,
            wants_kb,
            popup_open,
            modal_open,
            modal_or_popup: popup_open || modal_open,
            pad_scrolling,
            stick_active,
        }
    }

    fn sync_focus_and_modifiers(
        &mut self,
        accept_input: bool,
        global_poll: bool,
        alt_now: bool,
        events: &mut Vec<egui::Event>,
    ) -> bool {
        let mut synthetic_release = false;
        if !accept_input {
            const ALL_POINTER_BUTTONS: [egui::PointerButton; 5] = [
                egui::PointerButton::Primary,
                egui::PointerButton::Secondary,
                egui::PointerButton::Middle,
                egui::PointerButton::Extra1,
                egui::PointerButton::Extra2,
            ];
            self.input.mods.shift_down = false;
            self.input.mods.ctrl_down = false;
            self.input.mods.shift_from_os = false;
            self.input.mods.ctrl_from_os = false;
            self.input.tab_armed = true;
            if self.inputs_tab.input_drag.take().is_some() {
                self.cache.dirty = true;
            }
            let was_primary_down = std::mem::take(&mut self.pointer.down);
            let down_buttons = self
                .ctx
                .input(|i| ALL_POINTER_BUTTONS.map(|b| i.pointer.button_down(b)));
            if was_primary_down {
                synthetic_release = true;
            }
            if was_primary_down || down_buttons.contains(&true) {
                // Move far off-screen first so egui invalidates click-distance tracking
                // before releasing held pointer buttons (preventing accidental widget
                // clicks when input focus is lost), then clear pointer hover with PointerGone.
                let offscreen = pos2(-1.0e5, -1.0e5);
                events.push(egui::Event::PointerMoved(offscreen));
                for (button, is_down) in ALL_POINTER_BUTTONS.into_iter().zip(down_buttons) {
                    if is_down || (button == egui::PointerButton::Primary && was_primary_down) {
                        events.push(egui::Event::PointerButton {
                            pos: offscreen,
                            button,
                            pressed: false,
                            modifiers: egui::Modifiers::NONE,
                        });
                    }
                }
                events.push(egui::Event::PointerGone);
                self.cache.dirty = true;
            } else if self.cache.last_accept_input {
                events.push(egui::Event::PointerGone);
            }
        } else if global_poll {
            if !self.input.tab_armed && !desktop::key_down(0x09) {
                self.input.tab_armed = true;
            }
            if self.input.mods.shift_from_os && !desktop::key_down(0x10) {
                self.input.mods.shift_down = false;
                self.input.mods.shift_from_os = false;
            }
            if self.input.mods.ctrl_from_os && !desktop::key_down(0x11) {
                self.input.mods.ctrl_down = false;
                self.input.mods.ctrl_from_os = false;
            }
        }
        if alt_now != self.input.mods.alt_down {
            self.input.mods.alt_down = alt_now;
            self.cache.dirty = true;
        }
        synthetic_release
    }

    fn sync_pad_and_embedded_state(&mut self) {
        self.studio.set_using_pad(self.input.last_nav_was_pad);
        widgets::set_pad_mode(&self.ctx, self.input.last_nav_was_pad);
        if !widgets::nav_mode(&self.ctx) || self.ctx.memory(|m| m.focused()).is_none() {
            widgets::reset_focus_scroll(&self.ctx);
        }
        let pad_mode = self.input.last_nav_was_pad;
        let pad_scroll = self.input.pad_scroll_y;
        self.with_desktop_mut(|d| {
            d.set_embedded_pad_mode(pad_mode);
            d.set_embedded_pad_scroll(pad_scroll);
        });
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
            let target = view
                .session
                .total_players
                .max(view.session.player_count)
                .max(1);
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
                    peerparty_sys::desktop_os::write_clipboard_text(hwnd, s);
                    actions.push(ShellAction::CopyText(s.clone()));
                }
                OutputCommand::OpenUrl(u) => {
                    peerparty_sys::desktop_os::open_url(&u.url);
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

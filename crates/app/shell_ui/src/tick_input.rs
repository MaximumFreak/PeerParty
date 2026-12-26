use std::time::{Duration, Instant};

use eframe::egui::{self, Key, Modifiers, pos2, vec2};

use super::geometry::{vk_to_key, vk_to_text};
use super::inputs::{owner_of_device, step_target_pane};
use super::tick::{PointerStep, RawInputEnv, TickDispatch, TickUiState};
use super::{ShellAction, ShellSessionView, ShellTab, ShellUi};
use peerparty_input::pad;
use peerparty_layout::{StudioInfo, StudioPad};
use peerparty_rt::t;
use peerparty_ui_kit::nav;
use peerparty_ui_kit::theme::ACCENT_HI;
use peerparty_ui_kit::widgets;

#[cfg(unix)]
use peerparty_display::unix::input;
#[cfg(windows)]
use peerparty_input::input;

impl ShellUi {
    pub(super) fn handle_pad_input(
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
        let raw_pressed = nav::rising_edges(pad.buttons, &mut self.input.pad_prev);
        let pressed_pad = if ui_state.accept_input {
            raw_pressed
        } else {
            0
        };
        let held_dirs = if ui_state.accept_input {
            pad.buttons & nav::DIR_MASK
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
            nav::stick_scroll_velocity(pad.ry)
        } else {
            0.0
        };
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
        if self.handle_pad_close_hold(pad.buttons, out.actions) {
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
        let allow_tab_switch = !ui_state.modal_or_popup && !layout_adjusting;
        let bumper = nav::bumper_delta(pressed_pad);
        if allow_tab_switch && bumper != 0 {
            if let Some(&next) = nav::cycle_slice(self.tabs(), &self.tab, bumper) {
                self.studio.exit_pad_adjust();
                self.switch_tab(next, true);
                self.emit_haptic(pad::Haptic::Tick, out.actions);
            }
        } else if !ui_state.modal_or_popup && self.tab == ShellTab::Layout {
            self.handle_pad_layout(pad, pressed_pad, layout_adjusting, studio_info, out);
        } else if !ui_state.modal_or_popup
            && !ui_state.wants_kb
            && self.tab == ShellTab::Library
            && pressed_pad & pad::BACK != 0
        {
            self.ensure_desktop_with(|d| d.focus_library_search());
            self.emit_haptic(pad::Haptic::Tick, out.actions);
            self.cache.dirty = true;
        } else if !ui_state.modal_or_popup
            && view.chrome.monitor_count > 1
            && pressed_pad & pad::BACK != 0
        {
            let mc = view.chrome.monitor_count;
            let next_mon = nav::step_index_wrap(self.studio.active_monitor, mc, 1);
            self.studio.set_active_monitor(next_mon, mc);
            self.emit_haptic(pad::Haptic::Tick, out.actions);
            self.cache.dirty = true;
        } else if pressed_pad & pad::START != 0 {
            *out.close_reason = Some("controller Start");
        } else if pressed_pad & pad::EAST != 0 {
            self.handle_pad_east(ui_state, out);
        } else if self.tab == ShellTab::Inputs
            && self.inputs_tab.pad_target_pane.is_some()
            && self.inputs_tab.selected_device.is_some()
        {
            self.handle_pad_inputs_targeting(nav_fire, pressed_pad, view, out);
        } else if self.tab == ShellTab::Inputs && pressed_pad & pad::WEST != 0 {
            self.handle_pad_inputs_unassign(view, out);
        } else if self.tab != ShellTab::Layout && nav_fire != 0 {
            self.handle_pad_panel_nav(nav_fire, ui_state, out);
        }
        held_dirs
    }

    fn handle_pad_close_hold(&mut self, buttons: u32, actions: &mut Vec<ShellAction>) -> bool {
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
            .step_target(close_target, buttons & pad::SOUTH != 0, now_hold)
        {
            peerparty_ui_kit::shared::HoldStep::Idle => {
                if self.close_hold.is_animating(now_hold) {
                    self.ctx.request_repaint_after(Duration::from_millis(16));
                    self.cache.dirty = true;
                }
            }
            peerparty_ui_kit::shared::HoldStep::Holding(haptic) => {
                if let Some(h) = haptic {
                    self.emit_haptic(h, actions);
                }
                self.ctx.request_repaint_after(Duration::from_millis(16));
                self.cache.dirty = true;
            }
            peerparty_ui_kit::shared::HoldStep::Completed => {
                self.emit_haptic(pad::Haptic::Launch, actions);
                actions.push(ShellAction::CloseSession);
                self.confirm_close = None;
                self.cache.dirty = true;
            }
        }
        close_target.is_some()
    }

    fn handle_pad_layout(
        &mut self,
        pad: StudioPad,
        pressed_pad: u32,
        layout_adjusting: bool,
        studio_info: &StudioInfo,
        out: &mut TickDispatch<'_>,
    ) {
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
        } else if !layout_adjusting && studio_info.monitor_count > 1 && pressed_pad & pad::BACK != 0
        {
            let mc = studio_info.monitor_count;
            let next_mon = nav::step_index_wrap(self.studio.active_monitor, mc, 1);
            self.studio.set_active_monitor(next_mon, mc);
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
    }

    fn handle_pad_east(&mut self, ui_state: TickUiState, out: &mut TickDispatch<'_>) {
        if ui_state.modal_open {
            self.with_desktop_mut(|d| d.dismiss_embedded_modal());
        } else if ui_state.popup_open {
            nav::push_key_tap(out.events, Key::Escape);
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
        } else if self.has_error_toast() {
            self.dismiss_toast();
        } else {
            *out.close_reason = Some("controller B");
        }
    }

    fn handle_pad_inputs_targeting(
        &mut self,
        nav_fire: u32,
        pressed_pad: u32,
        view: &ShellSessionView,
        out: &mut TickDispatch<'_>,
    ) {
        // Controller pane-targeting mode: D-pad moves the glowing target halo between
        // dimmed live panes, South (A) assigns + ripples, West (X) unassigns if owned.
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
        if nav_fire & nav::DIR_MASK != 0 {
            let next = step_target_pane(
                cur_pane,
                nav_fire & nav::DIR_MASK,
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
    }

    fn handle_pad_inputs_unassign(&mut self, view: &ShellSessionView, out: &mut TickDispatch<'_>) {
        // Pressing X (West) on a focused device card in the sidebar unassigns it cleanly.
        if let Some(dev) = self
            .inputs_tab
            .focused_device
            .clone()
            .or_else(|| self.inputs_tab.selected_device.clone())
            && let Some((owner, _)) = owner_of_device(&view.input.profiles, &dev)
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
    }

    fn handle_pad_panel_nav(
        &mut self,
        nav_fire: u32,
        ui_state: TickUiState,
        out: &mut TickDispatch<'_>,
    ) {
        // When nothing is focused yet, arm panel-first focus so the focus ring lands
        // directly on the active side panel's first interactive control instead of the
        // top bar. Once focused, forward D-pad / left stick (with hold-to-repeat) and
        // South (Enter) directly to egui.
        if nav_fire & nav::DIR_MASK != 0 && self.ctx.memory(|m| m.focused()).is_none() {
            self.input.nav_prev_focus = None;
            self.input.nav_haptic_armed = true;
            self.arm_panel_focus();
            self.cache.dirty = true;
            return;
        }
        if nav_fire & nav::DIR_MASK != 0 && !ui_state.wants_kb {
            self.input.nav_prev_focus = self.ctx.memory(|m| m.focused());
            self.input.nav_haptic_armed = true;
        }
        let res = nav::dispatch_pad_keys(&self.ctx, nav_fire, |key| {
            nav::push_key_tap(out.events, key);
        });
        if res.any() {
            self.cache.dirty = true;
        }
    }

    pub(super) fn handle_raw_inputs(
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
                input::Input::Key { vk, down } => {
                    self.handle_raw_key(vk, down, env, ui_state, esc_handled, out);
                }
                input::Input::Move { dx, dy } => {
                    self.handle_raw_pointer_move(dx, dy, env, out, &mut ptr);
                }
                input::Input::Pos { x, y } => {
                    self.handle_raw_pointer_pos(x, y, env, out, &mut ptr);
                }
                input::Input::Button { left, down } => {
                    self.handle_raw_pointer_button(left, down, out, &mut ptr);
                }
                input::Input::Wheel(delta) => {
                    self.handle_raw_wheel(delta, out);
                }
            }
        }
        ptr
    }

    fn handle_raw_key(
        &mut self,
        vk: u32,
        down: bool,
        env: &RawInputEnv<'_>,
        ui_state: TickUiState,
        esc_handled: &mut bool,
        out: &mut TickDispatch<'_>,
    ) {
        match vk {
            0x10 | 0xA0 | 0xA1 => {
                self.input.mods.shift_down = down;
                self.input.mods.shift_from_os = false;
                return;
            }
            0x11 | 0xA2 | 0xA3 => {
                self.input.mods.ctrl_down = down;
                self.input.mods.ctrl_from_os = false;
                return;
            }
            0x12 | 0xA4 | 0xA5 => {
                if self.input.mods.alt_down != down {
                    self.input.mods.alt_down = down;
                    self.cache.dirty = true;
                }
                return;
            }
            _ => {}
        }
        if !down && vk == 0x09 {
            self.input.tab_armed = true;
        }
        let mods = self.current_modifiers();
        if down {
            self.input.last_nav_was_pad = false;
            if vk == 0x1B {
                self.handle_esc_dismiss(
                    esc_handled,
                    super::lifecycle::EscDismissFlags {
                        modal_open: ui_state.modal_open,
                        popup_open: ui_state.popup_open,
                        wants_kb: ui_state.wants_kb,
                        push_release: false,
                    },
                    out.events,
                    out.close_reason,
                );
                return;
            }
            if !ui_state.modal_or_popup
                && self.handle_inputs_targeting_key(vk, env.view, out.actions)
            {
                return;
            }
            if self.handle_raw_key_shortcut(vk, mods, env, ui_state, out) {
                return;
            }
            if let Some(text) = vk_to_text(vk, mods.shift, mods.ctrl, mods.alt) {
                out.events.push(egui::Event::Text(text));
            }
        }
        if let Some(key) = vk_to_key(vk) {
            if down
                && matches!(
                    key,
                    Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight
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

    /// Handles shell-level keyboard shortcuts on key-down. Returns `true` when the key
    /// was fully consumed and should not also be forwarded as text/egui key events.
    fn handle_raw_key_shortcut(
        &mut self,
        vk: u32,
        mods: Modifiers,
        env: &RawInputEnv<'_>,
        ui_state: TickUiState,
        out: &mut TickDispatch<'_>,
    ) -> bool {
        if vk == 0x09 && mods.ctrl && !mods.alt {
            if !ui_state.modal_or_popup {
                let delta = if mods.shift { -1 } else { 1 };
                if let Some(&next) = nav::cycle_slice(self.tabs(), &self.tab, delta) {
                    widgets::set_nav_mode(true);
                    self.switch_tab(next, true);
                }
            }
            return true;
        }
        if vk == 0x09 && mods.shift {
            if self.input.tab_armed {
                *out.close_reason = Some("Shift+Tab");
            }
            return true;
        }
        if !ui_state.wants_kb && self.tab == ShellTab::Layout {
            if vk == 0x52 {
                let mut sa = Vec::new();
                self.studio
                    .rotate_selected(env.studio_info.monitor_count, &mut sa);
                out.actions.extend(sa.into_iter().map(ShellAction::Studio));
                self.cache.dirty = true;
                return true;
            }
            if vk == 0x4D {
                let mut sa = Vec::new();
                self.studio
                    .move_selected_monitor(env.studio_info.monitor_count, &mut sa);
                out.actions.extend(sa.into_iter().map(ShellAction::Studio));
                self.cache.dirty = true;
                return true;
            }
        }
        if !ui_state.modal_or_popup && self.tab == ShellTab::Library {
            if !ui_state.wants_kb && !mods.ctrl && !mods.alt && !mods.shift && vk == 0xBF {
                self.ensure_desktop_with(|d| d.focus_library_search());
                self.cache.dirty = true;
                return true;
            }
            if !mods.ctrl && !mods.alt && !mods.shift && vk == 0x74 {
                self.ensure_desktop_with(|d| d.rescan_embedded());
                self.cache.dirty = true;
                return true;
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
                    self.ensure_desktop_with(|d| d.focus_library_search());
                    self.cache.dirty = true;
                    return true;
                }
                0x52 if !mods.shift
                    && !ui_state.modal_or_popup
                    && self.tab == ShellTab::Library =>
                {
                    self.ensure_desktop_with(|d| d.rescan_embedded());
                    self.cache.dirty = true;
                    return true;
                }
                0x31..=0x36 if !mods.shift && !ui_state.modal_or_popup => {
                    let tabs = self.tabs();
                    if let Some(&target) = tabs.get((vk - 0x31) as usize) {
                        widgets::set_nav_mode(true);
                        self.switch_tab(target, true);
                    }
                    return true;
                }
                0x56 => {
                    #[cfg(windows)]
                    if let Some(txt) = peerparty_sys::desktop_os::read_clipboard_text(env.hwnd) {
                        out.events.push(egui::Event::Paste(txt));
                    }
                    #[cfg(not(windows))]
                    let _ = env.hwnd;
                }
                _ => {}
            }
        }
        false
    }

    fn handle_raw_pointer_move(
        &mut self,
        dx: i32,
        dy: i32,
        env: &RawInputEnv<'_>,
        out: &mut TickDispatch<'_>,
        ptr: &mut PointerStep,
    ) {
        if dx == 0 && dy == 0 {
            return;
        }
        let next = pos2(
            (self.pointer.cursor.x + dx as f32 / env.ppp).clamp(0.0, (env.screen.x - 1.0).max(0.0)),
            (self.pointer.cursor.y + dy as f32 / env.ppp).clamp(0.0, (env.screen.y - 1.0).max(0.0)),
        );
        if self.input.last_nav_was_pad {
            let anchor = *self
                .pointer
                .pad_pointer_anchor
                .get_or_insert(self.pointer.cursor);
            self.pointer.cursor = next;
            if anchor.distance(next) < peerparty_ui_kit::shared::POINTER_EXIT_PAD_DIST {
                return;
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
            peerparty_rt::logging::shell_note(&format!(
                "shell_ui: received mouse move dx={dx} dy={dy} -> cursor=({:.0},{:.0}) screen={:.0}x{:.0}",
                self.pointer.cursor.x, self.pointer.cursor.y, env.screen.x, env.screen.y
            ));
        }
        out.events
            .push(egui::Event::PointerMoved(self.pointer.cursor));
        self.cache.dirty = true;
    }

    fn handle_raw_pointer_pos(
        &mut self,
        x: i32,
        y: i32,
        env: &RawInputEnv<'_>,
        out: &mut TickDispatch<'_>,
        ptr: &mut PointerStep,
    ) {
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
                    return;
                }
                Some(anchor)
                    if anchor.distance(next) < peerparty_ui_kit::shared::POINTER_EXIT_PAD_DIST =>
                {
                    return;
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
            peerparty_rt::logging::shell_note(&format!(
                "shell_ui: received hardware mouse pos ({x},{y}) -> cursor=({:.0},{:.0}) screen={:.0}x{:.0}",
                self.pointer.cursor.x, self.pointer.cursor.y, env.screen.x, env.screen.y
            ));
        }
        out.events
            .push(egui::Event::PointerMoved(self.pointer.cursor));
        self.cache.dirty = true;
    }

    fn handle_raw_pointer_button(
        &mut self,
        left: bool,
        down: bool,
        out: &mut TickDispatch<'_>,
        ptr: &mut PointerStep,
    ) {
        if left {
            widgets::set_nav_mode(false);
            self.input.last_nav_was_pad = false;
            self.pointer.visible = true;
            if down && !self.pointer.down {
                ptr.pressed_now = true;
                if !self.pointer.mouse_logged {
                    self.pointer.mouse_logged = true;
                    peerparty_rt::logging::shell_note(&format!(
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
        } else {
            self.input.last_nav_was_pad = false;
            self.pointer.visible = true;
            out.events.push(egui::Event::PointerButton {
                pos: self.pointer.cursor,
                button: egui::PointerButton::Secondary,
                pressed: down,
                modifiers: self.current_modifiers(),
            });
        }
        self.cache.dirty = true;
    }

    fn handle_raw_wheel(&mut self, delta: f32, out: &mut TickDispatch<'_>) {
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

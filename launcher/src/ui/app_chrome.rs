use std::time::Instant;

use eframe::egui::{self, Color32, Key, Margin, Pos2, Rect, Sense, pos2, vec2};

use super::icons::Glyph;
use super::theme::{SIDEBAR, TEXT2};
use super::*;
use crate::host::pad;

fn push_key(raw: &mut egui::RawInput, k: Key) {
    for pressed in [true, false] {
        raw.events.push(egui::Event::Key {
            key: k,
            physical_key: None,
            pressed,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        });
    }
}

impl App {
    pub(super) fn controller(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        #[cfg(unix)]
        let session_owns_screen = self.window.hidden_for_session;
        #[cfg(not(unix))]
        let session_owns_screen = false;
        let front = raw.focused && platform::in_front() && !session_owns_screen;
        self.nav.pads.set_front(front);
        let now = Instant::now();
        let held = if front { self.nav.pads.held() } else { 0 };
        let ry = if front {
            self.nav.pads.right_stick_y()
        } else {
            0.0
        };
        let triggers = if front { self.nav.pads.triggers() } else { 0 };
        self.nav.pad_scroll_y = 0.0;
        if self.nav.recording.is_some() {
            if front {
                self.record_chord(held, now);
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
            return;
        }
        if self.nav.binding_input.is_some()
            || self
                .modals
                .input_stage
                .as_ref()
                .is_some_and(|s| s.wizard_active())
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(40));
            return;
        }
        let (b, pressed) = self.nav.pad_gate.filter(front, held, now);
        let ry_gated = self.nav.pad_gate.filter_axis(front, ry, 0.25, now);
        let (trig_held, trig_pressed) = self.nav.pad_gate.filter_triggers(front, triggers, now);
        if !front {
            self.nav.repeat.reset();
            self.nav.trig_repeat.reset();
            self.nav.close_hold.reset();
            if raw.focused && !session_owns_screen {
                // Window still has OS focus while a system overlay (e.g. SteamOS menu)
                // owns input; re-poll periodically so controller nav resumes once it closes.
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
            return;
        }
        self.controller_right_stick_scroll(ctx, ry_gated);
        self.controller_trigger_page_jump(ctx, triggers, trig_held, trig_pressed, now);
        let dirs = b & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT);
        let mut fire = pressed | self.nav.repeat.step(dirs, now);
        let focused = ctx.memory(|m| m.focused());
        if self.controller_hold_confirm(ctx, b, focused, now) {
            // Hold-to-confirm owns South on destructive confirm buttons so stray taps never fire them.
            fire &= !pad::SOUTH;
        }
        if fire == 0 {
            return;
        }
        self.nav.pad_mode = true;
        widgets::set_nav_mode(true);
        let popup = egui::Popup::is_any_open(ctx);
        if self.modals.input_stage.is_some() {
            self.controller_input_stage(ctx, raw, fire, focused, popup);
            return;
        }
        // B dismisses a problem's snack first.
        if fire & pad::EAST != 0
            && !popup
            && self.modals.welcome.is_none()
            && self
                .modals
                .snack
                .as_ref()
                .is_some_and(|s| s.tone.is_error())
        {
            self.modals.snack = None;
            return;
        }
        if self.modals.welcome.is_some() {
            self.controller_welcome(ctx, raw, fire, focused, popup);
            return;
        }
        if self.update_modal_open() {
            self.controller_update_modal(ctx, raw, fire, focused);
            return;
        }
        if self.controller_shortcuts(ctx, fire, focused, popup, now) {
            return;
        }
        if fire & pad::EAST != 0 {
            self.controller_back(ctx, raw, focused, popup);
            return;
        }
        if fire & pad::SOUTH != 0
            && !popup
            && widgets::focused_is_text_edit(ctx)
            && self.trigger_osk_now()
        {
            // Consume SOUTH so egui doesn't also see Key::Enter and unfocus the TextEdit.
            fire &= !pad::SOUTH;
            if fire == 0 {
                return;
            }
        }
        if self.views.current == View::Library && focused.is_none() {
            self.controller_library_grid(ctx, fire);
            return;
        }
        // If Play Together or Settings lost focus (e.g. after switching back from a popup),
        // any directional or confirm press lands focus cleanly on the page's first control.
        if self.views.current != View::Library
            && focused.is_none()
            && fire & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT | pad::SOUTH) != 0
        {
            self.nav.focus_first = true;
            return;
        }
        // Down from Library header rows steps cleanly through search -> chips -> SteamOS banner
        // -> visible game cards (or empty-state actions), never trapping focus on an empty grid.
        if self.views.current == View::Library
            && fire & pad::DOWN != 0
            && let Some(id) = focused
            && self.controller_library_header_down(ctx, id)
        {
            return;
        }
        self.keys_for(raw, fire, &push_key);
    }

    fn controller_right_stick_scroll(&mut self, ctx: &egui::Context, ry_gated: f32) {
        let stage_scrolling = self
            .modals
            .input_stage
            .as_ref()
            .is_none_or(|s| !s.wizard_active() && !s.is_closing());
        if ry_gated.abs() > 0.25
            && self.modals.welcome.is_none()
            && !self.update_modal_open()
            && stage_scrolling
        {
            let norm = ((ry_gated.abs() - 0.25) / 0.75).clamp(0.0, 1.0);
            self.nav.pad_scroll_y = ry_gated.signum() * norm.powf(1.5) * 1400.0;
            self.nav.pad_mode = true;
            widgets::set_nav_mode(true);
            ctx.request_repaint_after(std::time::Duration::from_millis(16));
        }
        if let Some(stage) = self.modals.input_stage.as_mut() {
            stage.pad_scroll_vel = self.nav.pad_scroll_y;
        }
    }

    fn controller_trigger_page_jump(
        &mut self,
        ctx: &egui::Context,
        triggers: u8,
        trig_held: u8,
        trig_pressed: u8,
        now: Instant,
    ) {
        let can_page_jump = self.views.current == View::Library
            && self.modals.welcome.is_none()
            && self.modals.input_stage.is_none()
            && !self.update_modal_open()
            && !egui::Popup::is_any_open(ctx)
            && ctx.memory(|m| m.focused()).is_none();
        if can_page_jump {
            let both_trigs = trig_held == (pad::TRIG_LT | pad::TRIG_RT);
            let single_trig = if both_trigs { 0 } else { trig_held };
            let pressed_trig = if both_trigs { 0 } else { trig_pressed };
            let trig_fire =
                pressed_trig | (self.nav.trig_repeat.step(u32::from(single_trig), now) as u8);
            if trig_fire != 0 {
                let delta = i32::from(trig_fire & pad::TRIG_RT != 0)
                    - i32::from(trig_fire & pad::TRIG_LT != 0);
                if delta != 0 {
                    self.nav.pad_page_jump += delta;
                    self.nav.pad_mode = true;
                    widgets::set_nav_mode(true);
                    ctx.request_repaint();
                }
            }
        } else {
            self.nav.trig_repeat.reset();
            self.nav.pad_gate.latch_triggers(triggers);
        }
    }

    /// Drives hold-to-confirm on destructive buttons; returns `true` while a destructive
    /// confirm button is focused so the caller suppresses normal South-button taps.
    fn controller_hold_confirm(
        &mut self,
        ctx: &egui::Context,
        b: u32,
        focused: Option<egui::Id>,
        now: Instant,
    ) -> bool {
        let active_danger = self.focused_danger_confirm(focused);
        let hold_target = active_danger.and(focused);
        match self
            .nav
            .close_hold
            .step_target(hold_target, b & pad::SOUTH != 0, now)
        {
            shared::HoldStep::Idle => {
                if self.nav.close_hold.is_animating(now) {
                    ctx.request_repaint_after(std::time::Duration::from_millis(16));
                }
            }
            shared::HoldStep::Holding(haptic) => {
                if let Some(h) = haptic
                    && self.settings.prefs.haptics
                {
                    self.nav.pads.pulse(h);
                }
                ctx.request_repaint_after(std::time::Duration::from_millis(16));
            }
            shared::HoldStep::Completed => {
                if self.settings.prefs.haptics {
                    self.nav.pads.pulse(pad::Haptic::Launch);
                }
                if let Some(kind) = active_danger {
                    self.nav.danger_confirm_btns[kind as usize] = None;
                    match kind {
                        DangerConfirm::CloseAll => {
                            self.sessions.confirm_close = None;
                            self.close_all();
                        }
                        DangerConfirm::LeaveRoom => self.complete_leave_room(),
                        DangerConfirm::UnblockAll => self.complete_unblock_all(),
                    }
                }
                ctx.request_repaint();
            }
        }
        active_danger.is_some()
    }

    /// Full controller navigation inside the Input Stage modal (when not running the
    /// press-to-assign wizard): B steps through `dismiss_step` (selected -> close), and
    /// D-pad / Left Stick / A drive all presets, dock devices, and instance cards.
    fn controller_input_stage(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        fire: u32,
        focused: Option<egui::Id>,
        popup: bool,
    ) {
        let Some(stage) = self.modals.input_stage.as_mut() else {
            return;
        };
        if stage.is_closing() {
            return;
        }
        if fire & pad::EAST != 0 {
            if popup {
                push_key(raw, Key::Escape);
            } else if stage.dismiss_step() {
                if theme::effects() {
                    stage.begin_close();
                } else {
                    self.modals.input_stage = None;
                    if let Some(prev) = self.nav.saved_focus.take() {
                        ctx.memory_mut(|m| m.request_focus(prev));
                    } else {
                        self.nav.focus_configure = true;
                    }
                }
                ctx.request_repaint();
            }
            return;
        }
        if focused.is_none()
            && fire & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT | pad::SOUTH) != 0
        {
            stage.request_focus_first();
            ctx.request_repaint();
            return;
        }
        self.keys_for(raw, fire, &push_key);
    }

    fn controller_welcome(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        mut fire: u32,
        focused: Option<egui::Id>,
        popup: bool,
    ) {
        if self.modals.welcome.as_ref().is_some_and(|w| w.is_closing()) {
            return;
        }
        if fire & pad::EAST != 0 {
            if popup {
                push_key(raw, Key::Escape);
            } else if let Some(id) = focused.filter(|_| widgets::focused_is_text_edit(ctx)) {
                ctx.memory_mut(|m| m.surrender_focus(id));
                self.nav.focus_first = true;
            } else if let Some(w) = self.modals.welcome.as_mut() {
                if w.dismiss_join() {
                    self.nav.focus_first = true;
                } else if w.step == welcome::WelcomeStep::Hello && w.again_mode() {
                    w.begin_close(false);
                } else if w.step != welcome::WelcomeStep::Hello {
                    w.back();
                    self.nav.focus_first = true;
                }
            }
            ctx.request_repaint();
            return;
        }
        if fire & pad::SOUTH != 0
            && !popup
            && widgets::focused_is_text_edit(ctx)
            && self.trigger_osk_now()
        {
            fire &= !pad::SOUTH;
            if fire == 0 {
                return;
            }
        }
        if focused.is_none()
            && fire & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT | pad::SOUTH) != 0
        {
            self.nav.focus_first = true;
            return;
        }
        self.keys_for(raw, fire, &push_key);
    }

    fn controller_update_modal(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        fire: u32,
        focused: Option<egui::Id>,
    ) {
        if fire & pad::EAST != 0 {
            self.dismiss_update_modal();
            ctx.request_repaint();
            return;
        }
        if focused.is_none()
            && fire & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT | pad::SOUTH) != 0
        {
            self.checks.update_modal_focused = false;
            ctx.request_repaint();
            return;
        }
        self.keys_for(raw, fire, &push_key);
    }

    /// Handles global controller shortcuts (North view cycle, Back search, Start play, LB/RB tabs).
    /// Returns `true` when the button press was fully consumed.
    fn controller_shortcuts(
        &mut self,
        ctx: &egui::Context,
        fire: u32,
        focused: Option<egui::Id>,
        popup: bool,
        now: Instant,
    ) -> bool {
        if fire & pad::NORTH != 0 && !popup {
            let i = View::ALL
                .iter()
                .position(|v| *v == self.views.current)
                .unwrap_or(0);
            self.open_view(View::ALL[(i + 1) % View::ALL.len()], true);
            if self.settings.prefs.haptics {
                self.nav.pads.pulse(pad::Haptic::Tick);
            }
            return true;
        }
        if fire & pad::BACK != 0
            && !popup
            && self.views.current == View::Library
            && !widgets::focused_is_text_edit(ctx)
        {
            self.lib.pre_search_selected = self.lib.selected.clone();
            self.lib.focus_search = true;
            if self.settings.prefs.haptics {
                self.nav.pads.pulse(pad::Haptic::Tick);
            }
            ctx.request_repaint();
            return true;
        }
        if fire & pad::START != 0
            && !popup
            && self.views.current == View::Library
            && !focused
                .is_some_and(|id| self.lib.is_header_id(id) || self.nav.shell_bar_ids.contains(&id))
            && let Some(k) = self.lib.selected.clone()
        {
            self.nav.pad_gate.played(now);
            if self.settings.prefs.haptics {
                self.nav.pads.pulse(pad::Haptic::Launch);
            }
            self.play(&k);
            return true;
        }
        if fire & (pad::LB | pad::RB) != 0 && !popup {
            let d = if fire & pad::RB != 0 { 1 } else { -1 };
            match self.views.current {
                View::Library => {
                    let cats = self.categories();
                    let i = cats
                        .iter()
                        .position(|(c, _)| *c == self.lib.shown())
                        .unwrap_or(0) as i32;
                    let next_cat = cats[(i + d).rem_euclid(cats.len() as i32) as usize].0;
                    if next_cat != self.lib.shown() && self.settings.prefs.haptics {
                        self.nav.pads.pulse(pad::Haptic::Tick);
                    }
                    self.lib.pick_category(next_cat);
                    self.ensure_visible_selection(None);
                }
                View::Settings => {
                    self.set_settings_tab(self.views.settings_tab.step(d), true);
                    if self.settings.prefs.haptics {
                        self.nav.pads.pulse(pad::Haptic::Tick);
                    }
                }
                View::Together => {}
            }
        }
        false
    }

    fn controller_back(
        &mut self,
        ctx: &egui::Context,
        raw: &mut egui::RawInput,
        focused: Option<egui::Id>,
        popup: bool,
    ) {
        if popup {
            push_key(raw, Key::Escape);
        } else if self.sessions.confirm_close.take().is_some() {
            if let Some(id) = focused {
                ctx.memory_mut(|m| m.surrender_focus(id));
            }
            if self.views.current != View::Library {
                self.nav.focus_first = true;
            }
        } else {
            let mut handled_focus = false;
            if let Some(id) = focused {
                let typing = widgets::focused_is_text_edit(ctx);
                let in_search =
                    self.views.current == View::Library && self.lib.search_id == Some(id);
                ctx.memory_mut(|m| m.surrender_focus(id));
                if in_search {
                    let prev = self.lib.pre_search_selected.take();
                    self.ensure_visible_selection(prev);
                    handled_focus = true;
                } else if typing {
                    if self.views.current != View::Library {
                        self.nav.focus_first = true;
                    }
                    handled_focus = true;
                }
            }
            if !handled_focus {
                if self.views.current == View::Together && self.together.dismiss_transient() {
                    // `dismiss_transient` targets the originating card's surviving control.
                } else if self.views.current != View::Library {
                    self.open_view(View::Library, false);
                } else if focused.is_none() {
                    if !self.lib.search.is_empty() {
                        self.lib.search.clear();
                        self.lib.pre_search_selected = None;
                    } else {
                        self.lib.selected = None;
                    }
                }
            }
        }
    }

    fn controller_library_grid(&mut self, ctx: &egui::Context, fire: u32) {
        if self.visible_is_empty() {
            if fire & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT | pad::SOUTH) != 0 {
                if fire & pad::UP != 0 {
                    if let Some(bid) = self.lib.steamos_banner_first {
                        ctx.memory_mut(|m| m.request_focus(bid));
                    } else {
                        self.nav.focus_first = true;
                    }
                } else if let Some(eid) = self.lib.empty_state_first {
                    ctx.memory_mut(|m| m.request_focus(eid));
                } else if let Some(bid) = self.lib.steamos_banner_first {
                    ctx.memory_mut(|m| m.request_focus(bid));
                } else {
                    self.nav.focus_first = true;
                }
                ctx.request_repaint();
            }
            return;
        }
        if fire & pad::WEST != 0 && self.lib.selected.is_some() {
            self.nav.focus_play = true;
            return;
        }
        self.nav.pad_fire |= fire;
    }

    fn controller_library_header_down(&mut self, ctx: &egui::Context, id: egui::Id) -> bool {
        if self.lib.search_id == Some(id) {
            ctx.memory_mut(|m| m.surrender_focus(id));
            self.lib.pre_search_selected = None;
            if !self.lib.search.is_empty() {
                if !self.visible_is_empty() {
                    self.ensure_visible_selection(None);
                } else if let Some(eid) = self.lib.empty_state_first {
                    ctx.memory_mut(|m| m.request_focus(eid));
                } else if let Some(bid) = self.lib.steamos_banner_first {
                    ctx.memory_mut(|m| m.request_focus(bid));
                } else {
                    self.nav.focus_first = true;
                }
            } else {
                self.nav.focus_first = true;
            }
            ctx.request_repaint();
            return true;
        }
        if self.lib.top_bar_ids.contains(&id) {
            self.nav.focus_first = true;
            ctx.request_repaint();
            return true;
        }
        if self.lib.chip_ids.contains(&id) {
            if let Some(bid) = self.lib.steamos_banner_first {
                ctx.memory_mut(|m| m.request_focus(bid));
            } else if !self.visible_is_empty() {
                ctx.memory_mut(|m| m.surrender_focus(id));
                self.lib.pre_search_selected = None;
                self.ensure_visible_selection(None);
            } else if let Some(eid) = self.lib.empty_state_first {
                ctx.memory_mut(|m| m.request_focus(eid));
            }
            ctx.request_repaint();
            return true;
        }
        if self.lib.steamos_banner_ids.contains(&id) {
            if !self.visible_is_empty() {
                ctx.memory_mut(|m| m.surrender_focus(id));
                self.lib.pre_search_selected = None;
                self.ensure_visible_selection(None);
            } else if let Some(eid) = self.lib.empty_state_first {
                ctx.memory_mut(|m| m.request_focus(eid));
            }
            ctx.request_repaint();
            return true;
        }
        false
    }
    /// True when keyboard/controller focus sits inside the right-side Game Details drawer.
    pub(super) fn focus_in_details(&self, ctx: &egui::Context) -> bool {
        let Some(id) = ctx.memory(|m| m.focused()) else {
            return false;
        };
        if self.lib.is_header_id(id) || self.nav.shell_bar_ids.contains(&id) {
            return false;
        }
        let Some(dr) = self.lib.details_rect else {
            return false;
        };
        ctx.read_response(id)
            .is_some_and(|r| r.rect.center().x >= dr.left())
    }

    /// True when right-stick scrolling should drive the Library grid/list rather than the
    /// Game Details drawer (standalone focusless grid, or embedded `ShellUi` focused on a card/row).
    pub(super) fn should_scroll_library(&self, ctx: &egui::Context) -> bool {
        let focused = ctx.memory(|m| m.focused());
        focused.is_none()
            || (self.shell.embedded_live_session
                && !self.focus_in_details(ctx)
                && focused.is_some_and(|id| {
                    !self.lib.is_header_id(id) && !self.nav.shell_bar_ids.contains(&id)
                }))
    }

    /// Ensures `self.lib.selected` points to a currently visible game after leaving the
    /// Library search box or top bar (preferring `preferred` if it is visible, otherwise
    /// keeping the current selection if visible, else selecting the first visible game).
    /// Clears selection if no games match so footer hints never target an invisible card.
    pub(super) fn ensure_visible_selection(&mut self, preferred: Option<String>) {
        let visible = self.visible();
        if visible.is_empty() {
            self.select_game(None);
            return;
        }
        if let Some(pref) = preferred.filter(|k| {
            visible
                .iter()
                .any(|&i| self.lib.entry_key(i).as_ref() == k.as_str())
        }) {
            self.select_game(Some(pref));
            self.lib.scroll_to_selected = true;
            return;
        }
        let cur_visible = self.lib.selected.as_ref().is_some_and(|k| {
            visible
                .iter()
                .any(|&i| self.lib.entry_key(i).as_ref() == k.as_str())
        });
        if !cur_visible {
            let first = self.lib.entry_key(visible[0]).to_string();
            self.select_game(Some(first));
            self.lib.scroll_to_selected = true;
        }
    }

    /// Recording the chord: two or more buttons (Home aside) held unchanged for a second
    /// become it, as in the overlay; nothing held for a while gives up.
    pub(super) fn record_chord(&mut self, pad: u32, now: Instant) {
        let Some((started, held, since)) = self.nav.recording else {
            return;
        };
        let buttons = pad & !pad::HOME;
        if buttons != held {
            self.nav.recording = Some((started, buttons, now));
        } else if buttons.count_ones() >= 2 && now - since >= crate::host::CHORD_HOLD {
            self.settings.prefs.hotkeys.chord = buttons;
            self.save_settings();
            self.nav.recording = None;
            // The buttons still held don't press anything here once it's done.
            self.nav.pad_gate = padgate::PadGate::default();
            eprintln!("peerparty: overlay chord recorded: {}", pad::names(buttons));
            self.say(t!("toast.chord_set", buttons = pad::names(buttons)), true);
        } else if buttons.count_ones() < 2 && now - started >= crate::host::RECORD_FOR {
            self.nav.recording = None;
            self.say(t!("toast.chord_none"), false);
        }
    }

    pub(super) fn keys_for(
        &mut self,
        raw: &mut egui::RawInput,
        fire: u32,
        key: &dyn Fn(&mut egui::RawInput, Key),
    ) {
        if fire & (pad::UP | pad::DOWN | pad::LEFT | pad::RIGHT) != 0 && self.settings.prefs.haptics
        {
            self.nav.nav_prev_focus = self.ctx.memory(|m| m.focused());
            self.nav.nav_haptic_armed = true;
        }
        for (bit, dir, k) in [
            (pad::UP, nav::NavDir::Up, Key::ArrowUp),
            (pad::DOWN, nav::NavDir::Down, Key::ArrowDown),
            (pad::LEFT, nav::NavDir::Left, Key::ArrowLeft),
            (pad::RIGHT, nav::NavDir::Right, Key::ArrowRight),
        ] {
            if fire & bit != 0 {
                match nav::step(&self.ctx, dir) {
                    nav::StepOutcome::Moved(_) => self.ctx.request_repaint(),
                    nav::StepOutcome::Blocked => {}
                    nav::StepOutcome::PassThrough | nav::StepOutcome::Unhandled => key(raw, k),
                }
            }
        }
        if fire & pad::SOUTH != 0 {
            key(raw, Key::Enter);
        }
    }

    /// The grid's own controller handling: the d-pad moves through the games, LT/RT
    /// page-jump large libraries, and A plays.
    pub(super) fn grid_pad(&mut self, ctx: &egui::Context) {
        let fire = std::mem::take(&mut self.nav.pad_fire);
        let page_jump = std::mem::take(&mut self.nav.pad_page_jump);
        if fire == 0 && page_jump == 0 {
            return;
        }
        let visible = self.visible();
        if visible.is_empty() {
            return;
        }
        let at = self.lib.selected.as_ref().and_then(|k| {
            visible
                .iter()
                .position(|&i| self.lib.entry_key(i).as_ref() == k.as_str())
        });
        let step = if self.settings.list_view {
            1
        } else {
            self.lib.grid_cols.max(1) as i32
        };
        if fire & pad::UP != 0 && at.is_some_and(|a| (a as i32) < step) {
            if let Some(bid) = self.lib.steamos_banner_first {
                ctx.memory_mut(|m| m.request_focus(bid));
            } else {
                self.nav.focus_first = true;
            }
            ctx.request_repaint();
            return;
        }
        let mv = |d: i32| {
            at.map_or(0, |a| {
                (a as i32 + d).clamp(0, visible.len() as i32 - 1) as usize
            })
        };
        let page_step = if self.settings.list_view { 8 } else { step * 2 };
        let next = if page_jump != 0 {
            Some(mv(page_jump.saturating_mul(page_step)))
        } else if fire & pad::RIGHT != 0 {
            Some(mv(1))
        } else if fire & pad::LEFT != 0 {
            Some(mv(-1))
        } else if fire & pad::DOWN != 0 {
            Some(mv(step))
        } else if fire & pad::UP != 0 {
            Some(mv(-step))
        } else {
            None
        };
        if let Some(n) = next {
            let next_key = self.lib.entry_key(visible[n]).to_string();
            if self.lib.selected.as_deref() != Some(next_key.as_str())
                && self.nav.pad_mode
                && self.settings.prefs.haptics
            {
                self.nav.pads.pulse(pad::Haptic::Tick);
            }
            self.select_game(Some(next_key));
            self.lib.scroll_to_selected = true;
        }
        if fire & pad::SOUTH != 0 {
            match &self.lib.selected {
                Some(k) => {
                    let k = k.clone();
                    self.nav.pad_gate.played(Instant::now());
                    if self.nav.pad_mode && self.settings.prefs.haptics {
                        self.nav.pads.pulse(pad::Haptic::Launch);
                    }
                    self.play(&k);
                }
                None => {
                    let first = self.lib.entry_key(visible[0]).to_string();
                    self.select_game(Some(first));
                }
            }
        }
    }

    pub(super) fn select_game(&mut self, key: Option<String>) {
        if self.lib.selected != key {
            self.views.details_anim_at = if key.is_some() && theme::effects() {
                Some(Instant::now())
            } else {
                None
            };
            self.lib.selected = key;
        }
    }

    pub(super) fn details_anim(&mut self, ctx: &egui::Context) -> (f32, i8) {
        if !theme::effects() {
            self.views.details_anim_at = None;
            return (1.0, 0);
        }
        let Some(at) = self.views.details_anim_at else {
            return (1.0, 0);
        };
        let t = (at.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0);
        if t < 1.0 {
            ctx.request_repaint();
            let ease = 1.0 - (1.0 - t).powi(3);
            (ease, ((1.0 - ease) * 8.0).round() as i8)
        } else {
            self.views.details_anim_at = None;
            (1.0, 0)
        }
    }

    pub(super) fn set_settings_tab(&mut self, next: settings::Tab, focus: bool) {
        if self.views.settings_tab != next {
            let old_idx = settings::Tab::ALL
                .iter()
                .position(|t| *t == self.views.settings_tab)
                .unwrap_or(0);
            let new_idx = settings::Tab::ALL
                .iter()
                .position(|t| *t == next)
                .unwrap_or(0);
            self.views.settings_tab_slide_dir = if new_idx >= old_idx { 1.0 } else { -1.0 };
            self.views.settings_tab_anim_at = Some(Instant::now());
            self.views.settings_tab = next;
        }
        if focus {
            self.nav.focus_first = true;
        }
    }

    pub(super) fn open_view(&mut self, v: View, focus: bool) {
        if self.views.current != v {
            let old_idx = View::ALL
                .iter()
                .position(|x| *x == self.views.current)
                .unwrap_or(0);
            let new_idx = View::ALL.iter().position(|x| *x == v).unwrap_or(0);
            self.views.slide_dir = if new_idx >= old_idx { 1.0 } else { -1.0 };
            self.views.anim_at = Some(Instant::now());
            self.nav.focus_configure = false;
            self.nav.pad_page_jump = 0;
            if self.views.current == View::Together {
                self.together.clear_confirmations();
                self.nav.danger_confirm_btns[DangerConfirm::LeaveRoom as usize] = None;
                self.nav.danger_confirm_btns[DangerConfirm::UnblockAll as usize] = None;
            }
            self.ctx.memory_mut(|m| {
                if let Some(id) = m.focused() {
                    m.surrender_focus(id);
                }
            });
            nav::reset(&self.ctx);
        }
        if self.views.current == View::Library && v != View::Library {
            // Free decoded library cover art whenever the Library tab isn't in view.
            self.ctx.forget_all_images();
        }
        self.views.current = v;
        self.nav.focus_first = focus && v != View::Library;
        if v == View::Together {
            self.together.refresh();
        }
    }

    // ---- drawing ----

    /// Unified top navigation bar shared across Desktop and Couch / Steam Deck modes
    /// (matching the in-session zoom-out top tab bar via `shell_chrome` so out-of-game and
    /// in-game are literally one continuous shell).
    pub(super) fn unified_top_bar(&mut self, ui: &mut egui::Ui) {
        self.nav.shell_bar_ids.clear();
        let full = ui.max_rect();
        #[cfg(windows)]
        {
            self.window.titlebar_drag_rect = None;
        }
        shell_chrome::top_bar_backdrop(ui, full, 255);
        let mut start_now: Option<String> = None;
        let mut cancel_pending: Option<String> = None;
        let mut invite = false;
        let mut close_all = false;
        egui::Frame::new()
            .inner_margin(Margin::symmetric(16, 0))
            .show(ui, |ui| {
                ui.set_min_height(shell_chrome::TOP_BAR_H);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    shell_chrome::brand_header(ui, "PeerParty", false);
                    ui.add_space(10.0);
                    let mut tab_strip = shell_chrome::TabStrip::begin(ui, "shell-top-tabs");
                    for v in View::ALL {
                        let active = self.views.current == v;
                        let badge = match v {
                            View::Library if !self.lib.entries.is_empty() => {
                                Some(self.lib.entries.len().to_string())
                            }
                            _ => None,
                        };
                        let tab_r = shell_chrome::tab_pill_in_strip(
                            ui,
                            &mut tab_strip,
                            Some(v.icon()),
                            v.name(),
                            badge.as_deref(),
                            false,
                            active,
                        );
                        self.nav.shell_bar_ids.insert(tab_r.id);
                        if tab_r.clicked() {
                            self.open_view(v, false);
                        }
                    }
                    tab_strip.finish(ui);
                    if self.nav.pad_mode {
                        let gw = icons::glyph_width(Glyph::North);
                        let (gr, _) = ui.allocate_exact_size(vec2(gw + 4.0, 20.0), Sense::hover());
                        icons::glyph_alpha(
                            ui.painter(),
                            gr.center(),
                            Glyph::North,
                            self.glyph_style(),
                            0.85,
                        );
                    }
                    if self.sessions.sessions.is_empty() {
                        self.sessions.confirm_close = None;
                    }
                    self.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize] = None;
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if self.window.custom_chrome && !self.shell.embedded_live_session {
                            if let Some(act) =
                                shell_chrome::window_controls(ui, self.window.maximized)
                            {
                                match act {
                                    shell_chrome::WindowChromeAction::Minimize => ui
                                        .ctx()
                                        .send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                                    shell_chrome::WindowChromeAction::ToggleMaximize => ui
                                        .ctx()
                                        .send_viewport_cmd(egui::ViewportCommand::Maximized(
                                            !self.window.maximized,
                                        )),
                                    shell_chrome::WindowChromeAction::Close => {
                                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close)
                                    }
                                }
                            }
                            ui.add_space(6.0);
                        }
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if !self.sessions.sessions.is_empty() || !self.sessions.pending.is_empty() {
                            if !self.sessions.sessions.is_empty() {
                                ui.push_id("top-bar-close-all", |ui| {
                                    if self.sessions.confirm_close.is_some() {
                                        let r = widgets::button(
                                            ui,
                                            Some(Icon::Close),
                                            t!("nav.close_all_confirm"),
                                            widgets::Kind::Danger,
                                        );
                                        self.nav.shell_bar_ids.insert(r.id);
                                        self.nav.danger_confirm_btns
                                            [DangerConfirm::CloseAll as usize] = Some(r.id);
                                        if self.nav.pad_mode && widgets::is_focused(&r) {
                                            widgets::paint_hold_confirm_overlay(
                                                ui,
                                                r.rect,
                                                8.0,
                                                self.nav.close_hold.progress(Instant::now()),
                                                self.glyph_style(),
                                            );
                                        }
                                        let clicked_close = r.clicked();
                                        let cancel = widgets::button(
                                            ui,
                                            None,
                                            t!("common.cancel"),
                                            widgets::Kind::Ghost,
                                        );
                                        self.nav.shell_bar_ids.insert(cancel.id);
                                        if self
                                            .sessions
                                            .confirm_close
                                            .as_mut()
                                            .is_some_and(|c| std::mem::take(&mut c.focus))
                                        {
                                            cancel.request_focus();
                                        }
                                        if clicked_close {
                                            close_all = true;
                                            self.sessions.confirm_close = None;
                                        } else if cancel.clicked() {
                                            self.sessions.confirm_close = None;
                                        }
                                    } else {
                                        let r = widgets::button(
                                            ui,
                                            Some(Icon::Close),
                                            t!("nav.close_all"),
                                            widgets::Kind::Secondary,
                                        );
                                        self.nav.shell_bar_ids.insert(r.id);
                                        if r.clicked() {
                                            self.sessions.confirm_close =
                                                Some(super::CloseConfirm {
                                                    focus: widgets::nav_mode(),
                                                });
                                        }
                                    }
                                });
                                ui.push_id("top-bar-invite", |ui| {
                                    let inv_r = widgets::button(
                                        ui,
                                        Some(Icon::People),
                                        t!("nav.invite_everyone"),
                                        widgets::Kind::Secondary,
                                    )
                                    .on_hover_text(t!("nav.invite_everyone_tip"));
                                    self.nav.shell_bar_ids.insert(inv_r.id);
                                    if inv_r.clicked() {
                                        invite = true;
                                    }
                                });
                            }
                            ui.push_id("top-bar-pending", |ui| {
                                if let Some(pend) = self.sessions.pending.first() {
                                    let left =
                                        pend.at.saturating_duration_since(Instant::now()).as_secs()
                                            + 1;
                                    let r_cancel =
                                        widgets::icon_button(ui, Icon::Close, t!("common.cancel"));
                                    self.nav.shell_bar_ids.insert(r_cancel.id);
                                    if r_cancel.clicked() {
                                        cancel_pending = Some(pend.key.clone());
                                    }
                                    let r_start = widgets::button(
                                        ui,
                                        None,
                                        t!("nav.start_now"),
                                        widgets::Kind::Primary,
                                    );
                                    self.nav.shell_bar_ids.insert(r_start.id);
                                    if r_start.clicked() {
                                        start_now = Some(pend.key.clone());
                                    }
                                    ui.label(
                                        egui::RichText::new(t!(
                                            "nav.instance_in",
                                            game = pend.name,
                                            player = pend.player,
                                            n = left
                                        ))
                                        .size(12.0)
                                        .color(TEXT2),
                                    );
                                } else {
                                    let count = self.sessions.sessions.len();
                                    shell_chrome::status_pill(
                                        ui,
                                        &t!("shell.n_running", n = count),
                                        Some(theme::GOOD),
                                        false,
                                    );
                                }
                            });
                        } else {
                            ui.push_id("top-bar-idle-pills", |ui| {
                                let pad_count = self.nav.pads.device_count();
                                let summary = together::summary(&self.settings.prefs);
                                let ver_text = crate::update::current_version_tag();
                                let ver_w = shell_chrome::status_pill_width(ui, &ver_text, false);
                                let pad_w = (pad_count > 0)
                                    .then(|| shell_chrome::gamepad_pill_width(ui, pad_count));
                                let room_w = (!summary.is_empty())
                                    .then(|| shell_chrome::status_pill_width(ui, &summary, true));
                                let (show_ver, show_pad, show_room) =
                                    shell_chrome::fit_idle_top_bar_pills(
                                        ui.available_width(),
                                        ver_w,
                                        pad_w,
                                        room_w,
                                        ui.spacing().item_spacing.x,
                                    );
                                if show_ver {
                                    shell_chrome::status_pill(ui, &ver_text, None, false);
                                }
                                if show_pad {
                                    let gp = shell_chrome::gamepad_pill(
                                        ui,
                                        pad_count,
                                        self.nav.pad_mode,
                                    );
                                    if gp.hovered() {
                                        let tip: String = self
                                            .nav
                                            .pads
                                            .devices()
                                            .into_iter()
                                            .map(|d| d.label)
                                            .collect::<Vec<_>>()
                                            .join("\n");
                                        if !tip.is_empty() {
                                            gp.on_hover_text(tip);
                                        }
                                    }
                                }
                                if show_room {
                                    ui.push_id("top-bar-room-pill", |ui| {
                                        let dot = if !self.settings.prefs.room.is_empty()
                                            || self.settings.prefs.public
                                        {
                                            Some(if self.settings.prefs.internet {
                                                theme::GOOD
                                            } else {
                                                theme::WARN
                                            })
                                        } else {
                                            Some(ACCENT)
                                        };
                                        let pill_r =
                                            shell_chrome::status_pill(ui, &summary, dot, true);
                                        self.nav.shell_bar_ids.insert(pill_r.id);
                                        if pill_r.clicked() {
                                            self.open_view(View::Together, false);
                                        }
                                    });
                                }
                            });
                        }
                        if self.window.custom_chrome && !self.shell.embedded_live_session {
                            let mut drag_rect = ui.available_rect_before_wrap();
                            drag_rect.min.y = full.min.y;
                            drag_rect.max.y = full.max.y;
                            if drag_rect.width() > 4.0 {
                                #[cfg(windows)]
                                {
                                    self.window.titlebar_drag_rect = Some(drag_rect);
                                }
                                #[cfg(not(windows))]
                                {
                                    let bar_resp = ui.interact(
                                        drag_rect,
                                        ui.scope_id().with("titlebar-drag"),
                                        Sense::click_and_drag(),
                                    );
                                    if bar_resp.double_clicked() {
                                        ui.ctx().send_viewport_cmd(
                                            egui::ViewportCommand::Maximized(
                                                !self.window.maximized,
                                            ),
                                        );
                                    } else if bar_resp.drag_started_by(egui::PointerButton::Primary)
                                    {
                                        ui.ctx()
                                            .send_viewport_cmd(egui::ViewportCommand::StartDrag);
                                    }
                                }
                            }
                        }
                    });
                });
            });
        if invite {
            self.invite_everyone();
        }
        if close_all {
            self.close_all();
        }
        if let Some(k) = start_now {
            self.start_pending_now(&k);
        }
        if let Some(k) = cancel_pending {
            self.cancel_pending(&k);
        }
    }

    /// Returns the destructive confirmation kind if `focused` currently sits on an active
    /// hold-to-confirm danger button in standalone controller mode.
    fn focused_danger_confirm(&self, focused: Option<egui::Id>) -> Option<DangerConfirm> {
        if !self.nav.pad_mode || self.shell.embedded_live_session {
            return None;
        }
        let fid = focused?;
        DangerConfirm::ALL
            .into_iter()
            .find(|&kind| self.nav.danger_confirm_btns[kind as usize] == Some(fid))
            .filter(|kind| match kind {
                DangerConfirm::CloseAll => self.sessions.confirm_close.is_some(),
                DangerConfirm::LeaveRoom => {
                    self.views.current == View::Together && self.together.confirming_leave()
                }
                DangerConfirm::UnblockAll => {
                    self.views.current == View::Together && self.together.confirming_unblock()
                }
            })
    }

    /// Resolves the controller glyph style for the launcher's bottom hint bar, honoring
    /// the user's `Settings > Overlay > Button icons` override before falling back to
    /// the auto-detected controller style.
    pub(super) fn glyph_style(&self) -> pad::Style {
        match self.settings.prefs.glyphs.as_str() {
            "xbox" => pad::Style::Xbox,
            "playstation" => pad::Style::PlayStation,
            "nintendo" => pad::Style::Nintendo,
            _ => self.nav.pads.style,
        }
    }

    /// Unified 34px bottom hint bar shared with `draw_launching_shell` and `ShellUi`:
    /// controller glyphs while a controller is active, keyboard shortcuts on desktop,
    /// and the library game count or version on the right.
    pub(super) fn bottom_bar(&mut self, ui: &mut egui::Ui) -> usize {
        let style = self.glyph_style();
        let visible_count = if self.views.current == View::Library {
            self.visible_len()
        } else {
            0
        };
        let right = if self.views.current == View::Library {
            if self.lib.scanning {
                t!("library.scanning").to_string()
            } else {
                t!("library.count", n = visible_count)
            }
        } else {
            format!("PeerParty {}", crate::update::current_version_tag())
        };
        if self.nav.pad_mode {
            let focused = ui.ctx().memory(|m| m.focused());
            let typing = widgets::focused_is_text_edit(ui.ctx());
            let grid = self.views.current == View::Library
                && focused.is_none()
                && self.modals.welcome.is_none()
                && self.modals.input_stage.is_none()
                && !self.update_modal_open();
            let next = View::ALL[(View::ALL
                .iter()
                .position(|v| *v == self.views.current)
                .unwrap_or(0)
                + 1)
                % 3]
            .name();
            let mut hints: Vec<(Option<Glyph>, &str, &str)> = Vec::new();
            if self.update_modal_open() {
                if !matches!(
                    crate::update::status(),
                    Some(crate::update::Status::Restarting)
                ) {
                    hints.push((Some(Glyph::South), "", t!("hint.select")));
                    hints.push((Some(Glyph::East), "", t!("hint.back")));
                }
            } else if self.modals.input_stage.is_some() {
                hints.push((Some(Glyph::South), "", t!("hint.select")));
                hints.push((Some(Glyph::East), "", t!("hint.back")));
                hints.push((Some(Glyph::RStick), "", t!("hint.scroll")));
            } else if typing {
                if self.can_open_osk() {
                    hints.push((Some(Glyph::South), "", t!("hint.select")));
                }
                hints.push((Some(Glyph::East), "", t!("hint.back")));
            } else if grid {
                // Ordered by priority so right-edge truncation in verbose locales at
                // 1280×800 couch zoom always keeps primary actions visible.
                hints.push((Some(Glyph::South), "", t!("hint.play")));
                if self.lib.selected.is_some() {
                    hints.push((Some(Glyph::West), "", t!("hint.options")));
                }
                if !self.lib.search.is_empty() {
                    hints.push((Some(Glyph::East), "", t!("common.clear")));
                }
                hints.push((Some(Glyph::North), "", next));
                hints.push((Some(Glyph::Lb), "", t!("hint.filter")));
                hints.push((Some(Glyph::Back), "", t!("shell.hint_search")));
                let page_step = if self.settings.list_view {
                    8
                } else {
                    self.lib.grid_cols.max(1) * 2
                };
                if visible_count > page_step {
                    hints.push((Some(Glyph::Rt), "", t!("hint.page")));
                }
                hints.push((Some(Glyph::RStick), "", t!("hint.scroll")));
            } else {
                let on_danger_confirm = self.focused_danger_confirm(focused).is_some();
                hints.push((
                    Some(Glyph::South),
                    "",
                    if on_danger_confirm {
                        t!("hint.hold_confirm")
                    } else {
                        t!("hint.select")
                    },
                ));
                hints.push((Some(Glyph::East), "", t!("hint.back")));
                if self.views.current == View::Library
                    && self.lib.selected.is_some()
                    && !focused.is_some_and(|id| {
                        self.lib.is_header_id(id) || self.nav.shell_bar_ids.contains(&id)
                    })
                {
                    hints.push((Some(Glyph::Start), "", t!("hint.play")));
                }
                if self.modals.welcome.is_none() {
                    hints.push((Some(Glyph::North), "", next));
                }
                if self.views.current == View::Settings {
                    hints.push((Some(Glyph::Lb), "", t!("hint.section")));
                }
                if self.modals.welcome.is_none() {
                    hints.push((Some(Glyph::RStick), "", t!("hint.scroll")));
                }
            }
            shell_chrome::bottom_hint_bar(ui, &hints, style, &right)
        } else {
            let mut hints: Vec<(Option<Glyph>, &str, &str)> = Vec::new();
            match self.views.current {
                View::Library => {
                    hints.push((None, "Ctrl+F", t!("shell.hint_search")));
                    hints.push((None, "Ctrl+Tab", t!("shell.hint_switch_tab")));
                    if self.lib.selected.is_some() {
                        if ui.ctx().memory(|m| m.focused()).is_none() {
                            hints.push((None, "Enter", t!("hint.play")));
                        }
                        hints.push((None, "Esc", t!("shell.win_close")));
                    }
                }
                View::Together | View::Settings => {
                    hints.push((None, "Ctrl+Tab", t!("shell.hint_switch_tab")));
                    hints.push((None, "Esc", t!("hint.back")));
                }
            }
            shell_chrome::bottom_hint_bar(ui, &hints, style, &right)
        }
    }

    /// The message of the moment, floating over the bottom of the content.
    pub(super) fn snackbar(&mut self, ctx: &egui::Context, area: Rect) {
        let Some(s) = &self.modals.snack else { return };
        let age = s.at.elapsed().as_secs_f32();
        let left = s.lasts().map_or(f32::MAX, |l| l.as_secs_f32() - age);
        let fade = (age / 0.18).min(1.0).min(left / 0.3).clamp(0.0, 1.0);
        if fade < 1.0 && theme::effects() {
            ctx.request_repaint();
        }
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("snack"));
        let p = ctx.layer_painter(layer);
        let text_col = TEXT.gamma_multiply(fade);
        let g = p.layout(
            s.text.clone(),
            theme::font(13.5),
            text_col,
            (area.width() - 120.0).max(200.0),
        );
        let is_err = s.tone.is_error();
        // A problem's snack has a close mark: it stays until it's clicked (or B).
        let w = g.size().x + if is_err { 80.0 } else { 54.0 };
        let rect = Rect::from_center_size(
            pos2(area.center().x, area.bottom() - 34.0 + (1.0 - fade) * 10.0),
            vec2(w, g.size().y + 22.0),
        );
        let (color, icon) = match s.tone {
            SnackTone::Ok => (theme::GOOD, Icon::Check),
            SnackTone::Error => (theme::BAD, Icon::Warning),
            SnackTone::PadConnected => (theme::GOOD, Icon::Gamepad),
            SnackTone::PadDisconnected => (theme::WARN, Icon::Gamepad),
        };
        fx::shadow(&p, rect, 12.0, 24, 8, (120.0 * fade) as u8);
        fx::glow(&p, rect, 12.0, color.gamma_multiply(0.18 * fade), 14.0);
        p.rect_filled(rect, 12.0, theme::CARD_HI.gamma_multiply(fade));
        let top_hi = Rect::from_min_size(
            rect.min + vec2(12.0, 1.0),
            vec2((rect.width() - 24.0).max(0.0), 1.0),
        );
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((26.0 * fade) as u8));
        p.rect_stroke(
            rect,
            12.0,
            egui::Stroke::new(1.0, color.gamma_multiply(0.45 * fade)),
            egui::StrokeKind::Inside,
        );
        icon.paint(
            &p,
            pos2(rect.left() + 20.0, rect.center().y),
            15.0,
            color.gamma_multiply(fade),
        );
        p.galley(
            pos2(rect.left() + 38.0, rect.center().y - g.size().y / 2.0),
            g,
            text_col,
        );
        if !is_err {
            return;
        }
        let hit = egui::Area::new(egui::Id::unique("snack-close"))
            .order(egui::Order::Foreground)
            .fixed_pos(rect.min)
            .show(ctx, |ui| {
                let r = ui
                    .allocate_rect(rect, Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand);
                widgets::ring(ui, &r, 12.0);
                r
            })
            .inner;
        let xhot = theme::anim(
            ctx,
            hit.id.with("hot"),
            hit.hovered() || widgets::is_focused(&hit),
        );
        let xpress = theme::anim(ctx, hit.id.with("down"), hit.is_pointer_button_down_on());
        let xc = pos2(rect.right() - 20.0, rect.center().y);
        if xhot > 0.01 {
            p.circle_filled(
                xc,
                11.0,
                Color32::from_white_alpha((22.0 * xhot * fade) as u8),
            );
        }
        let x = theme::mix(TEXT2, TEXT, xhot);
        Icon::Close.paint(
            &p,
            xc + vec2(0.0, 0.6 * xpress),
            12.0,
            x.gamma_multiply(fade),
        );
        #[cfg(test)]
        ctx.data_mut(|d| d.insert_temp(egui::Id::unique("snack-rect"), rect));
        if hit.clicked() {
            self.modals.snack = None;
        }
    }
}

impl App {
    pub(super) fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Complete post-`end_pass` focus-delta haptics from the previous frame before this
        // frame's controller step can re-arm it.
        if std::mem::take(&mut self.nav.nav_haptic_armed)
            && self.settings.prefs.haptics
            && ctx.memory(|m| m.focused()) != self.nav.nav_prev_focus
        {
            self.nav.pads.pulse(pad::Haptic::Tick);
        }
        if !raw.focused {
            self.nav.last_pointer_pos = None;
        }
        // The pointer hides the focus ring; the keyboard and controller show it.
        for e in &raw.events {
            match e {
                egui::Event::PointerMoved(pos) => {
                    if !raw.focused && self.nav.pad_mode {
                        continue;
                    }
                    let deliberate = if self.nav.pad_mode {
                        match self.nav.last_pointer_pos {
                            None => {
                                self.nav.last_pointer_pos = Some(*pos);
                                false
                            }
                            Some(anchor) if anchor.distance(*pos) >= POINTER_EXIT_PAD_DIST => {
                                self.nav.last_pointer_pos = Some(*pos);
                                true
                            }
                            Some(_) => false,
                        }
                    } else {
                        self.nav.last_pointer_pos = Some(*pos);
                        true
                    };
                    if deliberate {
                        widgets::set_nav_mode(false);
                        self.nav.pad_mode = false;
                    }
                }
                egui::Event::PointerButton { pos, .. } | egui::Event::Touch { pos, .. } => {
                    self.nav.last_pointer_pos = Some(*pos);
                    widgets::set_nav_mode(false);
                    self.nav.pad_mode = false;
                }
                egui::Event::MouseWheel { .. } => {
                    widgets::set_nav_mode(false);
                    self.nav.pad_mode = false;
                }
                egui::Event::Key {
                    key: Key::Tab | Key::ArrowUp | Key::ArrowDown | Key::ArrowLeft | Key::ArrowRight,
                    pressed: true,
                    ..
                } => {
                    widgets::set_nav_mode(true);
                    self.nav.pad_mode = false;
                }
                _ => {}
            }
        }
        self.controller(ctx, raw);
    }

    pub(super) fn step_logic(&mut self, ctx: &egui::Context) {
        if self.lib.poll_scan(&self.settings) {
            self.rekey_moved_games();
        }
        self.icons.poll(ctx);
        self.updates_tick(ctx);
        self.poll_steamos_install();
        self.poll_pad_toasts();
        self.tick();
        #[cfg(target_os = "linux")]
        {
            let cur = crate::backend::linux::pads::suspend_secs();
            if cur > self.window.last_suspend_secs {
                self.window.last_suspend_secs = cur;
                self.window.invalidate_couch_zoom();
            }
        }
        #[cfg(not(windows))]
        self.sync_couch_zoom(ctx);
        self.remember_window(ctx);
    }

    /// Surfaces a subtle non-blocking toast when a controller connects (in any mode) or
    /// disconnects (in couch / controller mode), gated by a zero-allocation generation
    /// counter and a 2 s startup grace window so boot never spams notifications.
    fn poll_pad_toasts(&mut self) {
        let dev_gen = self.nav.pads.devices_gen();
        if dev_gen == self.nav.known_pads_gen {
            return;
        }
        self.nav.known_pads_gen = dev_gen;
        let cur: Vec<(String, String)> = self
            .nav
            .pads
            .devices()
            .into_iter()
            .map(|d| (d.id, d.label))
            .collect();
        let prev = std::mem::replace(&mut self.nav.known_pads, cur.clone());
        if self.nav.started_at.elapsed() < Duration::from_secs(2) {
            return;
        }
        if self.modals.welcome.is_some()
            || self.modals.input_stage.is_some()
            || self.update_modal_open()
            || self
                .modals
                .snack
                .as_ref()
                .is_some_and(|s| s.tone.is_error())
        {
            return;
        }
        if let Some((_, name)) = cur
            .iter()
            .find(|(id, _)| !prev.iter().any(|(pid, _)| pid == id))
        {
            self.say_tone(
                t!("snack.pad_connected", name = name),
                SnackTone::PadConnected,
            );
        } else {
            #[cfg(not(windows))]
            let couch = self.window.couch_mode;
            #[cfg(windows)]
            let couch = false;
            if (couch || self.nav.pad_mode)
                && let Some((_, name)) = prev
                    .iter()
                    .find(|(id, _)| !cur.iter().any(|(cid, _)| cid == id))
            {
                self.say_tone(
                    t!("snack.pad_disconnected", name = name),
                    SnackTone::PadDisconnected,
                );
            }
        }
    }

    /// Recomputes handheld / 10-foot UI zoom when a Linux / Steam Deck session docks to
    /// an external TV, undocks back to the built-in display, or receives a new native DPI
    /// scale from XWayland/Wayland, cancelling out `native_pixels_per_point` so the UI
    /// never double-scales.
    #[cfg(not(windows))]
    fn sync_couch_zoom(&mut self, ctx: &egui::Context) {
        if !self.window.couch_mode {
            return;
        }
        let Some((phys_w, phys_h)) =
            couch_physical_size(ctx.content_rect(), ctx.pixels_per_point())
        else {
            return;
        };
        let native_ppp = ctx.native_pixels_per_point().unwrap_or(1.0);
        let rw = phys_w.round() as u32;
        let rh = phys_h.round() as u32;
        let nm = (native_ppp * 1000.0).round() as u32;
        if rw.abs_diff(self.window.last_couch_phys_w) <= 2
            && rh.abs_diff(self.window.last_couch_phys_h) <= 2
            && nm.abs_diff(self.window.last_couch_native_milli) <= 5
        {
            return;
        }
        self.window.last_couch_phys_w = rw;
        self.window.last_couch_phys_h = rh;
        self.window.last_couch_native_milli = nm;
        let target_ppp = couch_target_ppp(
            true,
            phys_w,
            phys_h,
            std::env::var(peerparty_protocol::env::UI_SCALE)
                .ok()
                .as_deref(),
        );
        let zoom = couch_zoom_for_native(target_ppp, native_ppp);
        if (zoom - self.window.last_couch_zoom).abs() > 0.001 {
            eprintln!(
                "peerparty: ui: couch scale sync phys={rw}x{rh} native_ppp={native_ppp:.2} target_ppp={target_ppp:.2} zoom={zoom:.3}"
            );
            self.window.last_couch_zoom = zoom;
            ctx.set_zoom_factor(zoom);
        }
    }

    pub(super) fn draw_frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        widgets::set_pad_mode(&ctx, self.nav.pad_mode);
        if !widgets::nav_mode() || ctx.memory(|m| m.focused()).is_none() {
            widgets::reset_focus_scroll(&ctx);
        }
        let modal_open = self.modals.welcome.is_some()
            || self.modals.input_stage.is_some()
            || self.update_modal_open();
        let popup_open = egui::Popup::is_any_open(&ctx);
        if !modal_open && !popup_open {
            if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::F)) {
                self.open_view(View::Library, false);
                self.lib.focus_search = true;
            }
            let prev_tab = ctx.input_mut(|i| {
                i.consume_key(
                    egui::Modifiers {
                        command: true,
                        shift: true,
                        ..egui::Modifiers::NONE
                    },
                    Key::Tab,
                )
            });
            let next_tab =
                !prev_tab && ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, Key::Tab));
            if prev_tab || next_tab {
                let idx = View::ALL
                    .iter()
                    .position(|v| *v == self.views.current)
                    .unwrap_or(0);
                let next = if prev_tab {
                    View::ALL[(idx + View::ALL.len() - 1) % View::ALL.len()]
                } else {
                    View::ALL[(idx + 1) % View::ALL.len()]
                };
                widgets::set_nav_mode(true);
                self.nav.pad_mode = false;
                self.open_view(next, true);
            }
            for (k, v) in [
                (Key::Num1, View::Library),
                (Key::Num2, View::Together),
                (Key::Num3, View::Settings),
            ] {
                if ctx.input_mut(|i| i.consume_key(egui::Modifiers::COMMAND, k)) {
                    widgets::set_nav_mode(true);
                    self.nav.pad_mode = false;
                    self.open_view(v, true);
                    break;
                }
            }
            if self.views.current == View::Library
                && !self.lib.scanning
                && ctx.input_mut(|i| {
                    i.consume_key(egui::Modifiers::NONE, Key::F5)
                        || i.consume_key(egui::Modifiers::COMMAND, Key::R)
                })
            {
                self.rescan();
            }
        }
        let typing = widgets::focused_is_text_edit(&ctx);
        if !modal_open
            && !typing
            && !popup_open
            && self.views.current == View::Library
            && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Slash))
        {
            self.lib.focus_search = true;
        }
        if !modal_open && ctx.input(|i| i.key_pressed(Key::Escape)) && !popup_open {
            if let Some(focused) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(focused));
            } else if self.views.current != View::Library {
                self.open_view(View::Library, false);
            } else if self.lib.selected.is_some() {
                self.select_game(None);
            } else {
                self.lib.search.clear();
            }
        }
        let enter = !modal_open
            && !typing
            && self.views.current == View::Library
            && ctx.memory(|m| m.focused()).is_none()
            && ctx.input(|i| i.key_pressed(Key::Enter));
        if self.views.current == View::Library && !modal_open {
            if !typing && ctx.memory(|m| m.focused()).is_none() && !popup_open {
                for (k, bit) in [
                    (Key::ArrowUp, pad::UP),
                    (Key::ArrowDown, pad::DOWN),
                    (Key::ArrowLeft, pad::LEFT),
                    (Key::ArrowRight, pad::RIGHT),
                ] {
                    if ctx.input(|i| i.key_pressed(k)) {
                        self.nav.pad_fire |= bit;
                    }
                }
                let home = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Home));
                let end =
                    !home && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::End));
                if home || end {
                    let visible = self.visible();
                    if let Some(&idx) = if home {
                        visible.first()
                    } else {
                        visible.last()
                    } {
                        widgets::set_nav_mode(true);
                        self.nav.pad_mode = false;
                        self.select_game(Some(self.lib.entry_key(idx).to_string()));
                        self.lib.scroll_to_selected = true;
                    }
                }
            }
            self.grid_pad(&ctx);
        }

        egui::Panel::top("unified-nav")
            .resizable(false)
            .exact_size(52.0)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                nav::scope(ui, "app-top-bar", |ui| self.unified_top_bar(ui))
            });
        let active_scope = match self.views.current {
            View::Library => "app-library",
            View::Together => "app-together",
            View::Settings => "app-settings",
        };
        nav::bridge_down(&ctx, "app-top-bar", active_scope);
        egui::Panel::bottom("hints")
            .exact_size(shell_chrome::BOTTOM_BAR_H)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.bottom_bar(ui);
            });
        let view_t = if theme::effects() {
            self.views
                .anim_at
                .map_or(1.0, |t| (t.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0))
        } else {
            1.0
        };
        let view_ease = if view_t < 1.0 {
            ctx.request_repaint();
            1.0 - (1.0 - view_t).powi(3)
        } else {
            self.views.anim_at = None;
            1.0
        };
        let view_slide = if view_ease < 1.0 {
            self.views.slide_dir * 10.0 * (1.0 - view_ease)
        } else {
            0.0
        };
        if let Some(key) = self
            .lib
            .selected
            .clone()
            .filter(|_| self.views.current == View::Library)
        {
            let (det_ease, det_slide) = self.details_anim(&ctx);
            let panel_ease = view_ease * det_ease;
            let wide = ui.ctx().content_rect().width() >= 1220.0;
            egui::Panel::right("game")
                .resizable(false)
                .show_separator_line(false)
                .exact_size(if wide { 436.0 } else { 392.0 })
                .frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin {
                    left: (6 + det_slide).max(0),
                    right: (18 - det_slide).max(0),
                    top: 14,
                    bottom: 14,
                }))
                .show(ui, |ui| {
                    if panel_ease < 1.0 {
                        ui.multiply_opacity(panel_ease);
                    }
                    let card_out = egui::Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(
                            theme::SURFACE.r(),
                            theme::SURFACE.g(),
                            theme::SURFACE.b(),
                            248,
                        ))
                        .stroke(egui::Stroke::new(1.0, theme::line_strong()))
                        .corner_radius(egui::CornerRadius::same(14))
                        .shadow(egui::Shadow {
                            offset: [0, 4],
                            blur: 12,
                            spread: 0,
                            color: Color32::from_black_alpha(76),
                        })
                        .inner_margin(Margin::ZERO)
                        .show(ui, |ui| {
                            nav::scope_trapped(ui, "app-details", |ui| self.details(ui, key))
                        });
                    let pr = card_out.response.rect;
                    let phi = Rect::from_min_size(
                        pr.min + vec2(14.0, 1.0),
                        vec2((pr.width() - 28.0).max(0.0), 1.0),
                    );
                    ui.painter()
                        .rect_filled(phi, 0.5, Color32::from_white_alpha(26));
                });
        } else {
            self.lib.details_rect = None;
            self.views.details_anim_at = None;
        }
        let selected_glow = (self.views.current == View::Library)
            .then_some(self.lib.selected.as_deref())
            .flatten()
            .and_then(|k| self.lib.game(k).map(|g| self.icons.glow_of(g, k)));
        let target_ambient = selected_glow.unwrap_or(ACCENT);
        let amb_dt = if theme::effects() { 0.28 } else { 0.0 };
        let amb_r = ctx.animate_value_with_time(
            egui::Id::unique("ambient-glow-r"),
            f32::from(target_ambient.r()),
            amb_dt,
        );
        let amb_g = ctx.animate_value_with_time(
            egui::Id::unique("ambient-glow-g"),
            f32::from(target_ambient.g()),
            amb_dt,
        );
        let amb_b = ctx.animate_value_with_time(
            egui::Id::unique("ambient-glow-b"),
            f32::from(target_ambient.b()),
            amb_dt,
        );
        let amb_strength = ctx.animate_value_with_time(
            egui::Id::unique("ambient-glow-a"),
            if selected_glow.is_some() { 0.11 } else { 0.07 },
            amb_dt,
        );
        let ambient = Color32::from_rgb(
            amb_r.round().clamp(0.0, 255.0) as u8,
            amb_g.round().clamp(0.0, 255.0) as u8,
            amb_b.round().clamp(0.0, 255.0) as u8,
        );
        let mut content = Rect::NOTHING;
        let slide_px = view_slide.round() as i8;
        egui::CentralPanel::default()
            .frame(egui::Frame::new().fill(theme::BG).inner_margin(Margin {
                left: (26 + slide_px).max(0),
                right: (26 - slide_px).max(0),
                top: 0,
                bottom: 0,
            }))
            .show(ui, |ui| {
                let p = ui.painter();
                let full = ui.clip_rect();
                content = full;
                fx::light(
                    p,
                    pos2(full.left() + full.width() * 0.3, full.top() - 40.0),
                    vec2(full.width() * 0.6, 280.0),
                    ambient.gamma_multiply(amb_strength),
                );
                fx::light(
                    p,
                    pos2(full.right() + 40.0, full.top() + full.height() * 0.35),
                    vec2(320.0, full.height() * 0.5),
                    theme::mix(theme::VIOLET, ambient, 0.35).gamma_multiply(0.06),
                );
                if view_ease < 1.0 {
                    ui.multiply_opacity(view_ease);
                }
                match self.views.current {
                    View::Library => nav::scope(ui, "app-library", |ui| self.library(ui)),
                    View::Together => {
                        nav::scope_trapped(ui, "app-together", |ui| self.together_page(ui))
                    }
                    View::Settings => {
                        nav::scope_trapped(ui, "app-settings", |ui| self.settings_page(ui))
                    }
                }
            });
        if self.modals.welcome.is_some() {
            self.welcome_modal(&ctx);
        }
        if let Some(mut stage) = self.modals.input_stage.take() {
            let key = stage.game_key.clone();
            let mut o = self.settings.options(&key);
            let count = usize::from(
                o.players
                    .clamp(2, crate::launch::SplitScreen::MAX_INSTANCES as u8),
            );
            let names: Vec<String> = (0..count).map(|i| self.player_name(i as u32)).collect();
            let pads = self.nav.pads.devices();
            #[cfg(unix)]
            let stage_front =
                ctx.input(|i| i.focused) && platform::in_front() && !self.window.hidden_for_session;
            #[cfg(not(unix))]
            let stage_front = ctx.input(|i| i.focused) && platform::in_front();
            let active_pad = if stage_front {
                pads.iter().find(|d| d.active).cloned()
            } else {
                None
            };
            let kbm_ctx = ctx.clone();
            let kbm = crate::host::input_hub::list_kbm_devices_with_wake(move || {
                kbm_ctx.request_repaint();
            });
            let (closed, changed) = input_stage::show_modal(
                &ctx,
                &mut stage,
                &mut o,
                &names,
                &pads,
                active_pad.as_ref(),
                &kbm,
            );
            if changed {
                self.settings.games.insert(key, o);
                self.save_settings();
            }
            if closed {
                if let Some(prev) = self.nav.saved_focus.take() {
                    ctx.memory_mut(|m| m.request_focus(prev));
                } else if self.nav.pad_mode || widgets::nav_mode() {
                    self.nav.focus_configure = true;
                }
                ctx.request_repaint();
            } else {
                self.modals.input_stage = Some(stage);
            }
        }
        if self.update_modal_open() {
            self.update_modal(&ctx);
        }
        nav::end_frame(&ctx);
        let value_changed = widgets::take_value_changed(&ctx);
        if self.nav.nav_haptic_armed {
            if value_changed {
                self.nav.nav_haptic_armed = false;
                if self.settings.prefs.haptics {
                    self.nav.pads.pulse(pad::Haptic::Tick);
                }
            } else {
                // Directional focus resolves in egui's `end_pass()` after `draw_frame`;
                // request one immediate pass so `prepare_raw_input` checks the committed focus.
                ctx.request_repaint();
            }
        }
        self.snackbar(&ctx, content);
        if enter && let Some(k) = self.lib.selected.clone() {
            self.play(&k);
        }
    }

    fn can_open_osk(&self) -> bool {
        #[cfg(unix)]
        let in_gamescope = crate::backend::linux::display::in_gamescope();
        #[cfg(not(unix))]
        let in_gamescope = false;
        crate::steamos::should_open_steam_keyboard(
            self.nav.pad_mode,
            in_gamescope,
            self.steamos.on_steamos,
            true,
        )
    }

    /// Invokes Steam's native on-screen keyboard when the user explicitly presses `A` on a
    /// focused text field on Steam Deck / Gamescope. Returns `true` when OSK mode is active
    /// so callers suppress `Key::Enter` unfocus.
    pub(super) fn trigger_osk_now(&mut self) -> bool {
        #[cfg(unix)]
        let in_gamescope = crate::backend::linux::display::in_gamescope();
        #[cfg(not(unix))]
        let in_gamescope = false;
        if !crate::steamos::should_open_steam_keyboard(
            self.nav.pad_mode,
            in_gamescope,
            self.steamos.on_steamos,
            true,
        ) {
            return false;
        }
        let now = Instant::now();
        if self
            .nav
            .osk_last_at
            .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(600))
        {
            self.nav.osk_last_at = Some(now);
            crate::steamos::open_steam_keyboard(in_gamescope);
        }
        true
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        self.prepare_raw_input(ctx, raw);
    }

    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.step_logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw_frame(ui);
    }
}

/// Takes the focus for the first control of a page when asked.
pub(super) fn first_focus(r: &egui::Response, flag: &mut bool) {
    if std::mem::take(flag) {
        r.request_focus();
        r.scroll_to_me(Some(egui::Align::Center));
    }
}

/// The pointer, if it's over `rect`.
pub(super) fn hover_in(ui: &egui::Ui, rect: Rect) -> Option<Pos2> {
    ui.ctx().pointer_hover_pos().filter(|p| rect.contains(*p))
}

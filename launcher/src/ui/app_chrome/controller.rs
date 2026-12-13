//! Gamepad/controller navigation, focus traversal, and chord recording for `App`.

use std::time::Instant;

use eframe::egui::{self, Key};
use peerparty_launcher_ui_kit::padgate;

use crate::host::pad;
use crate::platform;
use crate::t;
use crate::ui::{App, DangerConfirm, View, nav, shared, theme, welcome, widgets};

pub(super) fn cycle_view(current: View, reverse: bool) -> View {
    let idx = View::ALL.iter().position(|v| *v == current).unwrap_or(0);
    if reverse {
        View::ALL[(idx + View::ALL.len() - 1) % View::ALL.len()]
    } else {
        View::ALL[(idx + 1) % View::ALL.len()]
    }
}

pub(super) fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

pub(super) fn push_key(raw: &mut egui::RawInput, k: Key) {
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
    pub(crate) fn controller(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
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
    pub(crate) fn focus_in_details(&self, ctx: &egui::Context) -> bool {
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
    pub(crate) fn should_scroll_library(&self, ctx: &egui::Context) -> bool {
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
    pub(crate) fn ensure_visible_selection(&mut self, preferred: Option<String>) {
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
    pub(crate) fn record_chord(&mut self, pad: u32, now: Instant) {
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

    pub(crate) fn keys_for(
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
    pub(crate) fn grid_pad(&mut self, ctx: &egui::Context) {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cycle_view_wraps_forward_and_backward() {
        assert_eq!(cycle_view(View::Library, false), View::Together);
        assert_eq!(cycle_view(View::Together, false), View::Settings);
        assert_eq!(cycle_view(View::Settings, false), View::Library);

        assert_eq!(cycle_view(View::Library, true), View::Settings);
        assert_eq!(cycle_view(View::Settings, true), View::Together);
        assert_eq!(cycle_view(View::Together, true), View::Library);
    }

    #[test]
    fn ease_out_cubic_clamps_and_eases() {
        assert_eq!(ease_out_cubic(-0.5), 0.0);
        assert_eq!(ease_out_cubic(0.0), 0.0);
        assert!((ease_out_cubic(0.5) - 0.875).abs() < 1e-6);
        assert_eq!(ease_out_cubic(1.0), 1.0);
        assert_eq!(ease_out_cubic(1.5), 1.0);
    }
}

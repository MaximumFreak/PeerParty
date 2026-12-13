//! Main frame lifecycle (`eframe::App`), raw-input preprocessing, shortcuts, and modals.

mod bars;
mod controller;

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Key, Margin, Pos2, Rect, pos2, vec2};

use crate::host::pad;
use crate::platform;
use crate::t;
use crate::ui::theme::{self, ACCENT, SIDEBAR};
use crate::ui::{
    App, POINTER_EXIT_PAD_DIST, SnackTone, View, fx, input_stage, nav, shell_chrome, widgets,
};
#[cfg(not(windows))]
use crate::ui::{couch_physical_size, couch_target_ppp, couch_zoom_for_native};
use controller::{cycle_view, ease_out_cubic};

impl App {
    pub(crate) fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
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

    pub(crate) fn step_logic(&mut self, ctx: &egui::Context) {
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

    pub(crate) fn draw_frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        widgets::set_pad_mode(&ctx, self.nav.pad_mode);
        if !widgets::nav_mode() || ctx.memory(|m| m.focused()).is_none() {
            widgets::reset_focus_scroll(&ctx);
        }
        let modal_open = self.modals.welcome.is_some()
            || self.modals.input_stage.is_some()
            || self.update_modal_open();
        let popup_open = egui::Popup::is_any_open(&ctx);
        let enter = self.handle_frame_shortcuts(&ctx, modal_open, popup_open);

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

        let (view_ease, view_slide) = self.view_transition_state(&ctx);
        self.draw_details_panel(ui, &ctx, view_ease);
        let (ambient, amb_strength) = self.compute_ambient_glow(&ctx);
        let content = self.draw_central_content(ui, ambient, amb_strength, view_ease, view_slide);

        if self.modals.welcome.is_some() {
            self.welcome_modal(&ctx);
        }
        if self.modals.input_stage.is_some() {
            self.draw_input_stage_modal(&ctx);
        }
        if self.update_modal_open() {
            self.update_modal(&ctx);
        }
        self.finish_frame_haptics(&ctx);
        self.snackbar(&ctx, content);
        if enter && let Some(k) = self.lib.selected.clone() {
            self.play(&k);
        }
    }

    fn handle_frame_shortcuts(
        &mut self,
        ctx: &egui::Context,
        modal_open: bool,
        popup_open: bool,
    ) -> bool {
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
                let next = cycle_view(self.views.current, prev_tab);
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
        let typing = widgets::focused_is_text_edit(ctx);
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
            self.grid_pad(ctx);
        }
        enter
    }

    fn view_transition_state(&mut self, ctx: &egui::Context) -> (f32, f32) {
        let view_t = if theme::effects() {
            self.views
                .anim_at
                .map_or(1.0, |t| (t.elapsed().as_secs_f32() / 0.12).clamp(0.0, 1.0))
        } else {
            1.0
        };
        let view_ease = if view_t < 1.0 {
            ctx.request_repaint();
            ease_out_cubic(view_t)
        } else {
            self.views.anim_at = None;
            1.0
        };
        let view_slide = if view_ease < 1.0 {
            self.views.slide_dir * 10.0 * (1.0 - view_ease)
        } else {
            0.0
        };
        (view_ease, view_slide)
    }

    fn draw_details_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, view_ease: f32) {
        let Some(key) = self
            .lib
            .selected
            .clone()
            .filter(|_| self.views.current == View::Library)
        else {
            self.lib.details_rect = None;
            self.views.details_anim_at = None;
            return;
        };
        let (det_ease, det_slide) = self.details_anim(ctx);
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
    }

    fn compute_ambient_glow(&self, ctx: &egui::Context) -> (Color32, f32) {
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
        (ambient, amb_strength)
    }

    fn draw_central_content(
        &mut self,
        ui: &mut egui::Ui,
        ambient: Color32,
        amb_strength: f32,
        view_ease: f32,
        view_slide: f32,
    ) -> Rect {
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
        content
    }

    fn draw_input_stage_modal(&mut self, ctx: &egui::Context) {
        let Some(mut stage) = self.modals.input_stage.take() else {
            return;
        };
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
            ctx,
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

    fn finish_frame_haptics(&mut self, ctx: &egui::Context) {
        nav::end_frame(ctx);
        let value_changed = widgets::take_value_changed(ctx);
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
    pub(crate) fn trigger_osk_now(&mut self) -> bool {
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
pub(crate) fn first_focus(r: &egui::Response, flag: &mut bool) {
    if std::mem::take(flag) {
        r.request_focus();
        r.scroll_to_me(Some(egui::Align::Center));
    }
}

/// The pointer, if it's over `rect`.
pub(crate) fn hover_in(ui: &egui::Ui, rect: Rect) -> Option<Pos2> {
    ui.ctx().pointer_hover_pos().filter(|p| rect.contains(*p))
}

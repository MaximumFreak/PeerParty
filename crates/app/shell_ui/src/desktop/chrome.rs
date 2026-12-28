//! Main frame lifecycle (`eframe::App`), raw-input preprocessing, shortcuts, and modals.

use std::time::Duration;

use eframe::egui::{self, Color32, Key, Margin, Pos2, Rect, pos2, vec2};

use crate::app::IdleShellUi;
use crate::desktop::{DesktopState, SnackTone, fx, input_stage, nav, shell_chrome, widgets};
#[cfg(not(windows))]
use crate::desktop::{couch_physical_size, couch_target_ppp, couch_zoom_for_native};
use crate::types::ShellTab;
use peerparty_input::pad;
use peerparty_rt::t;
use peerparty_ui_kit::theme::{self, ACCENT, SIDEBAR};

impl IdleShellUi {
    pub(crate) fn sync_desktop_tab_anim(&mut self) {
        if let Some(next) = self.desktop_mut().views.pending_tab_switch.take() {
            self.switch_tab(next, false);
        }
    }

    /// Preprocesses raw input events, updates pointer/pad mode, and polls controller navigation.
    pub fn prepare_raw_input(&mut self, ctx: &egui::Context, raw: &mut egui::RawInput) {
        // Complete post-`end_pass` focus-delta haptics from the previous frame before this
        // frame's controller step can re-arm it.
        let mut pad_mode = {
            let d = self.desktop_mut();
            if std::mem::take(&mut d.nav.reset_idle_pointer) {
                self.reset_idle_pointer();
            }
            let d = self.desktop_mut();
            if std::mem::take(&mut d.nav.nav_haptic_armed)
                && d.settings.prefs.ui.haptics
                && ctx.memory(|m| m.focused()) != d.nav.nav_prev_focus
            {
                d.nav.pads.pulse(pad::Haptic::Tick);
            }
            d.nav.pad_mode
        };
        // The pointer hides the focus ring; the keyboard and controller show it.
        self.process_idle_raw_events(raw, &mut pad_mode);
        let d = self.desktop_mut();
        d.nav.pad_mode = pad_mode;
        d.controller(ctx, raw);
        self.sync_desktop_tab_anim();
    }

    /// Advances non-UI background state and syncs pending tab transition animations.
    pub fn step_logic(&mut self, ctx: &egui::Context) {
        self.desktop_mut().step_logic_inner(ctx);
        self.sync_desktop_tab_anim();
    }

    /// Renders a single desktop/idle shell frame including top bar, active tab, and modals.
    pub fn draw_frame(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        let (modal_open, pad_mode) = {
            let d = self.desktop();
            let modal = d.modals.welcome.is_some()
                || d.modals.input_stage.is_some()
                || d.update_modal_open();
            (modal, d.nav.pad_mode)
        };
        widgets::set_pad_mode(&ctx, pad_mode);
        if !widgets::nav_mode() || ctx.memory(|m| m.focused()).is_none() {
            widgets::reset_focus_scroll(&ctx);
        }
        let popup_open = egui::Popup::is_any_open(&ctx);
        let enter = self.handle_frame_shortcuts(&ctx, modal_open, popup_open);

        egui::Panel::top("unified-nav")
            .resizable(false)
            .exact_size(52.0)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                nav::scope(ui, "app-top-bar", |ui| self.unified_top_bar(ui));
            });
        let active_scope = match self.desktop().views.current {
            ShellTab::Library => "app-library",
            ShellTab::Players => "app-together",
            _ => "app-settings",
        };
        nav::bridge_down(&ctx, "app-top-bar", active_scope);
        egui::Panel::bottom("hints")
            .exact_size(shell_chrome::BOTTOM_BAR_H)
            .frame(egui::Frame::new().fill(SIDEBAR).inner_margin(Margin::ZERO))
            .show(ui, |ui| {
                self.bottom_bar(ui);
            });

        let (view_ease, view_slide) = self.view_transition_state(&ctx);
        let d = self.desktop_mut();
        d.draw_details_panel(ui, &ctx, view_ease);
        let (ambient, amb_strength) = d.compute_ambient_glow(&ctx);
        let content = d.draw_central_content(ui, ambient, amb_strength, view_ease, view_slide);

        if d.modals.welcome.is_some() {
            d.welcome_modal(&ctx);
        }
        if d.modals.input_stage.is_some() {
            d.draw_input_stage_modal(&ctx);
        }
        if d.update_modal_open() {
            d.update_modal(&ctx);
        }
        d.finish_frame_haptics(&ctx);
        d.snackbar(&ctx, content);
        if enter && let Some(k) = d.lib.selected.clone() {
            d.play(&k);
        }
        self.sync_desktop_tab_anim();
    }

    fn handle_frame_shortcuts(
        &mut self,
        ctx: &egui::Context,
        modal_open: bool,
        popup_open: bool,
    ) -> bool {
        let typing = widgets::focused_is_text_edit(ctx);
        let (cur_tab, can_rescan) = {
            let d = self.desktop();
            (d.views.current, !d.lib.scanning)
        };
        self.tab = cur_tab;
        let shortcuts = self.handle_idle_shortcuts(ctx, modal_open, popup_open, typing, can_rescan);
        let d = self.desktop_mut();
        if let Some((tab, focus)) = shortcuts.switched_tab {
            if focus {
                d.nav.pad_mode = false;
            }
            d.open_view(tab, focus);
        }
        if shortcuts.focus_search {
            d.lib.focus_search = true;
        }
        if shortcuts.rescan {
            d.rescan();
        }
        if shortcuts.esc_pressed {
            if let Some(focused) = ctx.memory(|m| m.focused()) {
                ctx.memory_mut(|m| m.surrender_focus(focused));
            } else if d.views.current != ShellTab::Library {
                d.open_view(ShellTab::Library, false);
            } else if d.lib.selected.is_some() {
                d.select_game(None);
            } else {
                d.lib.search.clear();
            }
        }
        let enter = !modal_open
            && !typing
            && d.views.current == ShellTab::Library
            && ctx.memory(|m| m.focused()).is_none()
            && ctx.input(|i| i.key_pressed(Key::Enter));
        if d.views.current == ShellTab::Library && !modal_open {
            if !typing && ctx.memory(|m| m.focused()).is_none() && !popup_open {
                for (k, bit) in [
                    (Key::ArrowUp, pad::UP),
                    (Key::ArrowDown, pad::DOWN),
                    (Key::ArrowLeft, pad::LEFT),
                    (Key::ArrowRight, pad::RIGHT),
                ] {
                    if ctx.input(|i| i.key_pressed(k)) {
                        d.nav.pad_fire |= bit;
                    }
                }
                let home = ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Home));
                let end =
                    !home && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::End));
                if home || end {
                    let visible = d.visible();
                    if let Some(&idx) = if home {
                        visible.first()
                    } else {
                        visible.last()
                    } {
                        widgets::set_nav_mode(true);
                        d.nav.pad_mode = false;
                        d.select_game(Some(d.lib.entry_key(idx).to_string()));
                        d.lib.scroll_to_selected = true;
                    }
                }
            }
            d.grid_pad(ctx);
        }
        self.sync_desktop_tab_anim();
        enter
    }

    fn view_transition_state(&mut self, ctx: &egui::Context) -> (f32, f32) {
        self.tab_transition(ctx, theme::effects())
    }
}

impl DesktopState {
    pub(crate) fn step_logic_inner(&mut self, ctx: &egui::Context) {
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
            let cur = self.backend.linux_suspend_secs();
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

    fn draw_details_panel(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, view_ease: f32) {
        let Some(key) = self
            .lib
            .selected
            .clone()
            .filter(|_| self.views.current == ShellTab::Library)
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
                        nav::scope_trapped(ui, "app-details", |ui| self.details(ui, key));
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
        let selected_glow = (self.views.current == ShellTab::Library)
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
                    ShellTab::Library => nav::scope(ui, "app-library", |ui| self.library(ui)),
                    ShellTab::Players => {
                        nav::scope_trapped(ui, "app-together", |ui| self.together_page(ui));
                    }
                    _ => nav::scope_trapped(ui, "app-settings", |ui| self.settings_page(ui)),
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
        let count = usize::from(o.players.clamp(
            2,
            peerparty_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
        ));
        let names: Vec<String> = (0..count).map(|i| self.player_name(i as u32)).collect();
        let pads = self.nav.pads.devices();
        #[cfg(unix)]
        let stage_front =
            ctx.input(|i| i.focused) && self.backend.in_front() && !self.window.hidden_for_session;
        #[cfg(not(unix))]
        let stage_front = ctx.input(|i| i.focused) && self.backend.in_front();
        let active_pad = if stage_front {
            pads.iter().find(|d| d.active).cloned()
        } else {
            None
        };
        let kbm_ctx = ctx.clone();
        let kbm = peerparty_input::input_hub::list_kbm_devices_with_wake(move || {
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
                if self.settings.prefs.ui.haptics {
                    self.nav.pads.pulse(pad::Haptic::Tick);
                }
            } else {
                // Directional focus resolves in egui's `end_pass()` after `draw_frame`;
                // request one immediate pass so `prepare_raw_input` checks the committed focus.
                ctx.request_repaint();
            }
        }
    }

    pub(super) fn can_open_osk(&self) -> bool {
        IdleShellUi::can_open_osk_for(self.nav.pad_mode, self.steamos.on_steamos)
    }

    /// Invokes Steam's native on-screen keyboard when the user explicitly presses `A` on a
    /// focused text field on Steam Deck / Gamescope. Returns `true` when OSK mode is active
    /// so callers suppress `Key::Enter` unfocus.
    pub(crate) fn trigger_osk_now(&mut self) -> bool {
        IdleShellUi::trigger_osk_for_state(
            &mut self.nav.osk_last_at,
            self.nav.pad_mode,
            self.steamos.on_steamos,
        )
    }
}

impl eframe::App for IdleShellUi {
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

/// Paints the shared bloom, shadow, spotlight, and top hairline chrome behind a modal card.
pub(super) fn paint_modal_chrome(
    ui: &egui::Ui,
    shell: egui::layers::ShapeIdx,
    r: Rect,
    shadow_offset_y: i8,
    shadow_blur: u8,
    glow_blur: f32,
) {
    ui.painter().set(
        shell,
        egui::Shape::Vec(vec![
            fx::glow_shape(r, 18.0, ACCENT.gamma_multiply(0.16), glow_blur),
            egui::Shadow {
                offset: [0, shadow_offset_y],
                blur: shadow_blur,
                spread: 0,
                color: Color32::from_black_alpha(160),
            }
            .as_shape(r, 18.0)
            .into(),
        ]),
    );
    let p = ui.painter();
    fx::spotlight(
        p,
        r,
        18.0,
        pos2(r.center().x, r.top() + 2.0),
        r.width() * 0.6,
        ACCENT.gamma_multiply(0.12),
    );
    fx::paint_top_hairline(p, r, 18.0, 28);
}

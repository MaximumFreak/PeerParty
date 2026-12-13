//! Top navigation/session bar, bottom controller hint bar, snackbar, and view transitions.

use std::time::Instant;

use eframe::egui::{self, Color32, Margin, Rect, Sense, pos2, vec2};

use crate::host::pad;
use crate::t;
use crate::ui::icons::{self, Glyph, Icon};
use crate::ui::theme::{self, ACCENT, TEXT, TEXT2};
use crate::ui::{
    App, CloseConfirm, DangerConfirm, SnackTone, View, fx, nav, settings, shell_chrome, together,
    widgets,
};

#[derive(Default)]
struct TopBarActions {
    start_now: Option<String>,
    cancel_pending: Option<String>,
    invite: bool,
    close_all: bool,
}

impl App {
    pub(crate) fn select_game(&mut self, key: Option<String>) {
        if self.lib.selected != key {
            self.views.details_anim_at = if key.is_some() && theme::effects() {
                Some(Instant::now())
            } else {
                None
            };
            self.lib.selected = key;
        }
    }

    pub(crate) fn details_anim(&mut self, ctx: &egui::Context) -> (f32, i8) {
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

    pub(crate) fn set_settings_tab(&mut self, next: settings::Tab, focus: bool) {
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

    pub(crate) fn open_view(&mut self, v: View, focus: bool) {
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
    pub(crate) fn unified_top_bar(&mut self, ui: &mut egui::Ui) {
        self.nav.shell_bar_ids.clear();
        let full = ui.max_rect();
        #[cfg(windows)]
        {
            self.window.titlebar_drag_rect = None;
        }
        shell_chrome::top_bar_backdrop(ui, full, 255);
        let mut acts = TopBarActions::default();
        egui::Frame::new()
            .inner_margin(Margin::symmetric(16, 0))
            .show(ui, |ui| {
                ui.set_min_height(shell_chrome::TOP_BAR_H);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    self.top_bar_tabs(ui);
                    if self.sessions.sessions.is_empty() {
                        self.sessions.confirm_close = None;
                    }
                    self.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize] = None;
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if self.window.custom_chrome && !self.shell.embedded_live_session {
                            self.top_bar_window_controls(ui);
                            ui.add_space(6.0);
                        }
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if !self.sessions.sessions.is_empty() || !self.sessions.pending.is_empty() {
                            self.top_bar_session_controls(ui, &mut acts);
                        } else {
                            self.top_bar_idle_pills(ui);
                        }
                        if self.window.custom_chrome && !self.shell.embedded_live_session {
                            self.top_bar_drag_region(ui, full);
                        }
                    });
                });
            });
        if acts.invite {
            self.invite_everyone();
        }
        if acts.close_all {
            self.close_all();
        }
        if let Some(k) = acts.start_now {
            self.start_pending_now(&k);
        }
        if let Some(k) = acts.cancel_pending {
            self.cancel_pending(&k);
        }
    }

    fn top_bar_tabs(&mut self, ui: &mut egui::Ui) {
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
    }

    fn top_bar_window_controls(&self, ui: &mut egui::Ui) {
        if let Some(act) = shell_chrome::window_controls(ui, self.window.maximized) {
            match act {
                shell_chrome::WindowChromeAction::Minimize => ui
                    .ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Minimized(true)),
                shell_chrome::WindowChromeAction::ToggleMaximize => ui
                    .ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Maximized(!self.window.maximized)),
                shell_chrome::WindowChromeAction::Close => {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close)
                }
            }
        }
    }

    fn top_bar_session_controls(&mut self, ui: &mut egui::Ui, acts: &mut TopBarActions) {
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
                    self.nav.danger_confirm_btns[DangerConfirm::CloseAll as usize] = Some(r.id);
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
                    let cancel =
                        widgets::button(ui, None, t!("common.cancel"), widgets::Kind::Ghost);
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
                        acts.close_all = true;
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
                        self.sessions.confirm_close = Some(CloseConfirm {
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
                    acts.invite = true;
                }
            });
        }
        ui.push_id("top-bar-pending", |ui| {
            if let Some(pend) = self.sessions.pending.first() {
                let left = pend.at.saturating_duration_since(Instant::now()).as_secs() + 1;
                let r_cancel = widgets::icon_button(ui, Icon::Close, t!("common.cancel"));
                self.nav.shell_bar_ids.insert(r_cancel.id);
                if r_cancel.clicked() {
                    acts.cancel_pending = Some(pend.key.clone());
                }
                let r_start =
                    widgets::button(ui, None, t!("nav.start_now"), widgets::Kind::Primary);
                self.nav.shell_bar_ids.insert(r_start.id);
                if r_start.clicked() {
                    acts.start_now = Some(pend.key.clone());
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
    }

    fn top_bar_idle_pills(&mut self, ui: &mut egui::Ui) {
        ui.push_id("top-bar-idle-pills", |ui| {
            let pad_count = self.nav.pads.device_count();
            let summary = together::summary(&self.settings.prefs);
            let ver_text = crate::update::current_version_tag();
            let ver_w = shell_chrome::status_pill_width(ui, &ver_text, false);
            let pad_w = (pad_count > 0).then(|| shell_chrome::gamepad_pill_width(ui, pad_count));
            let room_w =
                (!summary.is_empty()).then(|| shell_chrome::status_pill_width(ui, &summary, true));
            let (show_ver, show_pad, show_room) = shell_chrome::fit_idle_top_bar_pills(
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
                let gp = shell_chrome::gamepad_pill(ui, pad_count, self.nav.pad_mode);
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
                    let dot = if !self.settings.prefs.room.is_empty() || self.settings.prefs.public
                    {
                        Some(if self.settings.prefs.internet {
                            theme::GOOD
                        } else {
                            theme::WARN
                        })
                    } else {
                        Some(ACCENT)
                    };
                    let pill_r = shell_chrome::status_pill(ui, &summary, dot, true);
                    self.nav.shell_bar_ids.insert(pill_r.id);
                    if pill_r.clicked() {
                        self.open_view(View::Together, false);
                    }
                });
            }
        });
    }

    fn top_bar_drag_region(&mut self, ui: &mut egui::Ui, full: Rect) {
        let mut drag_rect = ui.available_rect_before_wrap();
        drag_rect.min.y = full.min.y;
        drag_rect.max.y = full.max.y;
        if drag_rect.width() <= 4.0 {
            return;
        }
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
                ui.ctx()
                    .send_viewport_cmd(egui::ViewportCommand::Maximized(!self.window.maximized));
            } else if bar_resp.drag_started_by(egui::PointerButton::Primary) {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
        }
    }

    /// Returns the destructive confirmation kind if `focused` currently sits on an active
    /// hold-to-confirm danger button in standalone controller mode.
    pub(super) fn focused_danger_confirm(
        &self,
        focused: Option<egui::Id>,
    ) -> Option<DangerConfirm> {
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
    pub(crate) fn glyph_style(&self) -> pad::Style {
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
    pub(crate) fn bottom_bar(&mut self, ui: &mut egui::Ui) -> usize {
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
    pub(crate) fn snackbar(&mut self, ctx: &egui::Context, area: Rect) {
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

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2, pos2, vec2};

use super::{
    ShellAction, ShellSessionView, ShellTab, ShellUi, TAB_TRANSITION_SECS, TOAST_IN_SECS,
    TOAST_OUT_SECS,
};
use peerparty_input::pad::Style;
use peerparty_layout::{StudioAction, StudioInfo};
use peerparty_perf::PerfSnapshot;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Glyph;
use peerparty_ui_kit::shell_chrome::{self, BOTTOM_BAR_H, TOP_BAR_H};
use peerparty_ui_kit::theme::{self, ACCENT_HI, BG, GOOD, SURFACE, WARN};
use peerparty_ui_kit::widgets;

pub(super) struct TopBarArgs<'a> {
    pub screen: Vec2,
    pub ease: f32,
    pub view: &'a ShellSessionView,
    pub perf: &'a PerfSnapshot,
    pub avg_fps: f32,
    pub pad_style: Style,
    pub pad_connected: bool,
}

pub(super) struct TabBodyArgs<'a> {
    pub screen: Vec2,
    pub stage_rect: Rect,
    pub ease: f32,
    pub studio_info: &'a StudioInfo,
    pub view: &'a ShellSessionView,
    pub perf: &'a PerfSnapshot,
    pub avg_fps: f32,
    pub pad_style: Style,
    pub cursor: Pos2,
    pub pointer_down: bool,
    pub pressed_now: bool,
    pub released_now: bool,
    pub alt_down: bool,
}

struct SidePanelArgs {
    area_id: egui::Id,
    tab: ShellTab,
    screen: Vec2,
    ease: f32,
    panel_alpha: f32,
    tab_slide_x: f32,
    panel_w: f32,
    fill_alpha: u8,
    inner_margin: egui::Margin,
}

impl ShellUi {
    pub(super) fn draw_top_bar(
        &mut self,
        ui: &mut egui::Ui,
        args: TopBarArgs<'_>,
        ask_close_shell: &mut bool,
    ) {
        let TopBarArgs {
            screen,
            ease,
            view,
            perf,
            avg_fps,
            pad_style,
            pad_connected,
        } = args;
        let lib_count = self.with_desktop_ref(|d| d.library_count()).unwrap_or(0);

        let top_y = (ease - 1.0) * TOP_BAR_H;
        egui::Area::new(egui::Id::unique("shell-top-bar"))
            .order(egui::Order::Foreground)
            .fade_in(false)
            .interactable(self.is_opening())
            .fixed_pos(pos2(0.0, top_y))
            .show(ui.ctx(), |ui| {
                ui.multiply_opacity(ease);
                ui.set_min_size(vec2(screen.x, TOP_BAR_H));
                ui.set_max_size(vec2(screen.x, TOP_BAR_H));
                let full = Rect::from_min_size(pos2(0.0, top_y), vec2(screen.x, TOP_BAR_H));
                shell_chrome::top_bar_backdrop(ui, full, 248);
                egui::Frame::new()
                    .inner_margin(egui::Margin::symmetric(16, 0))
                    .show(ui, |ui| {
                        peerparty_ui_kit::nav::scope(ui, "shell-top-bar", |ui| {
                            ui.set_min_height(TOP_BAR_H);
                            ui.horizontal_centered(|ui| {
                                ui.spacing_mut().item_spacing.x = 6.0;
                                shell_chrome::brand_header(ui, "PeerParty", true);
                                ui.add_space(10.0);

                                let show_tab_bumpers = self.input.last_nav_was_pad
                                    && (pad_connected || self.on_steamos)
                                    && !(self.tab == ShellTab::Layout
                                        && self.studio.is_pad_adjusting());
                                if show_tab_bumpers {
                                    let gw = peerparty_ui_kit::icons::glyph_width(Glyph::Lb);
                                    let (gr, _) = ui
                                        .allocate_exact_size(vec2(gw, 20.0), egui::Sense::hover());
                                    peerparty_ui_kit::icons::glyph_alpha(
                                        ui.painter(),
                                        gr.center(),
                                        Glyph::Lb,
                                        pad_style,
                                        0.85,
                                    );
                                }
                                let mut tab_strip =
                                    shell_chrome::TabStrip::begin(ui, "shell-top-tabs");
                                let tabs = self.tabs();
                                let first_session_tab = tabs.iter().find(|t| t.is_session_only());
                                for &tab in tabs {
                                    if first_session_tab == Some(&tab) {
                                        shell_chrome::top_bar_divider(ui);
                                    }
                                    let active = self.tab == tab;
                                    let (badge, warn_badge): (
                                        Option<std::borrow::Cow<'static, str>>,
                                        bool,
                                    ) = match tab {
                                        ShellTab::Players if !view.session.invites.is_empty() => (
                                            Some(std::borrow::Cow::Owned(
                                                view.session.invites.len().to_string(),
                                            )),
                                            false,
                                        ),
                                        ShellTab::Players if view.has_alerts() => {
                                            (Some(std::borrow::Cow::Borrowed("!")), true)
                                        }
                                        ShellTab::Performance if !perf.issues.is_empty() => (
                                            Some(std::borrow::Cow::Owned(
                                                perf.issues.len().to_string(),
                                            )),
                                            true,
                                        ),
                                        ShellTab::Library if lib_count > 0 => (
                                            Some(std::borrow::Cow::Owned(lib_count.to_string())),
                                            false,
                                        ),
                                        _ => (None, false),
                                    };
                                    if shell_chrome::tab_pill_in_strip(
                                        ui,
                                        &mut tab_strip,
                                        Some(tab.icon()),
                                        tab.label(),
                                        badge.as_deref(),
                                        warn_badge,
                                        active,
                                    )
                                    .clicked()
                                    {
                                        self.switch_tab(tab, false);
                                    }
                                }
                                tab_strip.finish(ui);
                                if show_tab_bumpers {
                                    let gw = peerparty_ui_kit::icons::glyph_width(Glyph::Rb);
                                    let (gr, _) = ui
                                        .allocate_exact_size(vec2(gw, 20.0), egui::Sense::hover());
                                    peerparty_ui_kit::icons::glyph_alpha(
                                        ui.painter(),
                                        gr.center(),
                                        Glyph::Rb,
                                        pad_style,
                                        0.85,
                                    );
                                }

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.spacing_mut().item_spacing.x = 8.0;
                                        if view.session.closing {
                                            shell_chrome::status_pill(
                                                ui,
                                                t!("shell.closing_session"),
                                                Some(WARN),
                                                false,
                                            );
                                        } else if shell_chrome::resume_button(
                                            ui,
                                            t!("shell.resume"),
                                        )
                                        .clicked()
                                        {
                                            *ask_close_shell = true;
                                        }
                                        let room_text = view
                                            .session
                                            .room_code
                                            .as_deref()
                                            .map(|code| t!("shell.room_pill", code = code));
                                        let room_w = room_text.as_deref().map(|txt| {
                                            shell_chrome::status_pill_width(ui, txt, true)
                                        });
                                        let gap = ui.spacing().item_spacing.x;
                                        let room_fits =
                                            room_w.is_some_and(|w| ui.available_width() >= w);
                                        let room_reserve = if room_fits {
                                            room_w.map_or(0.0, |w| w + gap)
                                        } else {
                                            0.0
                                        };
                                        let status_avail =
                                            (ui.available_width() - room_reserve).max(0.0);
                                        let perf_dot =
                                            if !perf.issues.is_empty() { WARN } else { GOOD };
                                        if let Some(status) = shell_chrome::fit_session_status(
                                            ui,
                                            &view.session.game_name,
                                            view.session.player_count,
                                            avg_fps,
                                            status_avail,
                                        ) && shell_chrome::status_pill(
                                            ui,
                                            &status,
                                            Some(perf_dot),
                                            true,
                                        )
                                        .clicked()
                                        {
                                            self.switch_tab(ShellTab::Performance, false);
                                        }
                                        if room_fits
                                            && let (Some(code), Some(txt), Some(rw)) = (
                                                &view.session.room_code,
                                                room_text.as_deref(),
                                                room_w,
                                            )
                                            && ui.available_width() >= rw
                                            && shell_chrome::status_pill(
                                                ui,
                                                txt,
                                                Some(ACCENT_HI),
                                                true,
                                            )
                                            .on_hover_text(t!("shell.copy_room_tip"))
                                            .clicked()
                                        {
                                            ui.ctx().copy_text(code.clone());
                                            self.show_toast(
                                                t!("shell.room_copied", code = code),
                                                GOOD,
                                            );
                                        }
                                    },
                                );
                            });
                        });
                    });
            });
    }

    pub(super) fn draw_tab_body(
        &mut self,
        ui: &mut egui::Ui,
        args: TabBodyArgs<'_>,
        studio_actions: &mut Vec<StudioAction>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let TabBodyArgs {
            screen,
            stage_rect,
            ease,
            studio_info,
            view,
            perf,
            avg_fps,
            pad_style,
            cursor,
            pointer_down,
            pressed_now,
            released_now,
            alt_down,
        } = args;
        let tab_t = if self.feedback.animations {
            self.tab_anim_at.map_or(1.0, |t| {
                (t.elapsed().as_secs_f32() / TAB_TRANSITION_SECS).clamp(0.0, 1.0)
            })
        } else {
            1.0
        };
        let tab_ease = 1.0 - (1.0 - tab_t).powi(3);
        let panel_alpha = ease * tab_ease;
        let tab_slide_x = if self.feedback.animations {
            self.tab_slide_dir * 14.0 * (1.0 - tab_ease)
        } else {
            0.0
        };

        match self.tab {
            ShellTab::Layout => {
                self.studio.draw_embedded(
                    ui,
                    peerparty_layout::EmbeddedDrawArgs {
                        screen,
                        stage_rect,
                        toolbar_y: TOP_BAR_H + 10.0,
                        info: studio_info,
                        cursor,
                        pointer_down,
                        pressed_now,
                        released_now,
                        alt_down,
                    },
                    studio_actions,
                );
            }
            ShellTab::Library => {
                let rect = Rect::from_min_max(
                    pos2(16.0, TOP_BAR_H + 10.0),
                    pos2(screen.x - 16.0, screen.y - BOTTOM_BAR_H - 8.0),
                );
                let mut confirm_close = self.confirm_close.is_some();
                let mut outcome = crate::types::LibraryPanelOutcome::default();
                egui::Area::new(egui::Id::unique("shell-library-embedded"))
                    .order(egui::Order::Middle)
                    .fade_in(false)
                    .interactable(self.is_opening())
                    .fixed_pos(rect.min)
                    .show(ui.ctx(), |ui| {
                        ui.multiply_opacity(panel_alpha);
                        ui.set_min_size(rect.size());
                        ui.set_max_size(rect.size());
                        egui::Frame::new()
                            .fill(Color32::from_rgba_unmultiplied(BG.r(), BG.g(), BG.b(), 242))
                            .stroke(Stroke::new(1.0, theme::line()))
                            .corner_radius(CornerRadius::same(12))
                            .inner_margin(egui::Margin::same(14))
                            .show(ui, |ui| {
                                outcome = self.ensure_desktop_with(|d| {
                                    d.draw_library_embedded(
                                        ui,
                                        crate::desktop::EmbeddedLibraryArgs {
                                            live_game_name: &view.session.game_name,
                                            live_players: view.session.player_count,
                                            live_fps: avg_fps,
                                            confirm_close: &mut confirm_close,
                                            live_pads: &view.input.pad_devices,
                                            live_kbm: &view.input.kbm_devices,
                                        },
                                    )
                                });
                            });
                    });
                if self.is_opening() {
                    self.apply_library_outcome(confirm_close, outcome, ask_close_shell, actions);
                }
            }
            ShellTab::Players => {
                let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
                let updated_prefs = self
                    .draw_floating_side_panel(
                        ui,
                        SidePanelArgs {
                            area_id: egui::Id::unique("shell-players-panel"),
                            tab: ShellTab::Players,
                            screen,
                            ease,
                            panel_alpha,
                            tab_slide_x,
                            panel_w,
                            fill_alpha: 248,
                            inner_margin: egui::Margin::same(16),
                        },
                        |this, ui| {
                            let mut prefs = None;
                            peerparty_ui_kit::widgets::vscroll()
                                .id_salt("shell-players-scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    Self::apply_pad_scroll(this.input.pad_scroll_y, ui);
                                    prefs = peerparty_ui_kit::nav::scope_trapped(
                                        ui,
                                        ("shell-panel", ShellTab::Players as u8),
                                        |ui| {
                                            this.draw_players_panel(
                                                ui,
                                                view,
                                                pad_style,
                                                actions,
                                                ask_close_shell,
                                            )
                                        },
                                    );
                                });
                            prefs
                        },
                    )
                    .flatten();
                if self.is_opening()
                    && let Some((before, after)) = updated_prefs
                {
                    self.feedback.animations = after.ui.effects;
                    self.feedback.haptics = after.ui.haptics;
                    actions.push(ShellAction::SyncPrefs(before, after));
                }
            }
            ShellTab::Settings => {
                let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
                let updated_prefs = self
                    .draw_floating_side_panel(
                        ui,
                        SidePanelArgs {
                            area_id: egui::Id::unique((
                                "shell-embedded-panel",
                                ShellTab::Settings as u8,
                            )),
                            tab: ShellTab::Settings,
                            screen,
                            ease,
                            panel_alpha,
                            tab_slide_x,
                            panel_w,
                            fill_alpha: 248,
                            inner_margin: egui::Margin::symmetric(16, 10),
                        },
                        |this, ui| {
                            peerparty_ui_kit::nav::scope_trapped(
                                ui,
                                ("shell-panel", ShellTab::Settings as u8),
                                |ui| this.ensure_desktop_with(|d| d.draw_settings_embedded(ui)),
                            )
                        },
                    )
                    .flatten();
                if self.is_opening()
                    && let Some((before, after)) = updated_prefs
                {
                    self.feedback.animations = after.ui.effects;
                    let enabled_haptics = !self.feedback.haptics && after.ui.haptics;
                    self.feedback.haptics = after.ui.haptics;
                    if enabled_haptics && self.input.last_nav_was_pad {
                        actions.push(ShellAction::Haptic(peerparty_input::pad::Haptic::Tick));
                    }
                    actions.push(ShellAction::SyncPrefs(before, after));
                }
            }
            _ => {
                let tab = self.tab;
                let panel_w = (screen.x * 0.36).clamp(350.0, 490.0);
                self.draw_floating_side_panel(
                    ui,
                    SidePanelArgs {
                        area_id: egui::Id::unique(("shell-side-panel", tab as u8)),
                        tab,
                        screen,
                        ease,
                        panel_alpha,
                        tab_slide_x,
                        panel_w,
                        fill_alpha: 246,
                        inner_margin: egui::Margin::same(16),
                    },
                    |this, ui| {
                        let mut scroll =
                            peerparty_ui_kit::widgets::vscroll().auto_shrink([false, false]);
                        if tab == ShellTab::Inputs {
                            // Disable drag-to-scroll on Inputs so dragging device cards vertically
                            // never fights the list scroll.
                            scroll = scroll.scroll_source(egui::scroll_area::ScrollSource {
                                drag: egui::scroll_area::DragScroll::Never,
                                ..egui::scroll_area::ScrollSource::ALL
                            });
                        }
                        scroll.show(ui, |ui| {
                            Self::apply_pad_scroll(this.input.pad_scroll_y, ui);
                            peerparty_ui_kit::nav::scope_trapped(
                                ui,
                                ("shell-panel", tab as u8),
                                |ui| match tab {
                                    ShellTab::Inputs => this.draw_inputs_panel(
                                        ui,
                                        view,
                                        cursor,
                                        pressed_now,
                                        actions,
                                    ),
                                    ShellTab::Performance => {
                                        this.draw_performance_panel(ui, view, perf, actions);
                                    }
                                    _ => {}
                                },
                            );
                        });
                    },
                );
            }
        }
    }

    fn apply_library_outcome(
        &mut self,
        confirm_close: bool,
        outcome: crate::types::LibraryPanelOutcome,
        ask_close_shell: &mut bool,
        actions: &mut Vec<ShellAction>,
    ) {
        if confirm_close {
            self.confirm_close.get_or_insert(super::CloseConfirm {
                focus: false,
                btn_id: None,
            });
        } else {
            self.confirm_close = None;
        }
        if outcome.resume {
            *ask_close_shell = true;
        }
        if outcome.close_session {
            actions.push(ShellAction::CloseSession);
        }
        if let Some(req) = outcome.switch_game {
            actions.push(ShellAction::SwitchGame(req));
        }
    }

    fn apply_pad_scroll(pad_scroll_y: f32, ui: &mut egui::Ui) {
        if pad_scroll_y.abs() > 1.0 {
            let dy = pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
            ui.scroll_with_delta_animation(vec2(0.0, dy), egui::style::ScrollAnimation::none());
        }
    }

    fn draw_floating_side_panel<R>(
        &mut self,
        ui: &egui::Ui,
        args: SidePanelArgs,
        body: impl FnOnce(&mut Self, &mut egui::Ui) -> R,
    ) -> Option<R> {
        let SidePanelArgs {
            area_id,
            tab,
            screen,
            ease,
            panel_alpha,
            tab_slide_x,
            panel_w,
            fill_alpha,
            inner_margin,
        } = args;
        let pad = (screen.x * 0.022).clamp(16.0, 32.0);
        let slide_x = if self.feedback.animations {
            28.0 * (1.0 - ease) + tab_slide_x
        } else {
            0.0
        };
        let panel_rect = Rect::from_min_max(
            pos2(screen.x - panel_w - pad + slide_x, TOP_BAR_H + 16.0),
            pos2(screen.x - pad + slide_x, screen.y - BOTTOM_BAR_H - 14.0),
        );
        let mut out = None;
        egui::Area::new(area_id)
            .order(egui::Order::Middle)
            .fade_in(false)
            .interactable(self.is_opening())
            .fixed_pos(panel_rect.min)
            .show(ui.ctx(), |ui| {
                ui.multiply_opacity(panel_alpha);
                ui.set_min_size(panel_rect.size());
                ui.set_max_size(panel_rect.size());
                let p = ui.painter();
                peerparty_ui_kit::fx::shadow(p, panel_rect, 14.0, 24, 8, 110);
                egui::Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(
                        SURFACE.r(),
                        SURFACE.g(),
                        SURFACE.b(),
                        fill_alpha,
                    ))
                    .stroke(Stroke::new(1.0, theme::line_strong()))
                    .corner_radius(CornerRadius::same(14))
                    .inner_margin(inner_margin)
                    .show(ui, |ui| {
                        peerparty_ui_kit::fx::paint_top_hairline(
                            ui.painter(),
                            panel_rect,
                            14.0,
                            26,
                        );
                        out = Some(body(self, ui));
                    });
            });
        peerparty_ui_kit::nav::bridge_down(ui.ctx(), "shell-top-bar", ("shell-panel", tab as u8));
        out
    }

    pub(super) fn draw_bottom_hint_bar(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        ease: f32,
        view: &ShellSessionView,
        pad_style: Style,
        pad_connected: bool,
    ) {
        let bot_y = screen.y - BOTTOM_BAR_H * ease;
        let nav_active = widgets::nav_mode(ui.ctx());
        let pad_hints = self.input.last_nav_was_pad && (pad_connected || self.on_steamos);
        let spark_focused = self.perf_tab.sparkline_focused;
        let on_close_confirm = self.tab == ShellTab::Players
            && self
                .confirm_close
                .as_ref()
                .and_then(|c| c.btn_id)
                .is_some_and(|id| ui.ctx().memory(|m| m.focused()) == Some(id));
        egui::Area::new(egui::Id::unique("shell-bottom-bar"))
            .order(egui::Order::Foreground)
            .fade_in(false)
            .interactable(false)
            .fixed_pos(pos2(0.0, bot_y))
            .show(ui.ctx(), |ui| {
                ui.multiply_opacity(ease);
                ui.set_min_size(vec2(screen.x, BOTTOM_BAR_H));
                ui.set_max_size(vec2(screen.x, BOTTOM_BAR_H));
                let mut buf = [(None, "", ""); 4];
                let hints: &[(Option<Glyph>, &str, &str)] = if pad_hints && nav_active {
                    match self.tab {
                        ShellTab::Layout if self.studio.is_pad_toolbar() => &[
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::East), "", t!("hint.back")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                        ],
                        ShellTab::Layout if self.studio.is_pad_adjusting() => {
                            let mut n = 0;
                            if let Some(slot) = buf.get_mut(n) {
                                *slot = (Some(Glyph::Dpad), "", t!("studio.pad_resize"));
                                n += 1;
                            }
                            if let Some(slot) = buf.get_mut(n) {
                                *slot = (Some(Glyph::RStick), "", t!("studio.pad_move"));
                                n += 1;
                            }
                            if view.chrome.monitor_count > 1
                                && let Some(slot) = buf.get_mut(n)
                            {
                                *slot = (Some(Glyph::Lb), "", t!("shell.hint_monitor"));
                                n += 1;
                            }
                            if let Some(slot) = buf.get_mut(n) {
                                *slot = (Some(Glyph::South), "", t!("studio.pad_back"));
                                n += 1;
                            }
                            buf.get(..n).unwrap_or(&[])
                        }
                        ShellTab::Layout => {
                            let mut n = 0;
                            if let Some(slot) = buf.get_mut(n) {
                                *slot = (Some(Glyph::Dpad), "", t!("studio.pad_select"));
                                n += 1;
                            }
                            if let Some(slot) = buf.get_mut(n) {
                                *slot = (Some(Glyph::Lb), "", t!("shell.hint_switch_tab"));
                                n += 1;
                            }
                            if view.chrome.monitor_count > 1
                                && let Some(slot) = buf.get_mut(n)
                            {
                                *slot = (Some(Glyph::Back), "", t!("shell.hint_monitor"));
                                n += 1;
                            }
                            if let Some(slot) = buf.get_mut(n) {
                                *slot = (Some(Glyph::East), "", t!("shell.hint_resume"));
                                n += 1;
                            }
                            buf.get(..n).unwrap_or(&[])
                        }
                        ShellTab::Library => &[
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_return")),
                            (Some(Glyph::Back), "", t!("shell.hint_search")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        ShellTab::Performance if self.perf_tab.notices.is_some() => &[
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::East), "", t!("perf.tune_hide")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        ShellTab::Performance if spark_focused => &[
                            (Some(Glyph::Dpad), "", t!("shell.hint_scrub")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        ShellTab::Inputs if self.inputs_tab.pad_target_pane.is_some() => &[
                            (Some(Glyph::Dpad), "", t!("shell.hint_choose_screen")),
                            (Some(Glyph::South), "", t!("shell.hint_assign")),
                            (Some(Glyph::East), "", t!("common.cancel")),
                        ],
                        ShellTab::Inputs => &[
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("shell.hint_pick_assign")),
                            (Some(Glyph::West), "", t!("shell.hint_unassign")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        _ if on_close_confirm => &[
                            (Some(Glyph::South), "", t!("hint.hold_confirm")),
                            (Some(Glyph::East), "", t!("common.cancel")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                        ],
                        _ => &[
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                    }
                } else if nav_active {
                    match self.tab {
                        ShellTab::Layout => &[
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "R", t!("shell.hint_rotate")),
                            (None, "M", t!("shell.hint_monitor")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Library => &[
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+F", t!("shell.hint_search")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_return")),
                        ],
                        ShellTab::Performance if self.perf_tab.notices.is_some() => &[
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("perf.tune_hide")),
                        ],
                        ShellTab::Performance if spark_focused => &[
                            (None, "←→", t!("shell.hint_scrub")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Inputs if self.inputs_tab.selected_device.is_some() => &[
                            (None, "←→", t!("shell.hint_choose_screen")),
                            (None, "Enter", t!("shell.hint_assign")),
                            (None, "Esc", t!("common.cancel")),
                        ],
                        ShellTab::Inputs => &[
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("shell.hint_pick_assign")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        _ => &[
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                    }
                } else {
                    match self.tab {
                        ShellTab::Layout => &[
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "R", t!("shell.hint_rotate")),
                            (None, "M", t!("shell.hint_monitor")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Library => &[
                            (None, "Ctrl+F", t!("shell.hint_search")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, t!("shell.key_click"), t!("shell.hint_inspect")),
                            (None, "Esc", t!("shell.hint_return")),
                        ],
                        ShellTab::Inputs => &[
                            (None, t!("shell.key_drag"), t!("shell.hint_drag_assign")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        _ => &[
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Shift+Tab", t!("shell.hint_resume")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                    }
                };
                let right = format!("PeerParty {}", self.backend.version_tag());
                shell_chrome::bottom_hint_bar(ui, hints, pad_style, &right);
            });
    }

    pub(super) fn draw_toast(&mut self, ctx: &egui::Context, screen: Vec2, shell_ease: f32) {
        self.next_wakeup = None;
        let Some(toast) = &self.toast else { return };
        let age = toast.at.elapsed().as_secs_f32();
        let fade = if let Some(dur) = toast.duration {
            let show = dur.as_secs_f32();
            if age >= show {
                self.toast = None;
                return;
            }
            let f = if self.feedback.animations {
                let in_f = (age / TOAST_IN_SECS).clamp(0.0, 1.0);
                let out_f = ((show - age) / TOAST_OUT_SECS).clamp(0.0, 1.0);
                let raw = in_f.min(out_f);
                (1.0 - (1.0 - raw).powi(3)) * shell_ease
            } else {
                shell_ease
            };
            let wakeup_wait = if self.feedback.animations {
                let fade_out_at = show - TOAST_OUT_SECS;
                (age >= TOAST_IN_SECS && age < fade_out_at)
                    .then(|| Duration::from_secs_f32((fade_out_at - age).max(0.01)))
            } else {
                Some(Duration::from_secs_f32((show - age).max(0.01)))
            };
            if let Some(wait) = wakeup_wait {
                ctx.request_repaint_after(wait);
                self.next_wakeup = Some(Instant::now() + wait);
            }
            f
        } else if self.feedback.animations {
            let in_f = (age / TOAST_IN_SECS).clamp(0.0, 1.0);
            (1.0 - (1.0 - in_f).powi(3)) * shell_ease
        } else {
            shell_ease
        };
        let y_off = if self.feedback.animations {
            (1.0 - fade) * 8.0
        } else {
            0.0
        };
        let (_rect, dismissed) = shell_chrome::draw_toast_pill(
            ctx,
            Rect::from_min_size(Pos2::ZERO, screen),
            BOTTOM_BAR_H + 28.0,
            y_off,
            shell_chrome::ToastSpec {
                text: &toast.text,
                color: toast.color,
                icon: toast.icon,
                fade,
                dismissible: toast.dismissible,
                font_size: 12.0,
                strong_font: true,
                layer_salt: "shell-toast",
            },
        );
        if dismissed {
            self.toast = None;
            self.cache.dirty = true;
        }
    }
}

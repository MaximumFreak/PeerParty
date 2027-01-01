//! Idle-mode top navigation bar, bottom hint bar, and snackbar rendering for [`ShellUi`].

use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, Margin, Rect, Sense, vec2};

use crate::app::ShellUi;
use crate::idle_types::{IdleBottomBarState, IdleTopBarOutput, IdleTopBarState};
use crate::types::{ShellTab, SnackTone};
use peerparty_rt::t;
use peerparty_ui_kit::icons::{self, Glyph, Icon};
use peerparty_ui_kit::shell_chrome::{self, ToastSpec};
use peerparty_ui_kit::theme::{self, ACCENT, BAD, GOOD, TEXT2, WARN};
use peerparty_ui_kit::widgets;

impl<S> ShellUi<S> {
    /// Renders the unified Idle-mode 52 px top navigation bar using the exact same
    /// `shell_chrome` primitives and `TabStrip` as In-Session mode.
    pub fn draw_idle_top_bar(
        &mut self,
        ui: &mut egui::Ui,
        state: &IdleTopBarState,
    ) -> IdleTopBarOutput {
        let mut out = IdleTopBarOutput::default();
        let full = ui.max_rect();
        shell_chrome::top_bar_backdrop(ui, full, 255);
        egui::Frame::new()
            .inner_margin(Margin::symmetric(16, 0))
            .show(ui, |ui| {
                ui.set_min_height(shell_chrome::TOP_BAR_H);
                ui.horizontal_centered(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    shell_chrome::brand_header(ui, "PeerParty", false);
                    ui.add_space(10.0);
                    let mut tab_strip = shell_chrome::TabStrip::begin(ui, "shell-top-tabs");
                    for &tab in &ShellTab::IDLE {
                        let active = self.tab == tab;
                        let badge = match tab {
                            ShellTab::Library if state.library_count > 0 => {
                                Some(state.library_count.to_string())
                            }
                            _ => None,
                        };
                        let tab_r = shell_chrome::tab_pill_in_strip(
                            ui,
                            &mut tab_strip,
                            Some(tab.icon()),
                            tab.label(),
                            badge.as_deref(),
                            false,
                            active,
                        );
                        out.bar_ids.push(tab_r.id);
                        if tab_r.clicked() {
                            out.switched_tab = Some(tab);
                        }
                    }
                    tab_strip.finish(ui);
                    if state.pad_mode {
                        let gw = icons::glyph_width(Glyph::North);
                        let (gr, _) = ui.allocate_exact_size(vec2(gw + 4.0, 20.0), Sense::hover());
                        icons::glyph_alpha(
                            ui.painter(),
                            gr.center(),
                            Glyph::North,
                            state.pad_style,
                            0.85,
                        );
                    }

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if state.custom_chrome && !state.embedded_live_session {
                            out.window_action = shell_chrome::window_controls(ui, state.maximized);
                            ui.add_space(6.0);
                        }
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if state.running_sessions > 0 || state.pending_launch.is_some() {
                            Self::draw_idle_running_controls(ui, state, &mut out);
                        } else {
                            Self::draw_idle_status_pills(ui, state, &mut out);
                        }
                        if state.custom_chrome && !state.embedded_live_session {
                            let mut drag_rect = ui.available_rect_before_wrap();
                            drag_rect.min.y = full.min.y;
                            drag_rect.max.y = full.max.y;
                            if drag_rect.width() > 4.0 {
                                out.drag_rect = Some(drag_rect);
                            }
                        }
                    });
                });
            });
        out
    }

    fn draw_idle_running_controls(
        ui: &mut egui::Ui,
        state: &IdleTopBarState,
        out: &mut IdleTopBarOutput,
    ) {
        if state.running_sessions > 0 {
            ui.push_id("top-bar-close-all", |ui| {
                if state.confirm_close {
                    let r = widgets::button(
                        ui,
                        Some(Icon::Close),
                        t!("nav.close_all_confirm"),
                        widgets::Kind::Danger,
                    );
                    out.bar_ids.push(r.id);
                    out.close_confirm_btn_id = Some(r.id);
                    if state.pad_mode && widgets::is_focused(&r) {
                        widgets::paint_hold_confirm_overlay(
                            ui,
                            r.rect,
                            8.0,
                            state.close_hold_progress,
                            state.pad_style,
                        );
                    }
                    let clicked_close = r.clicked();
                    let cancel =
                        widgets::button(ui, None, t!("common.cancel"), widgets::Kind::Ghost);
                    out.bar_ids.push(cancel.id);
                    if state.focus_close_cancel {
                        cancel.request_focus();
                    }
                    if clicked_close {
                        out.close_all = true;
                        out.cancel_close_confirm = true;
                    } else if cancel.clicked() {
                        out.cancel_close_confirm = true;
                    }
                } else {
                    let r = widgets::button(
                        ui,
                        Some(Icon::Close),
                        t!("nav.close_all"),
                        widgets::Kind::Secondary,
                    );
                    out.bar_ids.push(r.id);
                    if r.clicked() {
                        out.arm_close_confirm = Some(widgets::nav_mode(ui.ctx()));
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
                out.bar_ids.push(inv_r.id);
                if inv_r.clicked() {
                    out.invite_everyone = true;
                }
            });
        }
        ui.push_id("top-bar-pending", |ui| {
            if let Some(pend) = &state.pending_launch {
                let r_cancel = widgets::icon_button(ui, Icon::Close, t!("common.cancel"));
                out.bar_ids.push(r_cancel.id);
                if r_cancel.clicked() {
                    out.cancel_pending = Some(pend.key.to_string());
                }
                let r_start =
                    widgets::button(ui, None, t!("nav.start_now"), widgets::Kind::Primary);
                out.bar_ids.push(r_start.id);
                if r_start.clicked() {
                    out.start_pending = Some(pend.key.to_string());
                }
                ui.label(
                    egui::RichText::new(t!(
                        "nav.instance_in",
                        game = pend.name,
                        player = pend.player,
                        n = pend.secs_left
                    ))
                    .size(12.0)
                    .color(TEXT2),
                );
            } else {
                shell_chrome::status_pill(
                    ui,
                    &t!("shell.n_running", n = state.running_sessions),
                    Some(GOOD),
                    false,
                );
            }
        });
    }

    fn draw_idle_status_pills(
        ui: &mut egui::Ui,
        state: &IdleTopBarState,
        out: &mut IdleTopBarOutput,
    ) {
        ui.push_id("top-bar-idle-pills", |ui| {
            let ver_pill = shell_chrome::prepare_status_pill(ui, state.version_tag, false);
            let pad_pill = (state.pad_count > 0)
                .then(|| shell_chrome::prepare_gamepad_pill(ui, state.pad_count, state.pad_mode));
            let room_pill = (!state.room_summary.is_empty())
                .then(|| shell_chrome::prepare_status_pill(ui, &state.room_summary, true));
            let (show_ver, show_pad, show_room) = shell_chrome::fit_idle_top_bar_pills(
                ui.available_width(),
                ver_pill.width(),
                pad_pill.as_ref().map(shell_chrome::PreparedPill::width),
                room_pill.as_ref().map(shell_chrome::PreparedPill::width),
                ui.spacing().item_spacing.x,
            );
            if show_ver {
                shell_chrome::status_pill_prepared(ui, ver_pill, None, false);
            }
            if show_pad && let Some(pp) = pad_pill {
                let gp = shell_chrome::gamepad_pill_prepared(ui, pp, state.pad_mode);
                if !state.pad_tooltip.is_empty() {
                    gp.on_hover_text(state.pad_tooltip.as_ref());
                }
            }
            if show_room && let Some(rp) = room_pill {
                ui.push_id("top-bar-room-pill", |ui| {
                    let pill_r = shell_chrome::status_pill_prepared(
                        ui,
                        rp,
                        state.room_dot.or(Some(ACCENT)),
                        true,
                    );
                    out.bar_ids.push(pill_r.id);
                    if pill_r.clicked() {
                        out.open_room = true;
                    }
                });
            }
        });
    }

    /// Renders the unified Idle-mode 34 px bottom hint bar.
    pub fn draw_idle_bottom_bar(&self, ui: &mut egui::Ui, state: &IdleBottomBarState) -> usize {
        let right = if self.tab == ShellTab::Library {
            if state.scanning {
                t!("library.scanning").to_string()
            } else {
                t!("library.count", n = state.visible_count)
            }
        } else {
            format!("PeerParty {}", state.version_tag)
        };
        if state.pad_mode {
            let next_idx = (ShellTab::IDLE
                .iter()
                .position(|&t| t == self.tab)
                .unwrap_or(0)
                + 1)
                % ShellTab::IDLE.len();
            let next = ShellTab::IDLE
                .get(next_idx)
                .copied()
                .unwrap_or(ShellTab::Library)
                .label();
            let mut hints: [(Option<Glyph>, &str, &str); 8] = [(None, "", ""); 8];
            let mut len = 0usize;
            let mut push = |g, k, l| {
                if let Some(slot) = hints.get_mut(len) {
                    *slot = (g, k, l);
                    len += 1;
                }
            };
            if state.modals.update_modal_open {
                if !state.modals.update_restarting {
                    push(Some(Glyph::South), "", t!("hint.select"));
                    push(Some(Glyph::East), "", t!("hint.back"));
                }
            } else if state.modals.input_stage_open {
                push(Some(Glyph::South), "", t!("hint.select"));
                push(Some(Glyph::East), "", t!("hint.back"));
                push(Some(Glyph::RStick), "", t!("hint.scroll"));
            } else if state.focus.typing {
                if state.focus.can_open_osk {
                    push(Some(Glyph::South), "", t!("hint.select"));
                }
                push(Some(Glyph::East), "", t!("hint.back"));
            } else if state.focus.in_grid {
                push(Some(Glyph::South), "", t!("hint.play"));
                if state.focus.has_selected_game {
                    push(Some(Glyph::West), "", t!("hint.options"));
                }
                if state.focus.search_non_empty {
                    push(Some(Glyph::East), "", t!("common.clear"));
                }
                push(Some(Glyph::North), "", next);
                push(Some(Glyph::Lb), "", t!("hint.filter"));
                push(Some(Glyph::Back), "", t!("shell.hint_search"));
                if state.show_page_hint {
                    push(Some(Glyph::Rt), "", t!("hint.page"));
                }
                push(Some(Glyph::RStick), "", t!("hint.scroll"));
            } else {
                push(
                    Some(Glyph::South),
                    "",
                    if state.focus.on_danger_confirm {
                        t!("hint.hold_confirm")
                    } else {
                        t!("hint.select")
                    },
                );
                push(Some(Glyph::East), "", t!("hint.back"));
                if state.can_start_play {
                    push(Some(Glyph::Start), "", t!("hint.play"));
                }
                if !state.modals.welcome_open {
                    push(Some(Glyph::North), "", next);
                }
                if self.tab == ShellTab::Settings {
                    push(Some(Glyph::Lb), "", t!("hint.section"));
                }
                if !state.modals.welcome_open {
                    push(Some(Glyph::RStick), "", t!("hint.scroll"));
                }
            }
            shell_chrome::bottom_hint_bar(
                ui,
                hints.get(..len).unwrap_or(&[]),
                state.pad_style,
                &right,
            )
        } else {
            let mut hints: [(Option<Glyph>, &str, &str); 8] = [(None, "", ""); 8];
            let mut len = 0usize;
            let mut push = |g, k, l| {
                if let Some(slot) = hints.get_mut(len) {
                    *slot = (g, k, l);
                    len += 1;
                }
            };
            match self.tab {
                ShellTab::Library => {
                    push(None, "Ctrl+F", t!("shell.hint_search"));
                    push(None, "Ctrl+Tab", t!("shell.hint_switch_tab"));
                    if state.focus.has_selected_game {
                        if ui.ctx().memory(|m| m.focused()).is_none() {
                            push(None, "Enter", t!("hint.play"));
                        }
                        push(None, "Esc", t!("shell.win_close"));
                    }
                }
                _ => {
                    push(None, "Ctrl+Tab", t!("shell.hint_switch_tab"));
                    push(None, "Esc", t!("hint.back"));
                }
            }
            shell_chrome::bottom_hint_bar(
                ui,
                hints.get(..len).unwrap_or(&[]),
                state.pad_style,
                &right,
            )
        }
    }

    /// Renders a unified snackbar/toast inside `area` (used by Idle mode).
    /// Returns `Some((rect, dismissed))` when a toast was painted.
    pub fn draw_snack_pill(
        ctx: &egui::Context,
        area: Rect,
        text: &str,
        tone: SnackTone,
        at: Instant,
        duration: Option<Duration>,
    ) -> Option<(Rect, bool)> {
        let age = at.elapsed().as_secs_f32();
        let left = duration.map_or(f32::MAX, |l| l.as_secs_f32() - age);
        if left <= 0.0 {
            return None;
        }
        let fade = (age / 0.18).min(1.0).min(left / 0.3).clamp(0.0, 1.0);
        if fade < 1.0 && theme::effects() {
            ctx.request_repaint();
        }
        let (color, icon, _) = snack_style(tone);
        let (rect, dismissed) = shell_chrome::draw_toast_pill(
            ctx,
            area,
            34.0,
            (1.0 - fade) * 10.0,
            ToastSpec {
                text,
                color,
                icon,
                fade,
                dismissible: tone.is_error(),
                font_size: 13.5,
                strong_font: false,
                layer_salt: "snack",
            },
        );
        Some((rect, dismissed))
    }
}

pub(crate) fn snack_style(tone: SnackTone) -> (Color32, Icon, Option<Duration>) {
    match tone {
        SnackTone::Ok => (GOOD, Icon::Check, Some(Duration::from_secs(5))),
        SnackTone::Error => (BAD, Icon::Warning, None),
        SnackTone::PadConnected => (GOOD, Icon::Gamepad, Some(Duration::from_secs(4))),
        SnackTone::PadDisconnected => (WARN, Icon::Gamepad, Some(Duration::from_secs(4))),
    }
}

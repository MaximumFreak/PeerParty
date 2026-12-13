use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};

use super::{
    AUTO_ZOOM_READY_HOLD_SECS, PaneVisualState, ShellAction, ShellSessionView, ShellTab, ShellUi,
    TAB_TRANSITION_SECS, TOAST_IN_SECS, TOAST_OUT_SECS, TOAST_SHOW_SECS, map_slot_to_stage,
};
use peerparty_launcher_input::pad::Style;
use peerparty_launcher_layout::{StudioAction, StudioInfo, slot_monitor};
use peerparty_launcher_perf::PerfSnapshot;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Glyph;
use peerparty_launcher_ui_kit::shell_chrome::{self, BOTTOM_BAR_H, TOP_BAR_H};
use peerparty_launcher_ui_kit::theme::{
    self, ACCENT, ACCENT_HI, BG, CARD_HI, GOOD, SURFACE, TEXT, TEXT2, TEXT3, WARN,
};
use peerparty_launcher_ui_kit::widgets;

impl<A: crate::embedded::EmbeddedApp> ShellUi<A> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_shell(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        stage_rect: Rect,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        pad_style: Style,
        pad_connected: bool,
        cursor: Pos2,
        pointer_down: bool,
        pressed_now: bool,
        released_now: bool,
        alt_down: bool,
        studio_actions: &mut Vec<StudioAction>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        self.perf_tab.sparkline_focused = false;
        let ease = 1.0 - (1.0 - self.stage_t.clamp(0.0, 1.0)).powi(3);
        let bg_a = if self.stage_t >= 0.99 {
            255
        } else {
            (255.0 * ease).round() as u8
        };
        let backdrop = Color32::from_rgba_unmultiplied(BG.r(), BG.g(), BG.b(), bg_a);

        // 1. Paint 4 ambient backdrop quads AROUND `stage_rect` so Layer 1 live game panes
        // inside `stage_rect` remain 100% crisp, un-dimmed, and native HDR/SDR.
        let clicked_mon_pill = self.draw_stage_backdrop(
            ui,
            screen,
            stage_rect,
            ease,
            backdrop,
            studio_info,
            view,
            perf,
            cursor,
            pressed_now,
            released_now,
            ask_close_shell,
        );

        // Wait until the zoom has progressed slightly before popping full chrome panels in.
        if ease < 0.25 {
            return;
        }

        // 2. Unified 52px Top Tab Bar (shared visual language with out-of-game via `shell_chrome`).
        let avg_fps = average_live_fps(perf);
        self.draw_top_bar(
            ui,
            screen,
            ease,
            view,
            perf,
            avg_fps,
            pad_style,
            pad_connected,
            ask_close_shell,
        );

        // 3. Tab body content with subtle 130ms tab-switch cross-fade & directional micro-slide.
        self.draw_tab_body(
            ui,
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
            studio_actions,
            actions,
            ask_close_shell,
        );

        // 3b. Dimmed Live View Panes & Fluid Drag-and-Drop Overlay for `ShellTab::Inputs`.
        if self.tab == ShellTab::Inputs
            && !view.closing
            && ease > 0.05
            && stage_rect.width() > 60.0
            && stage_rect.height() > 40.0
        {
            self.draw_inputs_stage_overlay(
                ui.ctx(),
                stage_rect,
                ease,
                studio_info,
                view,
                cursor,
                pointer_down,
                pressed_now,
                released_now,
                clicked_mon_pill,
                actions,
            );
        }

        // 4. Unified 34px Contextual Bottom Hint Bar.
        self.draw_bottom_hint_bar(ui, screen, ease, view, pad_style, pad_connected);

        // 5. Finalize spatial focus tracking (nearest-survivor recovery) & transient toast.
        peerparty_launcher_ui_kit::nav::end_frame(ui.ctx());
        self.draw_toast(ui.ctx(), screen, ease);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_stage_backdrop(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        stage_rect: Rect,
        ease: f32,
        backdrop: Color32,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        cursor: Pos2,
        pressed_now: bool,
        released_now: bool,
        ask_close_shell: &mut bool,
    ) -> bool {
        let mut clicked_mon_pill = false;
        let bg_painter = ui.ctx().layer_painter(egui::LayerId::background());
        if self.tab == ShellTab::Library {
            bg_painter.rect_filled(Rect::from_min_size(Pos2::ZERO, screen), 0.0, backdrop);
        } else {
            let sr = stage_rect;
            bg_painter.rect_filled(
                Rect::from_min_max(pos2(0.0, 0.0), pos2(screen.x, sr.top().max(0.0))),
                0.0,
                backdrop,
            );
            bg_painter.rect_filled(
                Rect::from_min_max(
                    pos2(0.0, sr.bottom().min(screen.y)),
                    pos2(screen.x, screen.y),
                ),
                0.0,
                backdrop,
            );
            bg_painter.rect_filled(
                Rect::from_min_max(pos2(0.0, sr.top()), pos2(sr.left().max(0.0), sr.bottom())),
                0.0,
                backdrop,
            );
            bg_painter.rect_filled(
                Rect::from_min_max(
                    pos2(sr.right().min(screen.x), sr.top()),
                    pos2(screen.x, sr.bottom()),
                ),
                0.0,
                backdrop,
            );

            // Crisp stage frame bezel + non-GPU pane placeholders + hover Resume pill + multi-monitor quick switcher.
            if ease > 0.05 {
                if view.closing {
                    let scrim = Color32::from_rgba_unmultiplied(
                        BG.r(),
                        BG.g(),
                        BG.b(),
                        (245.0 * ease).round() as u8,
                    );
                    bg_painter.rect_filled(sr, 0.0, scrim);
                } else if self.tab != ShellTab::Layout && sr.width() > 60.0 && sr.height() > 40.0 {
                    // While no pane on this monitor is live yet (e.g., launching handoff),
                    // fill the stage interior with `backdrop` (`theme::BG`) so the 2px gaps
                    // between placeholder cards match `draw_launching_shell` instead of
                    // flashing pure black from the D3D11 clear color.
                    let mon_count = view.monitor_count.max(1);
                    let active_mon = self.studio.active_monitor.min(mon_count - 1);
                    let any_live_on_mon = self.studio.slots.iter().enumerate().any(|(i, slot)| {
                        slot_monitor(slot, mon_count) == active_mon
                            && studio_info.zoomed.is_none_or(|z| z == i)
                            && view.players.get(i).is_some_and(|p| {
                                matches!(
                                    p.visual_state,
                                    PaneVisualState::GpuLive | PaneVisualState::FallbackLive
                                )
                            })
                    });
                    if !any_live_on_mon {
                        bg_painter.rect_filled(sr, 0.0, backdrop);
                    }
                    for (i, slot) in self.studio.slots.iter().enumerate() {
                        if slot_monitor(slot, mon_count) != active_mon {
                            continue;
                        }
                        if let Some(z) = studio_info.zoomed
                            && z != i
                        {
                            continue;
                        }
                        let visual = view
                            .players
                            .get(i)
                            .map_or(PaneVisualState::Waiting, |p| p.visual_state);
                        if visual == PaneVisualState::GpuLive {
                            continue;
                        }
                        let mapped = if studio_info.zoomed == Some(i) {
                            sr
                        } else {
                            map_slot_to_stage(slot, sr)
                        };
                        if mapped.width() < 24.0 || mapped.height() < 16.0 {
                            continue;
                        }
                        let card = mapped.shrink(2.0);
                        let fill = Color32::from_rgba_unmultiplied(
                            16,
                            20,
                            30,
                            (238.0 * ease).round() as u8,
                        );
                        bg_painter.rect_filled(card, 6.0, fill);
                        bg_painter.rect_stroke(
                            card,
                            6.0,
                            Stroke::new(1.0, theme::line().gamma_multiply(ease)),
                            StrokeKind::Inside,
                        );
                        let (lbl, col) = match visual {
                            PaneVisualState::GpuLive => continue,
                            PaneVisualState::Starting => {
                                (t!("shell.pane_starting", n = i + 1), TEXT2)
                            }
                            PaneVisualState::Waiting => {
                                (t!("shell.pane_waiting", n = i + 1), TEXT3)
                            }
                            PaneVisualState::FallbackLive => {
                                (t!("shell.pane_fallback", n = i + 1), GOOD)
                            }
                            PaneVisualState::Closed => (t!("shell.pane_closed", n = i + 1), TEXT3),
                        };
                        let max_w = (card.width() - 16.0).max(20.0);
                        let mut font_px = (card.height() * 0.065).clamp(10.0, 15.0);
                        let mut gal = bg_painter.layout_no_wrap(
                            lbl.clone(),
                            theme::strong(font_px),
                            col.gamma_multiply(ease),
                        );
                        if gal.size().x > max_w {
                            font_px = (font_px * (max_w / gal.size().x.max(1.0))).clamp(9.0, 15.0);
                            gal = bg_painter.layout(
                                lbl,
                                theme::strong(font_px),
                                col.gamma_multiply(ease),
                                max_w,
                            );
                        }
                        let clipped = bg_painter.with_clip_rect(card);
                        clipped.galley(
                            card.center() - gal.size() * 0.5,
                            gal,
                            col.gamma_multiply(ease),
                        );
                    }
                }
                let mut stage_focused = false;
                let mut stage_hovered = false;
                let mut stage_activated = false;
                if self.tab == ShellTab::Players
                    && !view.closing
                    && ease >= 0.25
                    && sr.width() > 60.0
                    && sr.height() > 40.0
                {
                    egui::Area::new(egui::Id::unique("shell-stage-enter"))
                        .order(egui::Order::Background)
                        .fade_in(false)
                        .interactable(self.is_opening())
                        .fixed_pos(sr.min)
                        .show(ui.ctx(), |ui| {
                            ui.set_min_size(sr.size());
                            ui.set_max_size(sr.size());
                            peerparty_launcher_ui_kit::nav::scope_trapped(
                                ui,
                                "shell-stage",
                                |ui| {
                                    let (_, resp) =
                                        ui.allocate_exact_size(sr.size(), egui::Sense::click());
                                    peerparty_launcher_ui_kit::nav::register(ui, &resp);
                                    if self.is_auto_zoom_pending() {
                                        take_panel_focus(&resp, &mut self.focus_panel, false);
                                    }
                                    stage_focused = widgets::is_focused(&resp);
                                    stage_hovered = resp.hovered();
                                    stage_activated = resp.clicked();
                                },
                            );
                        });
                    peerparty_launcher_ui_kit::nav::bridge_horizontal(
                        ui.ctx(),
                        "shell-stage",
                        ("shell-panel", ShellTab::Players as u8),
                    );
                }
                if stage_focused {
                    peerparty_launcher_ui_kit::fx::focus_ring(&bg_painter, sr, 9.0);
                } else {
                    let outer_glow = ACCENT.gamma_multiply(0.18 * ease);
                    let border_col = ACCENT.gamma_multiply(0.62 * ease);
                    bg_painter.rect_stroke(
                        sr.expand(4.0),
                        CornerRadius::same(13),
                        Stroke::new(3.0, outer_glow),
                        StrokeKind::Outside,
                    );
                    bg_painter.rect_stroke(
                        sr.expand(1.5),
                        CornerRadius::same(10),
                        Stroke::new(1.8, border_col),
                        StrokeKind::Outside,
                    );
                }
                let pointer_free = !ui.ctx().is_pointer_over_egui() || stage_hovered;
                let mut hovered_mon_pill = false;
                if !view.closing && self.tab != ShellTab::Layout && sr.width() > 180.0 {
                    if view.monitor_count > 1 {
                        // Paint monitor pills above the dimmed Inputs pane overlay so they stay
                        // legible and never get covered by the glass scrim.
                        let mon_painter =
                            if matches!(self.tab, ShellTab::Inputs | ShellTab::Performance) {
                                ui.ctx().layer_painter(egui::LayerId::new(
                                    egui::Order::Foreground,
                                    egui::Id::unique("shell-stage-mon-pills"),
                                ))
                            } else {
                                bg_painter.clone()
                            };
                        let mut mx = sr.left() + 10.0;
                        let my = sr.top() + 10.0;
                        let active_mon = self.studio.active_monitor.min(view.monitor_count - 1);
                        for m in 0..view.monitor_count {
                            let active_m = active_mon == m;
                            let lbl = format!("M{}", m + 1);
                            let gal = mon_painter.layout_no_wrap(
                                lbl,
                                theme::strong(11.0),
                                if active_m { Color32::WHITE } else { TEXT2 },
                            );
                            let mr =
                                Rect::from_min_size(pos2(mx, my), gal.size() + vec2(14.0, 8.0));
                            let hov_m = mr.contains(cursor)
                                && self.pointer.visible
                                && !egui::Popup::is_any_open(ui.ctx())
                                && pointer_free;
                            if hov_m {
                                hovered_mon_pill = true;
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            let hot = theme::anim(
                                ui.ctx(),
                                egui::Id::unique(("stage-mon-pill", m)),
                                hov_m,
                            );
                            let fill = if active_m {
                                ACCENT
                            } else {
                                theme::mix(
                                    Color32::from_rgba_unmultiplied(18, 22, 32, 215),
                                    CARD_HI,
                                    hot * 0.7,
                                )
                            };
                            mon_painter.rect_filled(mr, 6.0, fill);
                            if active_m || hot > 0.05 {
                                let top_hi = Rect::from_min_size(
                                    mr.min + vec2(6.0, 1.0),
                                    vec2((mr.width() - 12.0).max(0.0), 1.0),
                                );
                                mon_painter.rect_filled(
                                    top_hi,
                                    0.5,
                                    Color32::from_white_alpha(if active_m {
                                        44
                                    } else {
                                        (24.0 * hot) as u8
                                    }),
                                );
                            }
                            mon_painter.rect_stroke(
                                mr,
                                6.0,
                                Stroke::new(
                                    1.0,
                                    if active_m {
                                        ACCENT_HI
                                    } else {
                                        theme::mix(theme::line_strong(), ACCENT_HI, hot * 0.6)
                                    },
                                ),
                                StrokeKind::Inside,
                            );
                            mon_painter.galley(mr.center() - gal.size() * 0.5, gal, Color32::WHITE);
                            if pressed_now && hov_m {
                                self.studio.set_active_monitor(m, view.monitor_count);
                                clicked_mon_pill = true;
                            }
                            mx = mr.right() + 6.0;
                        }
                    }
                    // Draw un-dimmed RTSS-style per-pane overlays on the Performance Live Stage
                    // before evaluating hover-Resume so clicking a pane's OSD inspects it cleanly.
                    let hovered_perf_osd = if self.tab == ShellTab::Performance {
                        self.draw_perf_stage_overlay(
                            ui.ctx(),
                            sr,
                            ease,
                            studio_info,
                            view,
                            perf,
                            cursor,
                            pressed_now,
                            clicked_mon_pill,
                        )
                    } else {
                        false
                    };
                    // On `ShellTab::Inputs` the stage is an interactive drop/target canvas, so
                    // clicking panes assigns devices instead of resuming gameplay.
                    let hovered_stage = self.tab != ShellTab::Inputs
                        && !hovered_perf_osd
                        && sr.contains(cursor)
                        && self.pointer.visible
                        && !hovered_mon_pill
                        && !clicked_mon_pill
                        && !egui::Popup::is_any_open(ui.ctx())
                        && pointer_free;
                    if hovered_stage {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let resume_t = theme::anim(
                        ui.ctx(),
                        egui::Id::unique("stage-resume-pill"),
                        (hovered_stage || stage_focused) && !self.is_auto_zoom_pending(),
                    );
                    if self.is_auto_zoom_pending() && self.tab == ShellTab::Players {
                        let ready_since = self.phase.ready_since();
                        let target = view.total_players.max(view.player_count).max(1);
                        let live = perf
                            .copies
                            .iter()
                            .filter(|c| !c.gone && c.fps >= 0.5)
                            .count();
                        let pill_bg =
                            Color32::from_rgba_unmultiplied(18, 22, 32, (238.0 * ease) as u8);
                        let lbl = if let Some(since) = ready_since {
                            let pct = (since.elapsed().as_secs_f32() / AUTO_ZOOM_READY_HOLD_SECS)
                                .clamp(0.0, 1.0);
                            if live >= target {
                                t!("shell.all_ready_zoom", pct = format!("{:.0}", pct * 100.0))
                            } else {
                                t!(
                                    "shell.entering_session_zoom",
                                    live = live,
                                    total = target,
                                    pct = format!("{:.0}", pct * 100.0)
                                )
                            }
                        } else {
                            t!(
                                "shell.starting_players",
                                game = view.game_name,
                                live = live,
                                total = target
                            )
                        };
                        let gal = bg_painter.layout_no_wrap(lbl, theme::strong(12.5), TEXT);
                        let pr = Rect::from_center_size(
                            pos2(sr.center().x, sr.bottom() - 28.0),
                            gal.size() + vec2(28.0, 16.0),
                        );
                        peerparty_launcher_ui_kit::fx::shadow(
                            &bg_painter,
                            pr,
                            10.0,
                            18,
                            6,
                            (110.0 * ease) as u8,
                        );
                        bg_painter.rect_filled(pr, 10.0, pill_bg);
                        let top_hi = Rect::from_min_size(
                            pr.min + vec2(10.0, 1.0),
                            vec2((pr.width() - 20.0).max(0.0), 1.0),
                        );
                        bg_painter.rect_filled(
                            top_hi,
                            0.5,
                            Color32::from_white_alpha((26.0 * ease) as u8),
                        );
                        let pill_stroke = if ready_since.is_some() {
                            GOOD
                        } else if stage_focused {
                            ACCENT_HI
                        } else {
                            ACCENT
                        };
                        bg_painter.rect_stroke(
                            pr,
                            10.0,
                            Stroke::new(if stage_focused { 1.6 } else { 1.2 }, pill_stroke),
                            StrokeKind::Inside,
                        );
                        bg_painter.galley(pr.center() - gal.size() * 0.5, gal, TEXT);
                        if let Some(since) = ready_since {
                            let pct = (since.elapsed().as_secs_f32() / AUTO_ZOOM_READY_HOLD_SECS)
                                .clamp(0.0, 1.0);
                            let bar = Rect::from_min_size(
                                pos2(pr.left() + 8.0, pr.bottom() - 3.5),
                                vec2((pr.width() - 16.0) * pct, 2.5),
                            );
                            bg_painter.rect_filled(bar, 1.5, GOOD);
                        }
                        if !view.overlay_hint.is_empty() && sr.height() > 140.0 {
                            let hint_lbl = format!(
                                "{} · {}",
                                t!("toast.overlay_menu_title"),
                                t!("toast.overlay_menu_detail", keys = &view.overlay_hint)
                            );
                            let max_hw = (sr.width() - 36.0).max(120.0);
                            let mut hjob = egui::text::LayoutJob::simple_singleline(
                                hint_lbl,
                                theme::font(11.5),
                                TEXT2.gamma_multiply(ease),
                            );
                            hjob.wrap = egui::text::TextWrapping::truncate_at_width(max_hw);
                            let hgal = bg_painter.layout_job(hjob);
                            let hr = Rect::from_center_size(
                                pos2(sr.center().x, pr.top() - 18.0),
                                hgal.size() + vec2(20.0, 10.0),
                            );
                            bg_painter.rect_filled(
                                hr,
                                8.0,
                                Color32::from_rgba_unmultiplied(16, 20, 30, (215.0 * ease) as u8),
                            );
                            bg_painter.rect_stroke(
                                hr,
                                8.0,
                                Stroke::new(1.0, theme::line().gamma_multiply(ease)),
                                StrokeKind::Inside,
                            );
                            bg_painter.galley(
                                hr.center() - hgal.size() * 0.5,
                                hgal,
                                TEXT2.gamma_multiply(ease),
                            );
                        }
                        if pressed_now && (pr.contains(cursor) || hovered_stage) {
                            *ask_close_shell = true;
                        }
                    } else if resume_t > 0.01 {
                        let a = ease * resume_t;
                        let pill_bg =
                            Color32::from_rgba_unmultiplied(18, 22, 32, (232.0 * a) as u8);
                        let lbl = t!("shell.click_to_resume");
                        let text_col = TEXT.gamma_multiply(a);
                        let gal =
                            bg_painter.layout_no_wrap(lbl.into(), theme::strong(13.0), text_col);
                        let y_off = (1.0 - resume_t) * 6.0;
                        let pr = Rect::from_center_size(
                            pos2(sr.center().x, sr.bottom() - 26.0 + y_off),
                            gal.size() + vec2(26.0, 14.0),
                        );
                        peerparty_launcher_ui_kit::fx::shadow(
                            &bg_painter,
                            pr,
                            10.0,
                            18,
                            6,
                            (110.0 * a) as u8,
                        );
                        bg_painter.rect_filled(pr, 10.0, pill_bg);
                        let top_hi = Rect::from_min_size(
                            pr.min + vec2(10.0, 1.0),
                            vec2((pr.width() - 20.0).max(0.0), 1.0),
                        );
                        bg_painter.rect_filled(
                            top_hi,
                            0.5,
                            Color32::from_white_alpha((28.0 * a) as u8),
                        );
                        let stroke_col = if stage_focused { ACCENT_HI } else { ACCENT };
                        bg_painter.rect_stroke(
                            pr,
                            10.0,
                            Stroke::new(
                                if stage_focused { 1.6 } else { 1.2 },
                                stroke_col.gamma_multiply(a),
                            ),
                            StrokeKind::Inside,
                        );
                        bg_painter.galley(pr.center() - gal.size() * 0.5, gal, text_col);
                        if pressed_now && hovered_stage {
                            *ask_close_shell = true;
                        }
                    }
                }
                if stage_activated
                    && !released_now
                    && !clicked_mon_pill
                    && !egui::Popup::is_any_open(ui.ctx())
                {
                    *ask_close_shell = true;
                }
            }
        }
        clicked_mon_pill
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_top_bar(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        ease: f32,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        avg_fps: f32,
        pad_style: Style,
        pad_connected: bool,
        ask_close_shell: &mut bool,
    ) {
        let lib_count = self.app.as_ref().map_or(0, |a| a.library_count());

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
                        peerparty_launcher_ui_kit::nav::scope(ui, "shell-top-bar", |ui| {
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
                                    let gw =
                                        peerparty_launcher_ui_kit::icons::glyph_width(Glyph::Lb);
                                    let (gr, _) = ui
                                        .allocate_exact_size(vec2(gw, 20.0), egui::Sense::hover());
                                    peerparty_launcher_ui_kit::icons::glyph_alpha(
                                        ui.painter(),
                                        gr.center(),
                                        Glyph::Lb,
                                        pad_style,
                                        0.85,
                                    );
                                }
                                let mut tab_strip =
                                    shell_chrome::TabStrip::begin(ui, "shell-top-tabs");
                                for &tab in ShellTab::tabs(true) {
                                    if tab == ShellTab::Layout {
                                        shell_chrome::top_bar_divider(ui);
                                    }
                                    let active = self.tab == tab;
                                    let (badge, warn_badge) = match tab {
                                        ShellTab::Players if !view.invites.is_empty() => {
                                            (Some(view.invites.len().to_string()), false)
                                        }
                                        ShellTab::Players if view.has_alerts() => {
                                            (Some("!".to_string()), true)
                                        }
                                        ShellTab::Performance if !perf.issues.is_empty() => {
                                            (Some(perf.issues.len().to_string()), true)
                                        }
                                        ShellTab::Library if lib_count > 0 => {
                                            (Some(lib_count.to_string()), false)
                                        }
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
                                    let gw =
                                        peerparty_launcher_ui_kit::icons::glyph_width(Glyph::Rb);
                                    let (gr, _) = ui
                                        .allocate_exact_size(vec2(gw, 20.0), egui::Sense::hover());
                                    peerparty_launcher_ui_kit::icons::glyph_alpha(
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
                                        if view.closing {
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
                                            &view.game_name,
                                            view.player_count,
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
                                            && let (Some(code), Some(txt), Some(rw)) =
                                                (&view.room_code, room_text.as_deref(), room_w)
                                            && ui.available_width() >= rw
                                        {
                                            if shell_chrome::status_pill(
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
                                        }
                                    },
                                );
                            });
                        });
                    });
            });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_tab_body(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        stage_rect: Rect,
        ease: f32,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        avg_fps: f32,
        pad_style: Style,
        cursor: Pos2,
        pointer_down: bool,
        pressed_now: bool,
        released_now: bool,
        alt_down: bool,
        studio_actions: &mut Vec<StudioAction>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let tab_t = if self.animations {
            self.tab_anim_at.map_or(1.0, |t| {
                (t.elapsed().as_secs_f32() / TAB_TRANSITION_SECS).clamp(0.0, 1.0)
            })
        } else {
            1.0
        };
        let tab_ease = 1.0 - (1.0 - tab_t).powi(3);
        let panel_alpha = ease * tab_ease;
        let tab_slide_x = if self.animations {
            self.tab_slide_dir * 14.0 * (1.0 - tab_ease)
        } else {
            0.0
        };

        match self.tab {
            ShellTab::Layout => {
                self.studio.draw_embedded(
                    ui,
                    screen,
                    stage_rect,
                    TOP_BAR_H + 10.0,
                    studio_info,
                    cursor,
                    pointer_down,
                    pressed_now,
                    released_now,
                    alt_down,
                    studio_actions,
                );
            }
            ShellTab::Library => {
                let rect = Rect::from_min_max(
                    pos2(16.0, TOP_BAR_H + 10.0),
                    pos2(screen.x - 16.0, screen.y - BOTTOM_BAR_H - 8.0),
                );
                let mut confirm_close = self.confirm_close.is_some();
                let mut outcome = crate::embedded::EmbeddedLibraryOutcome::default();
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
                                outcome = self.ensure_app().draw_library_embedded(
                                    ui,
                                    &view.game_name,
                                    view.player_count,
                                    avg_fps,
                                    &mut confirm_close,
                                    &view.pad_devices,
                                    &view.kbm_devices,
                                );
                            });
                    });
                if self.is_opening() {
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
            }
            ShellTab::Players => {
                let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
                let updated_prefs = self
                    .draw_floating_side_panel(
                        ui,
                        egui::Id::unique("shell-players-panel"),
                        ShellTab::Players,
                        screen,
                        ease,
                        panel_alpha,
                        tab_slide_x,
                        panel_w,
                        248,
                        egui::Margin::same(16),
                        |this, ui| {
                            let mut prefs = None;
                            peerparty_launcher_ui_kit::widgets::vscroll()
                                .id_salt("shell-players-scroll")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    Self::apply_pad_scroll(this.input.pad_scroll_y, ui);
                                    prefs = peerparty_launcher_ui_kit::nav::scope_trapped(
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
                    self.animations = after.effects;
                    self.haptics = after.haptics;
                    actions.push(ShellAction::SyncPrefs(before, after));
                }
            }
            ShellTab::Settings => {
                let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
                let updated_prefs = self
                    .draw_floating_side_panel(
                        ui,
                        egui::Id::unique(("shell-embedded-panel", ShellTab::Settings as u8)),
                        ShellTab::Settings,
                        screen,
                        ease,
                        panel_alpha,
                        tab_slide_x,
                        panel_w,
                        248,
                        egui::Margin::symmetric(16, 10),
                        |this, ui| {
                            peerparty_launcher_ui_kit::nav::scope_trapped(
                                ui,
                                ("shell-panel", ShellTab::Settings as u8),
                                |ui| this.ensure_app().draw_settings_embedded(ui),
                            )
                        },
                    )
                    .flatten();
                if self.is_opening()
                    && let Some((before, after)) = updated_prefs
                {
                    self.animations = after.effects;
                    let enabled_haptics = !self.haptics && after.haptics;
                    self.haptics = after.haptics;
                    if enabled_haptics && self.input.last_nav_was_pad {
                        actions.push(ShellAction::Haptic(
                            peerparty_launcher_input::pad::Haptic::Tick,
                        ));
                    }
                    actions.push(ShellAction::SyncPrefs(before, after));
                }
            }
            _ => {
                let tab = self.tab;
                let panel_w = (screen.x * 0.36).clamp(350.0, 490.0);
                self.draw_floating_side_panel(
                    ui,
                    egui::Id::unique(("shell-side-panel", tab as u8)),
                    tab,
                    screen,
                    ease,
                    panel_alpha,
                    tab_slide_x,
                    panel_w,
                    246,
                    egui::Margin::same(16),
                    |this, ui| {
                        let mut scroll = peerparty_launcher_ui_kit::widgets::vscroll()
                            .auto_shrink([false, false]);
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
                            peerparty_launcher_ui_kit::nav::scope_trapped(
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
                                        this.draw_performance_panel(ui, view, perf, actions)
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

    fn apply_pad_scroll(pad_scroll_y: f32, ui: &mut egui::Ui) {
        if pad_scroll_y.abs() > 1.0 {
            let dy = pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
            ui.scroll_with_delta_animation(vec2(0.0, dy), egui::style::ScrollAnimation::none());
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_floating_side_panel<R>(
        &mut self,
        ui: &egui::Ui,
        area_id: egui::Id,
        tab: ShellTab,
        screen: Vec2,
        ease: f32,
        panel_alpha: f32,
        tab_slide_x: f32,
        panel_w: f32,
        fill_alpha: u8,
        inner_margin: egui::Margin,
        body: impl FnOnce(&mut Self, &mut egui::Ui) -> R,
    ) -> Option<R> {
        let pad = (screen.x * 0.022).clamp(16.0, 32.0);
        let slide_x = if self.animations {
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
                peerparty_launcher_ui_kit::fx::shadow(p, panel_rect, 14.0, 24, 8, 110);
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
                        let top_hi = Rect::from_min_size(
                            panel_rect.min + vec2(14.0, 1.0),
                            vec2((panel_rect.width() - 28.0).max(0.0), 1.0),
                        );
                        ui.painter()
                            .rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
                        out = Some(body(self, ui));
                    });
            });
        peerparty_launcher_ui_kit::nav::bridge_down(
            ui.ctx(),
            "shell-top-bar",
            ("shell-panel", tab as u8),
        );
        out
    }

    fn draw_bottom_hint_bar(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        ease: f32,
        view: &ShellSessionView,
        pad_style: Style,
        pad_connected: bool,
    ) {
        let bot_y = screen.y - BOTTOM_BAR_H * ease;
        let nav_active = widgets::nav_mode();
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
                let hints: Vec<(Option<Glyph>, &str, &str)> = if pad_hints && nav_active {
                    match self.tab {
                        ShellTab::Layout if self.studio.is_pad_toolbar() => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::East), "", t!("hint.back")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                        ],
                        ShellTab::Layout if self.studio.is_pad_adjusting() => {
                            let mut h = vec![
                                (Some(Glyph::Dpad), "", t!("studio.pad_resize")),
                                (Some(Glyph::RStick), "", t!("studio.pad_move")),
                            ];
                            if view.monitor_count > 1 {
                                h.push((Some(Glyph::Lb), "", t!("shell.hint_monitor")));
                            }
                            h.push((Some(Glyph::South), "", t!("studio.pad_back")));
                            h
                        }
                        ShellTab::Layout => {
                            let mut h = vec![
                                (Some(Glyph::Dpad), "", t!("studio.pad_select")),
                                (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            ];
                            if view.monitor_count > 1 {
                                h.push((Some(Glyph::Back), "", t!("shell.hint_monitor")));
                            }
                            h.push((Some(Glyph::East), "", t!("shell.hint_resume")));
                            h
                        }
                        ShellTab::Library => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_return")),
                            (Some(Glyph::Back), "", t!("shell.hint_search")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        ShellTab::Performance if self.perf_tab.notices.is_some() => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::East), "", t!("perf.tune_hide")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        ShellTab::Performance if spark_focused => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_scrub")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        ShellTab::Inputs if self.inputs_tab.pad_target_pane.is_some() => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_choose_screen")),
                            (Some(Glyph::South), "", t!("shell.hint_assign")),
                            (Some(Glyph::East), "", t!("common.cancel")),
                        ],
                        ShellTab::Inputs => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("shell.hint_pick_assign")),
                            (Some(Glyph::West), "", t!("shell.hint_unassign")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                        _ if on_close_confirm => vec![
                            (Some(Glyph::South), "", t!("hint.hold_confirm")),
                            (Some(Glyph::East), "", t!("common.cancel")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                        ],
                        _ => vec![
                            (Some(Glyph::Dpad), "", t!("shell.hint_navigate")),
                            (Some(Glyph::South), "", t!("hint.select")),
                            (Some(Glyph::Lb), "", t!("shell.hint_switch_tab")),
                            (Some(Glyph::East), "", t!("shell.hint_resume")),
                            (Some(Glyph::RStick), "", t!("hint.scroll")),
                        ],
                    }
                } else if nav_active {
                    match self.tab {
                        ShellTab::Layout => vec![
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "R", t!("shell.hint_rotate")),
                            (None, "M", t!("shell.hint_monitor")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Library => vec![
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+F", t!("shell.hint_search")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_return")),
                        ],
                        ShellTab::Performance if self.perf_tab.notices.is_some() => vec![
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("perf.tune_hide")),
                        ],
                        ShellTab::Performance if spark_focused => vec![
                            (None, "←→", t!("shell.hint_scrub")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Inputs if self.inputs_tab.selected_device.is_some() => vec![
                            (None, "←→", t!("shell.hint_choose_screen")),
                            (None, "Enter", t!("shell.hint_assign")),
                            (None, "Esc", t!("common.cancel")),
                        ],
                        ShellTab::Inputs => vec![
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("shell.hint_pick_assign")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        _ => vec![
                            (None, "↑↓", t!("shell.hint_navigate")),
                            (None, "Enter", t!("hint.select")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                    }
                } else {
                    match self.tab {
                        ShellTab::Layout => vec![
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "R", t!("shell.hint_rotate")),
                            (None, "M", t!("shell.hint_monitor")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        ShellTab::Library => vec![
                            (None, "Ctrl+F", t!("shell.hint_search")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, t!("shell.key_click"), t!("shell.hint_inspect")),
                            (None, "Esc", t!("shell.hint_return")),
                        ],
                        ShellTab::Inputs => vec![
                            (None, t!("shell.key_drag"), t!("shell.hint_drag_assign")),
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                        _ => vec![
                            (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                            (None, "Shift+Tab", t!("shell.hint_resume")),
                            (None, "Esc", t!("shell.hint_resume")),
                        ],
                    }
                };
                let right = format!("PeerParty {}", A::version_tag());
                shell_chrome::bottom_hint_bar(ui, &hints, pad_style, &right);
            });
    }

    pub(super) fn draw_toast(&mut self, ctx: &egui::Context, screen: Vec2, shell_ease: f32) {
        self.next_wakeup = None;
        let Some(toast) = &self.toast else { return };
        let age = toast.at.elapsed().as_secs_f32();
        if age >= TOAST_SHOW_SECS {
            self.toast = None;
            return;
        }
        let fade = if self.animations {
            let in_f = (age / TOAST_IN_SECS).clamp(0.0, 1.0);
            let out_f = ((TOAST_SHOW_SECS - age) / TOAST_OUT_SECS).clamp(0.0, 1.0);
            let raw = in_f.min(out_f);
            (1.0 - (1.0 - raw).powi(3)) * shell_ease
        } else {
            shell_ease
        };
        let wakeup_wait = if self.animations {
            let fade_out_at = TOAST_SHOW_SECS - TOAST_OUT_SECS;
            (age >= TOAST_IN_SECS && age < fade_out_at)
                .then(|| Duration::from_secs_f32((fade_out_at - age).max(0.01)))
        } else {
            Some(Duration::from_secs_f32((TOAST_SHOW_SECS - age).max(0.01)))
        };
        if let Some(wait) = wakeup_wait {
            ctx.request_repaint_after(wait);
            self.next_wakeup = Some(Instant::now() + wait);
        }
        let layer = egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("shell-toast"));
        let p = ctx.layer_painter(layer);
        let text_col = TEXT.gamma_multiply(fade);
        let gal = p.layout(
            toast.text.clone(),
            theme::strong(12.0),
            text_col,
            (screen.x - 120.0).max(180.0),
        );
        let w = gal.size().x + 42.0;
        let h = gal.size().y + 16.0;
        let y_off = if self.animations {
            (1.0 - fade) * 8.0
        } else {
            0.0
        };
        let rect = Rect::from_center_size(
            pos2(screen.x * 0.5, screen.y - BOTTOM_BAR_H - 28.0 + y_off),
            vec2(w, h),
        );
        peerparty_launcher_ui_kit::fx::shadow(&p, rect, 10.0, 20, 6, (125.0 * fade) as u8);
        peerparty_launcher_ui_kit::fx::glow(
            &p,
            rect,
            10.0,
            toast.color.gamma_multiply(0.18 * fade),
            12.0,
        );
        p.rect_filled(rect, 10.0, CARD_HI.gamma_multiply(fade));
        let top_hi = Rect::from_min_size(
            rect.min + vec2(10.0, 1.0),
            vec2((rect.width() - 20.0).max(0.0), 1.0),
        );
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((28.0 * fade) as u8));
        p.rect_stroke(
            rect,
            10.0,
            Stroke::new(1.0, toast.color.gamma_multiply(0.50 * fade)),
            StrokeKind::Inside,
        );
        toast.icon.paint(
            &p,
            pos2(rect.left() + 16.0, rect.center().y),
            13.0,
            toast.color.gamma_multiply(fade),
        );
        p.galley(
            pos2(rect.left() + 30.0, rect.center().y - gal.size().y * 0.5),
            gal,
            text_col,
        );
    }
}

pub(super) fn take_panel_focus(resp: &egui::Response, flag: &mut bool, scroll: bool) {
    if std::mem::take(flag) {
        resp.request_focus();
        if scroll {
            resp.scroll_to_me(Some(egui::Align::Center));
        }
    }
}

pub(super) fn average_live_fps(perf: &PerfSnapshot) -> f32 {
    let mut sum = 0.0f32;
    let mut n = 0usize;
    for c in &perf.copies {
        if !c.gone && c.fps >= 0.5 {
            sum += c.fps;
            n += 1;
        }
    }
    if n == 0 { 0.0 } else { sum / n as f32 }
}

pub(super) fn draw_gpu_cursor(ctx: &egui::Context, tip: Pos2, icon: egui::CursorIcon) {
    let shapes = peerparty_launcher_gfx::render::cursor_shapes(tip, icon);
    if shapes.is_empty() {
        return;
    }
    let p = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Debug,
        egui::Id::unique("shell-gpu-cursor"),
    ));
    p.extend(shapes);
}

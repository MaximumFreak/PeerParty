use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Stroke, StrokeKind, Vec2, pos2, vec2};

use crate::app::{AUTO_ZOOM_READY_HOLD_SECS, ShellUi};
use crate::geometry::map_slot_to_stage;
use crate::types::{PaneVisualState, ShellAction, ShellSessionView, ShellTab};
use peerparty_input::pad::Style;
use peerparty_layout::{StudioAction, StudioInfo, slot_monitor};
use peerparty_perf::PerfSnapshot;
use peerparty_rt::t;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, BG, CARD_HI, GOOD, TEXT, TEXT2, TEXT3};
use peerparty_ui_kit::widgets;

struct BackdropArgs<'a> {
    screen: Vec2,
    stage_rect: Rect,
    ease: f32,
    backdrop: Color32,
    studio_info: &'a StudioInfo,
    view: &'a ShellSessionView,
    perf: &'a PerfSnapshot,
    cursor: Pos2,
    pressed_now: bool,
    released_now: bool,
}

struct StageBackdropCtx<'a> {
    sr: Rect,
    ease: f32,
    backdrop: Color32,
    studio_info: &'a StudioInfo,
    view: &'a ShellSessionView,
    perf: &'a PerfSnapshot,
    cursor: Pos2,
    pressed_now: bool,
}

pub(super) struct DrawShellArgs<'a> {
    pub screen: Vec2,
    pub stage_rect: Rect,
    pub studio_info: &'a StudioInfo,
    pub view: &'a ShellSessionView,
    pub perf: &'a PerfSnapshot,
    pub pad_style: Style,
    pub pad_connected: bool,
    pub cursor: Pos2,
    pub pointer_down: bool,
    pub pressed_now: bool,
    pub released_now: bool,
    pub alt_down: bool,
}

impl ShellUi {
    pub(super) fn draw_shell(
        &mut self,
        ui: &mut egui::Ui,
        args: DrawShellArgs<'_>,
        studio_actions: &mut Vec<StudioAction>,
        actions: &mut Vec<ShellAction>,
        ask_close_shell: &mut bool,
    ) {
        let DrawShellArgs {
            screen,
            stage_rect,
            studio_info,
            view,
            perf,
            pad_style,
            pad_connected,
            cursor,
            pointer_down,
            pressed_now,
            released_now,
            alt_down,
        } = args;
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
            BackdropArgs {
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
            },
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
            super::chrome_bars::TopBarArgs {
                screen,
                ease,
                view,
                perf,
                avg_fps,
                pad_style,
                pad_connected,
            },
            ask_close_shell,
        );

        // 3. Tab body content with subtle 130ms tab-switch cross-fade & directional micro-slide.
        self.draw_tab_body(
            ui,
            super::chrome_bars::TabBodyArgs {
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
            },
            studio_actions,
            actions,
            ask_close_shell,
        );

        // 3a. Centrally drain any snack/toast emitted by an embedded tab (Library, Players/Together, Settings).
        if matches!(
            self.tab,
            ShellTab::Library | ShellTab::Players | ShellTab::Settings
        ) && let Some((msg, tone)) = self.with_desktop_mut(|d| d.take_embedded_snack()).flatten()
        {
            self.show_snack(msg, tone);
        }

        // 3b. Dimmed Live View Panes & Fluid Drag-and-Drop Overlay for `ShellTab::Inputs`.
        if self.tab == ShellTab::Inputs
            && !view.session.closing
            && ease > 0.05
            && stage_rect.width() > 60.0
            && stage_rect.height() > 40.0
        {
            self.draw_inputs_stage_overlay(
                ui.ctx(),
                super::inputs_stage::InputsStageArgs {
                    stage_rect,
                    ease,
                    studio_info,
                    view,
                    cursor,
                    pointer_down,
                    pressed_now,
                    released_now,
                    clicked_mon_pill,
                },
                actions,
            );
        }

        // 4. Unified 34px Contextual Bottom Hint Bar.
        self.draw_bottom_hint_bar(ui, screen, ease, view, pad_style, pad_connected);

        // 5. Finalize spatial focus tracking (nearest-survivor recovery) & transient toast.
        peerparty_ui_kit::nav::end_frame(ui.ctx());
        self.draw_toast(ui.ctx(), screen, ease);
    }

    fn draw_stage_backdrop(
        &mut self,
        ui: &mut egui::Ui,
        args: BackdropArgs<'_>,
        ask_close_shell: &mut bool,
    ) -> bool {
        let BackdropArgs {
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
        } = args;
        let bg_painter = ui.ctx().layer_painter(egui::LayerId::background());
        if self.tab == ShellTab::Library {
            bg_painter.rect_filled(Rect::from_min_size(Pos2::ZERO, screen), 0.0, backdrop);
            return false;
        }
        paint_stage_outer_backdrop(&bg_painter, screen, stage_rect, backdrop);
        if ease <= 0.05 {
            return false;
        }
        let ctx = StageBackdropCtx {
            sr: stage_rect,
            ease,
            backdrop,
            studio_info,
            view,
            perf,
            cursor,
            pressed_now,
        };
        self.draw_stage_placeholders(&bg_painter, &ctx);
        let (stage_focused, stage_hovered, stage_activated) =
            self.draw_stage_focus_area(ui, &bg_painter, &ctx);
        let pointer_free = !ui.ctx().is_pointer_over_egui() || stage_hovered;
        let mut clicked_mon_pill = false;
        if !view.session.closing && self.tab != ShellTab::Layout && stage_rect.width() > 180.0 {
            let (hovered_mon_pill, clicked) =
                self.draw_stage_monitor_pills(ui, &bg_painter, &ctx, pointer_free);
            clicked_mon_pill = clicked;
            // Draw un-dimmed RTSS-style per-pane overlays on the Performance Live Stage
            // before evaluating hover-Resume so clicking a pane's OSD inspects it cleanly.
            let hovered_perf_osd = if self.tab == ShellTab::Performance {
                self.draw_perf_stage_overlay(
                    ui.ctx(),
                    super::perf_stage::PerfStageArgs {
                        stage_rect,
                        ease,
                        studio_info,
                        view,
                        perf,
                        cursor,
                        pressed_now,
                        clicked_mon_pill,
                    },
                )
            } else {
                false
            };
            // On `ShellTab::Inputs` the stage is an interactive drop/target canvas, so
            // clicking panes assigns devices instead of resuming gameplay.
            let hovered_stage = self.tab != ShellTab::Inputs
                && !hovered_perf_osd
                && stage_rect.contains(cursor)
                && self.pointer.visible
                && !hovered_mon_pill
                && !clicked_mon_pill
                && !egui::Popup::is_any_open(ui.ctx())
                && pointer_free;
            if hovered_stage {
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            self.draw_stage_action_pill(
                ui,
                &bg_painter,
                &ctx,
                hovered_stage,
                stage_focused,
                ask_close_shell,
            );
        }
        if stage_activated
            && !released_now
            && !clicked_mon_pill
            && !egui::Popup::is_any_open(ui.ctx())
        {
            *ask_close_shell = true;
        }
        clicked_mon_pill
    }

    fn draw_stage_placeholders(&self, bg_painter: &egui::Painter, ctx: &StageBackdropCtx<'_>) {
        if ctx.view.session.closing {
            let scrim = Color32::from_rgba_unmultiplied(
                BG.r(),
                BG.g(),
                BG.b(),
                (245.0 * ctx.ease).round() as u8,
            );
            bg_painter.rect_filled(ctx.sr, 0.0, scrim);
            return;
        }
        if self.tab == ShellTab::Layout || ctx.sr.width() <= 60.0 || ctx.sr.height() <= 40.0 {
            return;
        }
        // While no pane on this monitor is live yet (e.g., launching handoff),
        // fill the stage interior with `backdrop` (`theme::BG`) so the 2px gaps
        // between placeholder cards match `draw_launching_shell` instead of
        // flashing pure black from the D3D11 clear color.
        let mon_count = ctx.view.chrome.monitor_count.max(1);
        let active_mon = self.studio.active_monitor.min(mon_count - 1);
        let any_live_on_mon = self.studio.slots.iter().enumerate().any(|(i, slot)| {
            slot_monitor(slot, mon_count) == active_mon
                && ctx.studio_info.zoomed.is_none_or(|z| z == i)
                && ctx.view.session.players.get(i).is_some_and(|p| {
                    matches!(
                        p.visual_state,
                        PaneVisualState::GpuLive | PaneVisualState::FallbackLive
                    )
                })
        });
        if !any_live_on_mon {
            bg_painter.rect_filled(ctx.sr, 0.0, ctx.backdrop);
        }
        for (i, slot) in self.studio.slots.iter().enumerate() {
            if slot_monitor(slot, mon_count) != active_mon {
                continue;
            }
            if let Some(z) = ctx.studio_info.zoomed
                && z != i
            {
                continue;
            }
            let visual = ctx
                .view
                .session
                .players
                .get(i)
                .map_or(PaneVisualState::Waiting, |p| p.visual_state);
            if visual == PaneVisualState::GpuLive {
                continue;
            }
            let mapped = if ctx.studio_info.zoomed == Some(i) {
                ctx.sr
            } else {
                map_slot_to_stage(slot, ctx.sr)
            };
            if mapped.width() < 24.0 || mapped.height() < 16.0 {
                continue;
            }
            let (lbl, col) = match visual {
                PaneVisualState::GpuLive => continue,
                PaneVisualState::Starting => (t!("shell.pane_starting", n = i + 1), TEXT2),
                PaneVisualState::Waiting => (t!("shell.pane_waiting", n = i + 1), TEXT3),
                PaneVisualState::FallbackLive => (t!("shell.pane_fallback", n = i + 1), GOOD),
                PaneVisualState::Closed => (t!("shell.pane_closed", n = i + 1), TEXT3),
            };
            paint_stage_placeholder_card(bg_painter, mapped, lbl, col, ctx.ease);
        }
    }

    fn draw_stage_focus_area(
        &mut self,
        ui: &mut egui::Ui,
        bg_painter: &egui::Painter,
        ctx: &StageBackdropCtx<'_>,
    ) -> (bool, bool, bool) {
        let mut stage_focused = false;
        let mut stage_hovered = false;
        let mut stage_activated = false;
        if self.tab == ShellTab::Players
            && !ctx.view.session.closing
            && ctx.ease >= 0.25
            && ctx.sr.width() > 60.0
            && ctx.sr.height() > 40.0
        {
            egui::Area::new(egui::Id::unique("shell-stage-enter"))
                .order(egui::Order::Background)
                .fade_in(false)
                .interactable(self.is_opening())
                .fixed_pos(ctx.sr.min)
                .show(ui.ctx(), |ui| {
                    ui.set_min_size(ctx.sr.size());
                    ui.set_max_size(ctx.sr.size());
                    peerparty_ui_kit::nav::scope_trapped(ui, "shell-stage", |ui| {
                        let (_, resp) = ui.allocate_exact_size(ctx.sr.size(), egui::Sense::click());
                        peerparty_ui_kit::nav::register(ui, &resp);
                        if self.is_auto_zoom_pending() {
                            super::state::take_panel_focus(&resp, &mut self.focus_panel, false);
                        }
                        stage_focused = widgets::is_focused(&resp);
                        stage_hovered = resp.hovered();
                        stage_activated = resp.clicked();
                    });
                });
            peerparty_ui_kit::nav::bridge_horizontal(
                ui.ctx(),
                "shell-stage",
                ("shell-panel", ShellTab::Players as u8),
            );
        }
        if stage_focused {
            peerparty_ui_kit::fx::focus_ring(bg_painter, ctx.sr, 9.0);
        } else {
            paint_stage_bezel(bg_painter, ctx.sr, ctx.ease);
        }
        (stage_focused, stage_hovered, stage_activated)
    }

    fn draw_stage_monitor_pills(
        &mut self,
        ui: &mut egui::Ui,
        bg_painter: &egui::Painter,
        ctx: &StageBackdropCtx<'_>,
        pointer_free: bool,
    ) -> (bool, bool) {
        if ctx.view.chrome.monitor_count <= 1 {
            return (false, false);
        }
        let mut hovered_mon_pill = false;
        let mut clicked_mon_pill = false;
        // Paint monitor pills above the dimmed Inputs pane overlay so they stay
        // legible and never get covered by the glass scrim.
        let mon_painter = if matches!(self.tab, ShellTab::Inputs | ShellTab::Performance) {
            ui.ctx().layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("shell-stage-mon-pills"),
            ))
        } else {
            bg_painter.clone()
        };
        let mut mx = ctx.sr.left() + 10.0;
        let my = ctx.sr.top() + 10.0;
        let active_mon = self
            .studio
            .active_monitor
            .min(ctx.view.chrome.monitor_count - 1);
        const MONITOR_LABELS: [&str; 8] = ["M1", "M2", "M3", "M4", "M5", "M6", "M7", "M8"];
        for m in 0..ctx.view.chrome.monitor_count {
            let active_m = active_mon == m;
            let lbl: std::borrow::Cow<'static, str> = MONITOR_LABELS.get(m).copied().map_or_else(
                || std::borrow::Cow::Owned(format!("M{}", m + 1)),
                std::borrow::Cow::Borrowed,
            );
            let text_col = if active_m { Color32::WHITE } else { TEXT2 };
            let gal = cached_pill_galley(
                ui.ctx(),
                &mon_painter,
                egui::Id::unique(("stage-mon-pill-galley", m)),
                &lbl,
                theme::strong(11.0),
            );
            let mr = Rect::from_min_size(pos2(mx, my), gal.size() + vec2(14.0, 8.0));
            let hov_m = mr.contains(ctx.cursor)
                && self.pointer.visible
                && !egui::Popup::is_any_open(ui.ctx())
                && pointer_free;
            if hov_m {
                hovered_mon_pill = true;
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            let hot = theme::anim(ui.ctx(), egui::Id::unique(("stage-mon-pill", m)), hov_m);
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
                peerparty_ui_kit::fx::paint_top_hairline(
                    &mon_painter,
                    mr,
                    6.0,
                    if active_m { 44 } else { (24.0 * hot) as u8 },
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
            mon_painter.galley(mr.center() - gal.size() * 0.5, gal, text_col);
            if ctx.pressed_now && hov_m {
                self.studio
                    .set_active_monitor(m, ctx.view.chrome.monitor_count);
                clicked_mon_pill = true;
            }
            mx = mr.right() + 6.0;
        }
        (hovered_mon_pill, clicked_mon_pill)
    }

    fn draw_stage_action_pill(
        &self,
        ui: &mut egui::Ui,
        bg_painter: &egui::Painter,
        ctx: &StageBackdropCtx<'_>,
        hovered_stage: bool,
        stage_focused: bool,
        ask_close_shell: &mut bool,
    ) {
        let resume_t = theme::anim(
            ui.ctx(),
            egui::Id::unique("stage-resume-pill"),
            (hovered_stage || stage_focused) && !self.is_auto_zoom_pending(),
        );
        if self.is_auto_zoom_pending() && self.tab == ShellTab::Players {
            let ready_since = self.phase.ready_since();
            let target = ctx
                .view
                .session
                .total_players
                .max(ctx.view.session.player_count)
                .max(1);
            let live = ctx
                .perf
                .copies
                .iter()
                .filter(|c| !c.gone && c.fps >= 0.5)
                .count();
            let lbl = if let Some(since) = ready_since {
                let pct =
                    (since.elapsed().as_secs_f32() / AUTO_ZOOM_READY_HOLD_SECS).clamp(0.0, 1.0);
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
                    game = ctx.view.session.game_name,
                    live = live,
                    total = target
                )
            };
            let pill_stroke = if ready_since.is_some() {
                GOOD
            } else if stage_focused {
                ACCENT_HI
            } else {
                ACCENT
            };
            let pr = paint_stage_status_pill(
                bg_painter,
                ctx.sr,
                lbl,
                pill_stroke,
                if stage_focused { 1.6 } else { 1.2 },
                ctx.ease,
            );
            if let Some(since) = ready_since {
                let pct =
                    (since.elapsed().as_secs_f32() / AUTO_ZOOM_READY_HOLD_SECS).clamp(0.0, 1.0);
                let bar = Rect::from_min_size(
                    pos2(pr.left() + 8.0, pr.bottom() - 3.5),
                    vec2((pr.width() - 16.0) * pct, 2.5),
                );
                bg_painter.rect_filled(bar, 1.5, GOOD);
            }
            if !ctx.view.chrome.overlay_hint.is_empty() && ctx.sr.height() > 140.0 {
                let max_hw = (ctx.sr.width() - 36.0).max(120.0);
                let hgal = cached_overlay_hint_galley(
                    ui.ctx(),
                    bg_painter,
                    &ctx.view.chrome.overlay_hint,
                    max_hw,
                );
                let hr = Rect::from_center_size(
                    pos2(ctx.sr.center().x, pr.top() - 18.0),
                    hgal.size() + vec2(20.0, 10.0),
                );
                bg_painter.rect_filled(
                    hr,
                    8.0,
                    Color32::from_rgba_unmultiplied(16, 20, 30, (215.0 * ctx.ease) as u8),
                );
                bg_painter.rect_stroke(
                    hr,
                    8.0,
                    Stroke::new(1.0, theme::line().gamma_multiply(ctx.ease)),
                    StrokeKind::Inside,
                );
                bg_painter.galley(
                    hr.center() - hgal.size() * 0.5,
                    hgal,
                    TEXT2.gamma_multiply(ctx.ease),
                );
            }
            if ctx.pressed_now && (pr.contains(ctx.cursor) || hovered_stage) {
                *ask_close_shell = true;
            }
        } else if resume_t > 0.01 {
            let a = ctx.ease * resume_t;
            let pill_bg = Color32::from_rgba_unmultiplied(18, 22, 32, (232.0 * a) as u8);
            let lbl = t!("shell.click_to_resume");
            let text_col = TEXT.gamma_multiply(a);
            let gal = cached_pill_galley(
                ui.ctx(),
                bg_painter,
                egui::Id::unique("stage-resume-pill-galley"),
                lbl,
                theme::strong(13.0),
            );
            let y_off = (1.0 - resume_t) * 6.0;
            let pr = Rect::from_center_size(
                pos2(ctx.sr.center().x, ctx.sr.bottom() - 26.0 + y_off),
                gal.size() + vec2(26.0, 14.0),
            );
            peerparty_ui_kit::fx::shadow(bg_painter, pr, 10.0, 18, 6, (110.0 * a) as u8);
            bg_painter.rect_filled(pr, 10.0, pill_bg);
            peerparty_ui_kit::fx::paint_top_hairline(bg_painter, pr, 10.0, (28.0 * a) as u8);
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
            if ctx.pressed_now && hovered_stage {
                *ask_close_shell = true;
            }
        }
    }
}

struct CachedPillGalley {
    ppp_bits: u32,
    lang: &'static str,
    text: String,
    galley: std::sync::Arc<egui::Galley>,
}

fn cached_pill_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    id: egui::Id,
    text: &str,
    font: egui::FontId,
) -> std::sync::Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<CachedPillGalley>>(id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
        && hit.text == text
    {
        return std::sync::Arc::clone(&hit.galley);
    }
    let galley = painter.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            std::sync::Arc::new(CachedPillGalley {
                ppp_bits,
                lang,
                text: text.to_owned(),
                galley: std::sync::Arc::clone(&galley),
            }),
        );
    });
    galley
}

struct CachedHintGalley {
    ppp_bits: u32,
    lang: &'static str,
    max_hw_bits: u32,
    hint: String,
    galley: std::sync::Arc<egui::Galley>,
}

fn cached_overlay_hint_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    hint_key: &str,
    max_hw: f32,
) -> std::sync::Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let max_hw_bits = max_hw.to_bits();
    let id = egui::Id::unique("stage-overlay-hint-galley");
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<CachedHintGalley>>(id))
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
        && hit.max_hw_bits == max_hw_bits
        && hit.hint == hint_key
    {
        return std::sync::Arc::clone(&hit.galley);
    }
    let hint_lbl = format!(
        "{} · {}",
        t!("toast.overlay_menu_title"),
        t!("toast.overlay_menu_detail", keys = hint_key)
    );
    let mut hjob =
        egui::text::LayoutJob::simple_singleline(hint_lbl, theme::font(11.5), Color32::PLACEHOLDER);
    hjob.wrap = egui::text::TextWrapping::truncate_at_width(max_hw);
    let galley = painter.layout_job(hjob);
    ctx.data_mut(|d| {
        d.insert_temp(
            id,
            std::sync::Arc::new(CachedHintGalley {
                ppp_bits,
                lang,
                max_hw_bits,
                hint: hint_key.to_owned(),
                galley: std::sync::Arc::clone(&galley),
            }),
        );
    });
    galley
}

fn paint_stage_outer_backdrop(
    bg_painter: &egui::Painter,
    screen: Vec2,
    sr: Rect,
    backdrop: Color32,
) {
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
}

/// Paints a dark split-screen placeholder pane card inside `mapped` (shared between
/// `ShellUi`'s live stage backdrop and the Windows pre-handoff launching preview).
pub fn paint_stage_placeholder_card(
    painter: &egui::Painter,
    mapped: Rect,
    label: String,
    col: Color32,
    ease: f32,
) {
    let card = mapped.shrink(2.0);
    let fill = Color32::from_rgba_unmultiplied(16, 20, 30, (238.0 * ease).round() as u8);
    painter.rect_filled(card, 6.0, fill);
    painter.rect_stroke(
        card,
        6.0,
        Stroke::new(1.0, theme::line().gamma_multiply(ease)),
        StrokeKind::Inside,
    );
    let max_w = (card.width() - 16.0).max(20.0);
    let mut font_px = (card.height() * 0.065).clamp(10.0, 15.0);
    let mut gal = painter.layout_no_wrap(
        label.clone(),
        theme::strong(font_px),
        col.gamma_multiply(ease),
    );
    if gal.size().x > max_w {
        font_px = (font_px * (max_w / gal.size().x.max(1.0))).clamp(9.0, 15.0);
        gal = painter.layout(
            label,
            theme::strong(font_px),
            col.gamma_multiply(ease),
            max_w,
        );
    }
    let clipped = painter.with_clip_rect(card);
    clipped.galley(
        card.center() - gal.size() * 0.5,
        gal,
        col.gamma_multiply(ease),
    );
}

/// Paints the framed accent bezel glow around the live stage rectangle.
pub fn paint_stage_bezel(painter: &egui::Painter, stage: Rect, ease: f32) {
    painter.rect_stroke(
        stage.expand(4.0),
        CornerRadius::same(13),
        Stroke::new(3.0, ACCENT.gamma_multiply(0.18 * ease)),
        StrokeKind::Outside,
    );
    painter.rect_stroke(
        stage.expand(1.5),
        CornerRadius::same(10),
        Stroke::new(1.8, ACCENT.gamma_multiply(0.62 * ease)),
        StrokeKind::Outside,
    );
}

/// Paints the centered bottom status pill inside `stage` and returns its painted `Rect`.
pub fn paint_stage_status_pill(
    painter: &egui::Painter,
    stage: Rect,
    label: String,
    stroke_color: Color32,
    stroke_width: f32,
    ease: f32,
) -> Rect {
    let pill_bg = Color32::from_rgba_unmultiplied(18, 22, 32, (238.0 * ease).round() as u8);
    let text_col = TEXT.gamma_multiply(ease);
    let gal = painter.layout_no_wrap(label, theme::strong(12.5), text_col);
    let pr = Rect::from_center_size(
        pos2(stage.center().x, stage.bottom() - 28.0),
        gal.size() + vec2(28.0, 16.0),
    );
    peerparty_ui_kit::fx::shadow(painter, pr, 10.0, 18, 6, (110.0 * ease) as u8);
    painter.rect_filled(pr, 10.0, pill_bg);
    peerparty_ui_kit::fx::paint_top_hairline(painter, pr, 10.0, (26.0 * ease) as u8);
    painter.rect_stroke(
        pr,
        10.0,
        Stroke::new(stroke_width, stroke_color.gamma_multiply(ease)),
        StrokeKind::Inside,
    );
    painter.galley(pr.center() - gal.size() * 0.5, gal, text_col);
    pr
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
    let shapes = peerparty_gfx::render::cursor_shapes(tip, icon);
    if shapes.is_empty() {
        return;
    }
    let p = ctx.layer_painter(egui::LayerId::new(
        egui::Order::Debug,
        egui::Id::unique("shell-gpu-cursor"),
    ));
    p.extend(shapes);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pill_galley_cache_hits_and_invalidates_on_ppp_and_text() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test-pill-galley");
        let font = theme::strong(11.0);
        let mut first = None;
        let mut second = None;
        let mut other = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            first = Some(cached_pill_galley(
                ui.ctx(),
                ui.painter(),
                id,
                "M1",
                font.clone(),
            ));
            second = Some(cached_pill_galley(
                ui.ctx(),
                ui.painter(),
                id,
                "M1",
                font.clone(),
            ));
            other = Some(cached_pill_galley(
                ui.ctx(),
                ui.painter(),
                id,
                "M2",
                font.clone(),
            ));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(b), Some(c)) = (first.as_ref(), second.as_ref(), other.as_ref()) {
            assert!(std::sync::Arc::ptr_eq(a, b));
            assert!(!std::sync::Arc::ptr_eq(a, c));
        } else {
            panic!("expected cached pill galleys to be produced");
        }

        ctx.set_pixels_per_point(2.0);
        let mut scaled = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            scaled = Some(cached_pill_galley(
                ui.ctx(),
                ui.painter(),
                id,
                "M2",
                font.clone(),
            ));
        })
        .textures_delta
        .clear();
        if let (Some(c), Some(s)) = (other.as_ref(), scaled.as_ref()) {
            assert!(!std::sync::Arc::ptr_eq(c, s));
        } else {
            panic!("expected scaled pill galley to be produced");
        }
    }
}

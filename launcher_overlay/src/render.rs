use std::time::Instant;

use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2};

use super::*;
use peerparty_launcher_rt::store::Prefs;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::fx;
use peerparty_launcher_ui_kit::icons::{self, Glyph};
use peerparty_launcher_ui_kit::theme::{self, ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2};

impl Overlay {
    /// One frame of the full overlay. `screen` is the game's client area in points.
    pub fn frame(
        &mut self,
        ui: &mut egui::Ui,
        mut nav: Nav,
        prefs: &mut Prefs,
        out: &mut Vec<Cmd>,
    ) {
        let screen = ui.max_rect();
        // A pass egui runs again (`request_discard` below) is the same frame: its `nav`
        // was already acted on. egui doesn't hand that pass the mouse's events again, and
        // nothing here acts on a click in it either, should that change (a switch would
        // flip back).
        let replay = ui.ctx().current_pass_index() > 0;
        if replay {
            nav = Nav::default();
        }
        // Split screen's tab goes with the session's second player.
        if self.page == Page::SplitScreen && !self.split() {
            self.open(Page::Players, self.invite_mode());
        }
        // The rows are built once a frame, and again only when something this frame
        // changed them (another page opened, a row's action done).
        let mut rows = self.rows();
        self.follow(&rows);
        if self.sel_moved.is_some_and(|t| t.elapsed() < MOVED_HOLD) {
            nav.select = false;
            nav.second = false;
            nav.third = false;
        }
        // Left / right change the selected row's value when it has one, and switch pages
        // otherwise.
        if nav.left || nav.right {
            let changes = rows
                .get(self.sel)
                .is_some_and(|r| r.selectable && r.change.is_some());
            if !changes {
                nav.prev_tab |= nav.left;
                nav.next_tab |= nav.right;
                nav.left = false;
                nav.right = false;
            }
        }
        // Page switching and closing.
        let (page_before, mode_before) = (self.page.clone(), self.players_mode);
        let tabs = self.tabs();
        let tab_i = tabs.iter().position(|p| *p == self.page.tab()).unwrap_or(0);
        if nav.next_tab || nav.prev_tab {
            let n = tabs.len() as i32;
            let i = (tab_i as i32 + if nav.next_tab { 1 } else { -1 }).rem_euclid(n) as usize;
            self.open(tabs[i].clone(), false);
        }
        // The tab to highlight is the one switched to just now (frames are only drawn
        // on input, so a stale one would stay until the next button press).
        let tab_i = tabs.iter().position(|p| *p == self.page.tab()).unwrap_or(0);
        if nav.close {
            out.push(Cmd::Close);
        }
        if nav.back {
            match self.parent() {
                Some(p) => self.open(p, false),
                None => out.push(Cmd::Close),
            }
        }
        if self.page != page_before || self.players_mode != mode_before {
            rows = self.rows();
        }
        let selectable: Vec<usize> = rows
            .iter()
            .enumerate()
            .filter(|(_, r)| r.selectable)
            .map(|(i, _)| i)
            .collect();
        if !selectable.contains(&self.sel) {
            self.sel = selectable.first().copied().unwrap_or(0);
        }
        let pos = selectable.iter().position(|&i| i == self.sel).unwrap_or(0);
        if nav.down && pos + 1 < selectable.len() {
            self.sel = selectable[pos + 1];
            self.scroll_to_sel = true;
        }
        if nav.up && pos > 0 {
            self.sel = selectable[pos - 1];
            self.scroll_to_sel = true;
        }
        // What the buttons do is done before drawing, so this frame already shows it (a
        // new value, the page it opened): frames are only drawn on input.
        let mut nav_action = Action::None;
        if let Some(r) = rows.get(self.sel).filter(|r| r.selectable) {
            if nav.select {
                nav_action = r.main;
            } else if nav.second {
                nav_action = r.second;
            } else if nav.third {
                nav_action = r.third;
            } else if nav.left {
                nav_action = r.change.map(|c| c.0).unwrap_or(Action::None);
            } else if nav.right {
                nav_action = r.change.map(|c| c.1).unwrap_or(Action::None);
            }
        }
        let rows = if nav_action != Action::None {
            self.act(nav_action, prefs, out);
            let rows = self.rows();
            let selectable: Vec<usize> = rows
                .iter()
                .enumerate()
                .filter(|(_, r)| r.selectable)
                .map(|(i, _)| i)
                .collect();
            if !selectable.contains(&self.sel) {
                self.sel = selectable.first().copied().unwrap_or(0);
            }
            rows
        } else {
            rows
        };
        let sel_before = self.sel;
        let mut pending_action = Action::None;

        // The panel: a lit card over the dimmed game.
        let panel = panel_rect(screen);
        self.panel = Some(panel);
        // A click on the dimmed game around the panel closes the overlay.
        if !replay
            && ui.input(|i| {
                i.pointer.any_pressed()
                    && i.pointer.press_origin().is_some_and(|p| !panel.contains(p))
            })
        {
            out.push(Cmd::Close);
        }
        let painter = ui.painter().clone();
        if self.paints_background {
            painter.extend(background(panel));
        }
        let accent = self.player_accent();
        // Crisp player-colored top accent hairline + subtle glassmorphic rim.
        let bar_inset = 20.0f32.min(panel.width() * 0.12);
        let top_bar = Rect::from_min_size(
            Pos2::new(panel.left() + bar_inset, panel.top() + 1.0),
            Vec2::new((panel.width() - bar_inset * 2.0).max(0.0), 2.5),
        );
        if top_bar.width() > 8.0 {
            fx::glow(&painter, top_bar, 1.25, accent.gamma_multiply(0.38), 10.0);
            fx::gradient(
                &painter,
                top_bar,
                1.25,
                false,
                &[
                    (0.0, accent.gamma_multiply(0.25)),
                    (0.2, accent),
                    (0.8, theme::mix(accent, Color32::WHITE, 0.25)),
                    (1.0, accent.gamma_multiply(0.25)),
                ],
            );
        }
        painter.rect_stroke(
            panel,
            16.0,
            Stroke::new(1.0, theme::mix(theme::line_strong(), accent, 0.22)),
            egui::StrokeKind::Inside,
        );

        let narrow = panel.width() < 460.0;
        let inner = panel.shrink2(Vec2::new(
            if narrow { 16.0 } else { 26.0 },
            if narrow { 14.0 } else { 20.0 },
        ));
        // Header: the mark, the game, live status pill, and you.
        let mark_sz = if narrow { 32.0 } else { 38.0 };
        let mark =
            Rect::from_min_size(inner.left_top() + Vec2::new(0.0, 2.0), Vec2::splat(mark_sz));
        brand(&painter, mark);
        painter.text(
            mark.right_top() + Vec2::new(10.0, 0.0),
            Align2::LEFT_TOP,
            "PeerParty",
            theme::strong(if narrow { 11.0 } else { 12.0 }),
            ACCENT_HI,
        );

        let tel_text = telemetry_text(self.fps, self.frame_ms);
        let mon_label = self.monitor_label.as_deref().filter(|m| !m.is_empty());
        let show_pill = self.split()
            || self.can_open_full_menu
            || mon_label.is_some()
            || tel_text.is_some()
            || self.state.me_slot > 0;
        let mut pill_reserve = 0.0f32;
        if show_pill {
            let slot_lbl = format!("P{}", self.player_slot() + 1);
            let slot_g = painter.layout_no_wrap(slot_lbl, theme::strong(11.5), TEXT);
            let mon_g = mon_label
                .map(|m| painter.layout_no_wrap(m.to_string(), theme::strong(11.0), ACCENT_HI));
            let tel_g = tel_text.map(|t| painter.layout_no_wrap(t, theme::font(11.5), TEXT2));
            let mut content_w = 10.0 + 7.0 + 5.0 + slot_g.size().x;
            if let Some(mg) = &mon_g {
                content_w += 8.0 + 1.0 + 8.0 + mg.size().x;
            }
            if let Some(tg) = &tel_g {
                content_w += 8.0 + 1.0 + 8.0 + 6.0 + 5.0 + tg.size().x;
            }
            content_w += 10.0;
            let max_pill_w = (inner.width() - mark_sz - 76.0).max(84.0);
            let pill_w = content_w.min(max_pill_w);
            let pill_r = Rect::from_min_size(
                Pos2::new(inner.right() - pill_w, inner.top() + 1.0),
                Vec2::new(pill_w, 22.0),
            );
            painter.rect_filled(
                pill_r,
                CornerRadius::same(11),
                theme::CARD_HI.gamma_multiply(0.95),
            );
            let pill_hi = Rect::from_min_size(
                pill_r.min + Vec2::new(9.0, 1.0),
                Vec2::new((pill_r.width() - 18.0).max(0.0), 1.0),
            );
            painter.rect_filled(pill_hi, 0.5, Color32::from_white_alpha(24));
            painter.rect_stroke(
                pill_r,
                CornerRadius::same(11),
                Stroke::new(1.0, theme::mix(theme::line_strong(), accent, 0.35)),
                egui::StrokeKind::Inside,
            );
            let pp = painter.with_clip_rect(pill_r.shrink2(Vec2::new(2.0, 0.0)));
            let cy = pill_r.center().y;
            let mut px = pill_r.left() + 10.0;
            pp.circle_filled(Pos2::new(px + 3.5, cy), 3.5, accent);
            px += 12.0;
            let (sw, sh) = (slot_g.size().x, slot_g.size().y);
            pp.galley(Pos2::new(px, cy - sh / 2.0), slot_g, TEXT);
            px += sw;
            if let Some(mg) = mon_g {
                px += 8.0;
                pp.rect_filled(
                    Rect::from_min_size(Pos2::new(px, cy - 5.5), Vec2::new(1.0, 11.0)),
                    0.0,
                    theme::line_strong(),
                );
                px += 9.0;
                let (mw, mh) = (mg.size().x, mg.size().y);
                pp.galley(Pos2::new(px, cy - mh / 2.0), mg, ACCENT_HI);
                px += mw;
            }
            if let Some(tg) = tel_g {
                px += 8.0;
                pp.rect_filled(
                    Rect::from_min_size(Pos2::new(px, cy - 5.5), Vec2::new(1.0, 11.0)),
                    0.0,
                    theme::line_strong(),
                );
                px += 9.0;
                let health_col = telemetry_health_color(self.fps, self.frame_ms);
                pp.circle_filled(Pos2::new(px + 3.0, cy), 3.0, health_col);
                px += 11.0;
                let th = tg.size().y;
                pp.galley(Pos2::new(px, cy - th / 2.0), tg, TEXT2);
            }
            pill_reserve = pill_w + 10.0;
        }

        let mut me_reserve = 0.0f32;
        if !self.state.me.is_empty() && (!narrow || !show_pill) {
            let max_me_w = (inner.width() * 0.32).max(72.0);
            let mut mjob = egui::text::LayoutJob::simple_singleline(
                self.state.me.clone(),
                theme::strong(if narrow { 12.5 } else { 13.5 }),
                TEXT2,
            );
            mjob.wrap = egui::text::TextWrapping::truncate_at_width(max_me_w);
            let mg = painter.layout_job(mjob);
            let mw = mg.size().x;
            let mx = inner.right() - mw;
            let my = if show_pill {
                inner.top() + 34.0
            } else {
                inner.top() + 12.0
            };
            painter.galley(Pos2::new(mx, my - mg.size().y / 2.0), mg, TEXT2);
            Icon::Person.paint(&painter, Pos2::new(mx - 14.0, my), 13.0, DIM);
            me_reserve = mw + 28.0;
        }
        let title_x = mark.right() + 10.0;
        let title_reserve = if show_pill {
            me_reserve
        } else {
            me_reserve.max(pill_reserve)
        };
        let tw = (inner.right() - title_x - title_reserve - 8.0).max(72.0);
        let mut tjob = egui::text::LayoutJob::simple_singleline(
            self.game_name.clone(),
            theme::strong(if narrow { 17.5 } else { 20.0 }),
            TEXT,
        );
        tjob.wrap = egui::text::TextWrapping::truncate_at_width(tw);
        let title = painter.layout_job(tjob);
        let title_y = mark.top() + if narrow { 12.0 } else { 14.0 };
        painter
            .with_clip_rect(Rect::from_min_size(
                Pos2::new(title_x, title_y),
                Vec2::new(tw, 28.0),
            ))
            .galley(Pos2::new(title_x, title_y), title, TEXT);
        // Tabs, with LB / RB either side (tightened on narrow split-screen panes so tabs never clip).
        let style = self.glyph_style(prefs);
        let tabs_y = inner.top() + if narrow { 50.0 } else { 58.0 };
        let tab_metas: Vec<(&str, Option<(String, Color32)>, f32)> = tabs
            .iter()
            .map(|page| {
                let name = tab_name(page);
                let badge = match page {
                    Page::Players if !self.state.pending.is_empty() => {
                        Some((self.state.pending.len().to_string(), GOOD))
                    }
                    Page::Network if !self.problems().is_empty() => {
                        Some(("!".to_string(), theme::WARN))
                    }
                    _ => None,
                };
                let tw = painter
                    .layout_no_wrap(name.to_string(), theme::strong(14.0), TEXT)
                    .size()
                    .x;
                (name, badge, tw)
            })
            .collect();
        let full_tabs_w: f32 = 68.0
            + tab_metas
                .iter()
                .map(|(_, b, tw)| 44.0 + tw + if b.is_some() { 24.0 } else { 0.0 } + 6.0)
                .sum::<f32>();
        let tight_tabs = full_tabs_w > inner.width();
        let tab_pad = if tight_tabs { 30.0 } else { 44.0 };
        let tab_gap = if tight_tabs { 4.0 } else { 6.0 };
        let tab_painter = painter.with_clip_rect(Rect::from_min_size(
            Pos2::new(inner.left() - LIST_ROOM, tabs_y - 14.0),
            Vec2::new(inner.width() + LIST_ROOM * 2.0, 60.0),
        ));
        let mut x = inner.left();
        if !tight_tabs {
            icons::glyph(
                &tab_painter,
                Pos2::new(x + 13.0, tabs_y + 16.0),
                Glyph::Lb,
                style,
            );
            x += 34.0;
        }
        for (i, (page, (name, badge, tw))) in tabs.iter().zip(tab_metas).enumerate() {
            let w = tab_pad + tw + if badge.is_some() { 22.0 } else { 0.0 };
            let rr = Rect::from_min_size(Pos2::new(x, tabs_y), Vec2::new(w, 32.0));
            let current = i == tab_i;
            let resp = ui
                .interact(
                    rr.intersect(inner),
                    ui.scope_id().with(("tab", i)),
                    egui::Sense::click(),
                )
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let press = if resp.is_pointer_button_down_on() {
                0.6
            } else {
                0.0
            };
            let rr = rr.translate(Vec2::new(0.0, press));
            if current {
                fx::glow(&tab_painter, rr, 16.0, ACCENT.gamma_multiply(0.32), 12.0);
                fx::gradient(
                    &tab_painter,
                    rr,
                    16.0,
                    false,
                    &[
                        (0.0, ROW_SEL),
                        (1.0, theme::mix(ROW_SEL, theme::VIOLET, 0.32)),
                    ],
                );
                fx::gradient(
                    &tab_painter,
                    rr,
                    16.0,
                    true,
                    &[
                        (0.0, Color32::from_white_alpha(28)),
                        (0.55, Color32::TRANSPARENT),
                    ],
                );
                let top_hi = Rect::from_min_size(
                    rr.min + Vec2::new(14.0, 1.0),
                    Vec2::new((rr.width() - 28.0).max(0.0), 1.0),
                );
                tab_painter.rect_filled(top_hi, 0.5, Color32::from_white_alpha(46));
                tab_painter.rect_stroke(
                    rr,
                    16.0,
                    Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.55)),
                    egui::StrokeKind::Inside,
                );
                let bar_w = (rr.width() - 28.0).clamp(16.0, 44.0);
                let bar = Rect::from_center_size(
                    Pos2::new(rr.center().x, rr.bottom() - 2.0),
                    Vec2::new(bar_w, 2.5),
                );
                let tab_glow = theme::mix(ACCENT_HI, accent, 0.35);
                fx::glow(&tab_painter, bar, 1.25, tab_glow.gamma_multiply(0.70), 6.0);
                tab_painter.rect_filled(
                    bar,
                    1.25,
                    theme::mix(Color32::WHITE, accent, 0.18).gamma_multiply(0.92),
                );
            } else if resp.hovered() {
                tab_painter.rect_filled(rr, 16.0, theme::CARD_HI);
                tab_painter.rect_stroke(
                    rr,
                    16.0,
                    Stroke::new(1.0, theme::line_strong()),
                    egui::StrokeKind::Inside,
                );
            }
            let col = if current || resp.hovered() { TEXT } else { DIM };
            let icon_x = if tight_tabs {
                rr.left() + 14.0
            } else {
                rr.left() + 20.0
            };
            let label_x = if tight_tabs {
                rr.left() + 26.0
            } else {
                rr.left() + 34.0
            };
            tab_icon(page).paint(&tab_painter, Pos2::new(icon_x, rr.center().y), 14.0, col);
            tab_painter.text(
                Pos2::new(label_x, rr.center().y),
                Align2::LEFT_CENTER,
                name,
                theme::strong(14.0),
                col,
            );
            if let Some((b, c)) = badge {
                let bc = Pos2::new(rr.right() - 14.0, rr.center().y);
                tab_painter.circle_filled(bc, 9.0, c);
                tab_painter.text(
                    bc,
                    Align2::CENTER_CENTER,
                    b,
                    theme::strong(11.0),
                    Color32::BLACK,
                );
            }
            if resp.clicked() && !replay {
                self.open(page.clone(), false);
            }
            x += w + tab_gap;
        }
        if !tight_tabs {
            icons::glyph(
                &tab_painter,
                Pos2::new(x + 13.0, tabs_y + 16.0),
                Glyph::Rb,
                style,
            );
        }
        // A sub-page says where it is, and a click there goes back; Players says which
        // lobby the game is in.
        let mut top = tabs_y + 46.0;
        let crumb = match &self.page {
            Page::Profile(_) => Some(t!("overlay.crumb_player")),
            Page::Details => Some(t!("overlay.details_title")),
            _ => None,
        };
        if let Some(c) = crumb {
            let cw = painter
                .layout_no_wrap(c.to_string(), theme::strong(13.0), TEXT2)
                .size()
                .x;
            let hit = Rect::from_min_max(
                Pos2::new(inner.left() - 4.0, top - 2.0),
                Pos2::new(
                    (inner.left() + 22.0 + cw + 10.0).min(inner.right()),
                    top + 20.0,
                ),
            );
            let cresp = ui
                .interact(hit, ui.scope_id().with("crumb"), egui::Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            if cresp.hovered() {
                painter.rect_filled(hit, 6.0, theme::CARD_HI);
                painter.rect_stroke(
                    hit,
                    6.0,
                    Stroke::new(1.0, theme::line_strong()),
                    egui::StrokeKind::Inside,
                );
            }
            Icon::Back.paint(
                &painter,
                Pos2::new(inner.left() + 8.0, top + 9.0),
                12.0,
                if cresp.hovered() { TEXT } else { DIM },
            );
            painter.text(
                Pos2::new(inner.left() + 22.0, top + 9.0),
                Align2::LEFT_CENTER,
                c,
                theme::strong(13.0),
                if cresp.hovered() { TEXT } else { TEXT2 },
            );
            if cresp.clicked() && !replay {
                if let Some(parent) = self.parent() {
                    self.open(parent, false);
                    ui.ctx().request_discard("the overlay went back");
                }
            }
            top += 24.0;
        } else if let Some(c) = self.caption() {
            Icon::Gamepad.paint(
                &painter,
                Pos2::new(inner.left() + 8.0, top + 9.0),
                12.0,
                DIM,
            );
            painter.text(
                Pos2::new(inner.left() + 22.0, top + 9.0),
                Align2::LEFT_CENTER,
                c,
                theme::font(13.0),
                DIM,
            );
            top += 24.0;
        }

        // Rows. The scroll area reaches into the panel's margin, with that room inside
        // it, so the selected row's glow isn't cut off at its edges.
        let list = Rect::from_min_max(
            Pos2::new(inner.left() - LIST_ROOM, top),
            Pos2::new(inner.right() + LIST_ROOM, inner.bottom() - 36.0),
        );
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
        let scroll_to = std::mem::take(&mut self.scroll_to_sel);
        peerparty_launcher_ui_kit::widgets::vscroll()
            .auto_shrink([false, false])
            .show(&mut child, |ui| {
                egui::Frame::new()
                    .inner_margin(egui::Margin {
                        left: LIST_ROOM as i8,
                        right: LIST_ROOM as i8,
                        top: 6,
                        bottom: 8,
                    })
                    .show(ui, |ui| {
                        for (i, row) in rows.iter().enumerate() {
                            if row.header {
                                let hw = (ui.available_width() - 8.0).max(80.0);
                                let hg = ui.painter().layout(
                                    row.title.to_uppercase(),
                                    theme::strong(11.5),
                                    theme::TEXT3,
                                    hw,
                                );
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), (hg.size().y + 14.0).max(28.0)),
                                    egui::Sense::hover(),
                                );
                                ui.painter().galley(
                                    Pos2::new(rect.left() + 4.0, rect.bottom() - hg.size().y - 6.0),
                                    hg,
                                    theme::TEXT3,
                                );
                                continue;
                            }
                            if row.note {
                                let nw = (ui.available_width() - 8.0).max(80.0);
                                let ng = ui.painter().layout(
                                    row.title.clone(),
                                    theme::font(12.0),
                                    theme::TEXT3,
                                    nw,
                                );
                                let (rect, _) = ui.allocate_exact_size(
                                    Vec2::new(ui.available_width(), (ng.size().y + 14.0).max(30.0)),
                                    egui::Sense::hover(),
                                );
                                ui.painter().galley(
                                    Pos2::new(
                                        rect.left() + 4.0,
                                        rect.center().y - ng.size().y / 2.0,
                                    ),
                                    ng,
                                    theme::TEXT3,
                                );
                                continue;
                            }
                            // Pre-measure the actual right-side controls (buttons, switch, or value)
                            // so 1-button IP rows never get clipped early and 3-button rows never paint
                            // over text (stacking buttons below the text on narrow split-screen panes).
                            let width = ui.available_width();
                            let text_x = if row.icon.is_some() { 57.0 } else { 16.0 };
                            let selected = row.selectable && i == self.sel;
                            let mut btns: Vec<(Action, &str, Glyph, f32)> = Vec::new();
                            let right_w = if !row.value.is_empty() {
                                if row.main == Action::ToggleGameAudioMute {
                                    let vw = ui
                                        .painter()
                                        .layout_no_wrap(
                                            row.value.clone(),
                                            theme::strong(12.5),
                                            TEXT,
                                        )
                                        .size()
                                        .x;
                                    vw + 42.0
                                } else if row.is_on() || row.value == t!("common.off") {
                                    58.0 + if row.change.is_some() { 10.0 } else { 0.0 }
                                } else {
                                    let vw = ui
                                        .painter()
                                        .layout_no_wrap(
                                            row.value.clone(),
                                            theme::strong(14.5),
                                            TEXT,
                                        )
                                        .size()
                                        .x;
                                    vw + 22.0 + if row.change.is_some() { 26.0 } else { 0.0 }
                                }
                            } else if row.selectable {
                                let mut total = 0.0f32;
                                for (action, label, g) in [
                                    (row.third, row.third_label, Glyph::North),
                                    (row.second, row.second_label, Glyph::West),
                                    (row.main, row.main_label, Glyph::South),
                                ] {
                                    if action == Action::None || label.is_empty() {
                                        continue;
                                    }
                                    let text_w = ui
                                        .painter()
                                        .layout_no_wrap(
                                            label.to_string(),
                                            theme::strong(13.0),
                                            TEXT,
                                        )
                                        .size()
                                        .x;
                                    let w = text_w + if selected { 42.0 } else { 26.0 };
                                    if total > 0.0 {
                                        total += 8.0;
                                    }
                                    total += w;
                                    btns.push((action, label, g, w));
                                }
                                if total > 0.0 { total + 18.0 } else { 0.0 }
                            } else {
                                0.0
                            };
                            let stack_btns =
                                !btns.is_empty() && (width - text_x - right_w - 8.0) < 130.0;
                            let tw = if stack_btns {
                                (width - text_x - 16.0).max(80.0)
                            } else {
                                (width - text_x - right_w - 8.0).max(80.0)
                            };
                            let detail = (!row.detail.is_empty()).then(|| {
                                let mut job = egui::text::LayoutJob::simple(
                                    row.detail.clone(),
                                    theme::font(12.5),
                                    DIM,
                                    tw,
                                );
                                job.wrap.max_rows = 5;
                                job.wrap.overflow_character = Some('…');
                                ui.painter().layout_job(job)
                            });
                            let line = 17.0;
                            let base_h = match &detail {
                                None => 44.0,
                                Some(d) => 60.0 + (d.size().y - line).max(0.0),
                            };
                            let h = if stack_btns { base_h + 36.0 } else { base_h };
                            let (rect, resp) = ui.allocate_exact_size(
                                Vec2::new(ui.available_width(), h),
                                if row.selectable {
                                    egui::Sense::click()
                                } else {
                                    egui::Sense::hover()
                                },
                            );
                            let resp = if row.selectable {
                                resp.on_hover_cursor(egui::CursorIcon::PointingHand)
                            } else {
                                resp
                            };
                            if row.selectable
                                && resp.hovered()
                                && resp.ctx.input(|inp| inp.pointer.delta() != Vec2::ZERO)
                            {
                                self.sel = i;
                            }
                            let p = ui.painter();
                            let body = rect.shrink2(Vec2::new(0.0, 2.5));
                            let tone = match row.tone {
                                Tone::Warn => theme::WARN,
                                Tone::Good => GOOD,
                                Tone::Plain => ACCENT_HI,
                            };
                            if selected {
                                fx::glow(p, body, 11.0, ACCENT.gamma_multiply(0.30), 12.0);
                                fx::gradient(
                                    p,
                                    body,
                                    11.0,
                                    false,
                                    &[(0.0, ROW_SEL), (1.0, theme::mix(ROW, ROW_SEL, 0.45))],
                                );
                                fx::gradient(
                                    p,
                                    body,
                                    11.0,
                                    true,
                                    &[
                                        (0.0, Color32::from_white_alpha(22)),
                                        (0.5, Color32::TRANSPARENT),
                                    ],
                                );
                                let top_hi = Rect::from_min_size(
                                    body.min + Vec2::new(11.0, 1.0),
                                    Vec2::new((body.width() - 22.0).max(0.0), 1.0),
                                );
                                p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(38));
                                if row.tone != Tone::Warn {
                                    p.rect_stroke(
                                        body,
                                        11.0,
                                        Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.5)),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                                let bar = Rect::from_min_size(
                                    Pos2::new(body.left() + 1.0, body.center().y - 12.0),
                                    Vec2::new(3.0, 24.0),
                                );
                                fx::glow(p, bar, 1.5, ACCENT_HI.gamma_multiply(0.8), 8.0);
                                p.rect_filled(bar, 1.5, Color32::WHITE);
                            } else if row.selectable {
                                p.rect_filled(
                                    body,
                                    11.0,
                                    if resp.hovered() { theme::CARD_HI } else { ROW },
                                );
                                if row.tone != Tone::Warn {
                                    p.rect_stroke(
                                        body,
                                        11.0,
                                        Stroke::new(
                                            1.0,
                                            if resp.hovered() {
                                                theme::line_strong()
                                            } else {
                                                theme::line()
                                            },
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                }
                            } else if row.tone == Tone::Warn {
                                p.rect_filled(body, 11.0, theme::WARN.gamma_multiply(0.08));
                                let top_hi = Rect::from_min_size(
                                    body.min + Vec2::new(11.0, 1.0),
                                    Vec2::new((body.width() - 22.0).max(0.0), 1.0),
                                );
                                p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(20));
                            }
                            if row.tone == Tone::Warn {
                                p.rect_stroke(
                                    body,
                                    11.0,
                                    Stroke::new(1.0, theme::WARN.gamma_multiply(0.45)),
                                    egui::StrokeKind::Inside,
                                );
                            }
                            let text_center_y = rect.top() + base_h / 2.0;
                            let mut tx = rect.left() + 16.0;
                            if let Some(icon) = row.icon {
                                let tile = Rect::from_center_size(
                                    Pos2::new(rect.left() + 30.0, text_center_y),
                                    Vec2::splat(30.0),
                                );
                                let c = if row.tone == Tone::Plain && !selected {
                                    DIM
                                } else {
                                    tone
                                };
                                p.rect_filled(
                                    tile,
                                    9.0,
                                    c.gamma_multiply(if selected { 0.32 } else { 0.16 }),
                                );
                                let tile_hi = Rect::from_min_size(
                                    tile.min + Vec2::new(8.0, 1.0),
                                    Vec2::new((tile.width() - 16.0).max(0.0), 1.0),
                                );
                                p.rect_filled(
                                    tile_hi,
                                    0.5,
                                    Color32::from_white_alpha(if selected { 44 } else { 22 }),
                                );
                                p.rect_stroke(
                                    tile,
                                    9.0,
                                    Stroke::new(
                                        1.0,
                                        c.gamma_multiply(if selected { 0.55 } else { 0.28 }),
                                    ),
                                    egui::StrokeKind::Inside,
                                );
                                icon.paint(
                                    p,
                                    tile.center(),
                                    15.0,
                                    theme::mix(c, Color32::WHITE, 0.3),
                                );
                                tx = tile.right() + 12.0;
                            }
                            // The text stops short of the buttons or value on the right (with ellipsis if needed).
                            let title_y = if row.detail.is_empty() {
                                text_center_y
                            } else {
                                rect.top() + 21.0
                            };
                            let tcol = if row.selectable || row.tone != Tone::Plain {
                                TEXT
                            } else {
                                TEXT2
                            };
                            let mut tjob = egui::text::LayoutJob::simple_singleline(
                                row.title.clone(),
                                theme::strong(15.5),
                                tcol,
                            );
                            tjob.wrap = egui::text::TextWrapping::truncate_at_width(tw);
                            let tg = p.layout_job(tjob);
                            p.with_clip_rect(Rect::from_min_size(
                                Pos2::new(tx, rect.top()),
                                Vec2::new(tw, base_h),
                            ))
                            .galley(
                                Pos2::new(tx, title_y - tg.size().y / 2.0),
                                tg,
                                tcol,
                            );
                            if let Some(dg) = detail {
                                p.galley(Pos2::new(tx, rect.top() + 33.0), dg, DIM);
                            }
                            let mut rx = rect.right() - 14.0;
                            if !row.value.is_empty() {
                                if row.change.is_some() {
                                    // Room for the right arrow.
                                    rx -= 10.0;
                                }
                                if row.main == Action::ToggleGameAudioMute {
                                    // Sleek accent / muted status pill for per-pane game audio.
                                    let pill_col =
                                        if self.audio_muted { theme::WARN } else { GOOD };
                                    let text_col = if selected {
                                        TEXT
                                    } else {
                                        theme::mix(pill_col, TEXT, 0.45)
                                    };
                                    let vg = p.layout_no_wrap(
                                        row.value.clone(),
                                        theme::strong(12.5),
                                        text_col,
                                    );
                                    let (vw, vh) = (vg.size().x, vg.size().y);
                                    let pw = vw + 28.0;
                                    let pr = Rect::from_min_size(
                                        Pos2::new(rx - pw, rect.center().y - 12.0),
                                        Vec2::new(pw, 24.0),
                                    );
                                    p.rect_filled(
                                        pr,
                                        CornerRadius::same(12),
                                        pill_col.gamma_multiply(if selected { 0.28 } else { 0.16 }),
                                    );
                                    p.rect_stroke(
                                        pr,
                                        CornerRadius::same(12),
                                        Stroke::new(
                                            1.0,
                                            pill_col.gamma_multiply(if selected {
                                                0.85
                                            } else {
                                                0.48
                                            }),
                                        ),
                                        egui::StrokeKind::Inside,
                                    );
                                    p.circle_filled(
                                        Pos2::new(pr.left() + 11.0, pr.center().y),
                                        3.2,
                                        pill_col,
                                    );
                                    p.galley(
                                        Pos2::new(pr.left() + 19.0, pr.center().y - vh / 2.0),
                                        vg,
                                        text_col,
                                    );
                                } else if row.is_on() || row.value == t!("common.off") {
                                    // A switch, drawn as one (shared with launcher/src/ui/widgets.rs).
                                    let on = row.is_on();
                                    let sw = Rect::from_min_size(
                                        Pos2::new(rx - 40.0, rect.center().y - 11.0),
                                        Vec2::new(40.0, 22.0),
                                    );
                                    peerparty_launcher_ui_kit::shared::paint_switch(
                                        p,
                                        sw,
                                        if on { 1.0 } else { 0.0 },
                                        selected,
                                        true,
                                    );
                                } else {
                                    let g = p.text(
                                        Pos2::new(rx, rect.center().y),
                                        Align2::RIGHT_CENTER,
                                        &row.value,
                                        theme::strong(14.5),
                                        TEXT,
                                    );
                                    if selected && row.change.is_some() {
                                        arrow(p, Pos2::new(g.left() - 10.0, rect.center().y), -1.0);
                                        arrow(p, Pos2::new(g.right() + 10.0, rect.center().y), 1.0);
                                    }
                                }
                            } else if row.selectable {
                                // Buttons on the right (or on a second row when narrow), A's leftmost:
                                // clickable, with their controller glyph on the selected row only.
                                let btn_cy = if stack_btns {
                                    rect.bottom() - 21.0
                                } else {
                                    rect.center().y
                                };
                                for (action, label, g, w) in btns {
                                    let br = Rect::from_min_size(
                                        Pos2::new(rx - w, btn_cy - 15.0),
                                        Vec2::new(w, 30.0),
                                    );
                                    let bresp = ui
                                        .interact(
                                            br,
                                            ui.scope_id().with(("btn", i, label)),
                                            egui::Sense::click(),
                                        )
                                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                                    let bpress = if bresp.is_pointer_button_down_on() {
                                        0.6
                                    } else {
                                        0.0
                                    };
                                    let br = br.translate(Vec2::new(0.0, bpress));
                                    let p = ui.painter();
                                    let fill = if bresp.hovered() {
                                        theme::mix(ACCENT, ACCENT_HI, 0.25)
                                    } else if selected {
                                        Color32::from_white_alpha(30)
                                    } else {
                                        Color32::from_white_alpha(14)
                                    };
                                    p.rect_filled(br, 15.0, fill);
                                    let b_hi = Rect::from_min_size(
                                        br.min + Vec2::new(12.0, 1.0),
                                        Vec2::new((br.width() - 24.0).max(0.0), 1.0),
                                    );
                                    p.rect_filled(
                                        b_hi,
                                        0.5,
                                        Color32::from_white_alpha(if bresp.hovered() {
                                            54
                                        } else if selected {
                                            30
                                        } else {
                                            14
                                        }),
                                    );
                                    let b_stroke = if bresp.hovered() {
                                        ACCENT_HI.gamma_multiply(0.75)
                                    } else if selected {
                                        Color32::from_white_alpha(36)
                                    } else {
                                        theme::line()
                                    };
                                    p.rect_stroke(
                                        br,
                                        15.0,
                                        Stroke::new(1.0, b_stroke),
                                        egui::StrokeKind::Inside,
                                    );
                                    if selected {
                                        icons::glyph(
                                            p,
                                            Pos2::new(br.left() + 16.0, br.center().y),
                                            g,
                                            style,
                                        );
                                        p.text(
                                            Pos2::new(br.left() + 30.0, br.center().y),
                                            Align2::LEFT_CENTER,
                                            label,
                                            theme::strong(13.0),
                                            TEXT,
                                        );
                                    } else {
                                        p.text(
                                            br.center(),
                                            Align2::CENTER_CENTER,
                                            label,
                                            theme::strong(13.0),
                                            if bresp.hovered() { TEXT } else { TEXT2 },
                                        );
                                    }
                                    if bresp.clicked() && !replay {
                                        pending_action = action;
                                    }
                                    rx = br.left() - 8.0;
                                }
                            }
                            if resp.clicked()
                                && !replay
                                && row.selectable
                                && pending_action == Action::None
                            {
                                self.sel = i;
                                pending_action = row.main;
                            }
                            if selected && scroll_to {
                                ui.scroll_to_rect(rect, None);
                            }
                        }
                    });
            });

        // Footer: what the buttons do on the selected row (only the ones that do
        // something there), and Back.
        let fy = inner.bottom() - 10.0;
        painter.rect_filled(
            Rect::from_min_size(
                Pos2::new(inner.left(), fy - 22.0),
                Vec2::new(inner.width(), 1.0),
            ),
            0.0,
            theme::line(),
        );
        let cur = rows.get(self.sel).filter(|r| r.selectable);
        let mut hints: Vec<(Glyph, &str)> = Vec::new();
        if let Some(r) = cur {
            if r.main != Action::None {
                hints.push((
                    Glyph::South,
                    if r.main_label.is_empty() {
                        t!("hint.select")
                    } else {
                        r.main_label
                    },
                ));
            }
            if r.second != Action::None && !r.second_label.is_empty() {
                hints.push((Glyph::West, r.second_label));
            }
            if r.third != Action::None && !r.third_label.is_empty() {
                hints.push((Glyph::North, r.third_label));
            }
        }
        hints.push((
            Glyph::East,
            if self.parent().is_some() {
                t!("hint.back")
            } else {
                t!("overlay.close")
            },
        ));
        let close_txt = t!("overlay.to_close", keys = self.hotkey_hint);
        let close_w = painter
            .layout_no_wrap(close_txt.clone(), theme::font(12.0), DIM)
            .size()
            .x;
        let hints_w: f32 = hints
            .iter()
            .map(|(g, lbl)| {
                icons::glyph_width(*g)
                    + 6.0
                    + painter
                        .layout_no_wrap((*lbl).to_string(), theme::font(12.5), DIM)
                        .size()
                        .x
                    + 16.0
            })
            .sum();
        let show_close = hints_w + close_w + 12.0 <= inner.width();
        let footer_clip = Rect::from_min_max(
            Pos2::new(inner.left(), fy - 16.0),
            Pos2::new(
                if show_close {
                    inner.right() - close_w - 8.0
                } else {
                    inner.right()
                },
                fy + 16.0,
            ),
        );
        icons::hints(
            &painter.with_clip_rect(footer_clip),
            Pos2::new(inner.left(), fy),
            &hints,
            style,
            DIM,
        );
        if show_close {
            painter.text(
                Pos2::new(inner.right(), fy),
                Align2::RIGHT_CENTER,
                close_txt,
                theme::font(12.0),
                DIM,
            );
        }
        // Messages under the panel (clamped inside the viewport on short split-screen panes),
        // each on a dark plate of its own so it reads over any game.
        let mut plates: Vec<(&str, f32, Color32, Color32)> = Vec::new();
        if let Some((text, until)) = &self.notice {
            if *until > Instant::now() {
                plates.push((text.as_str(), 15.0, TEXT, ACCENT_HI));
            }
        }
        if let Some(tip) = &self.tip {
            plates.push((tip.as_str(), 13.0, TEXT, theme::WARN));
        }
        if !plates.is_empty() {
            let pad_l = 18.0;
            let pad_r = 16.0;
            let pad_y = 9.0;
            let max_text_w = (panel.width() - pad_l - pad_r - 8.0).max(120.0);
            let laid: Vec<_> = plates
                .iter()
                .map(|(text, size, color, bar)| {
                    let g =
                        painter.layout((*text).to_string(), theme::font(*size), *color, max_text_w);
                    (g, *color, *bar)
                })
                .collect();
            let total_h: f32 = laid
                .iter()
                .map(|(g, _, _)| g.size().y + pad_y * 2.0)
                .sum::<f32>()
                + 8.0 * (laid.len().saturating_sub(1) as f32);
            let mut y = (panel.bottom() + 14.0)
                .min((screen.bottom() - total_h - 8.0).max(screen.top() + 8.0));
            for (galley, color, bar) in laid {
                let sz = Vec2::new(
                    galley.size().x + pad_l + pad_r,
                    galley.size().y + pad_y * 2.0,
                );
                let r = Rect::from_min_size(Pos2::new(panel.center().x - sz.x / 2.0, y), sz);
                fx::shadow(&painter, r, 10.0, 18, 6, 120);
                fx::glow(&painter, r, 10.0, bar.gamma_multiply(0.16), 12.0);
                painter.rect_filled(
                    r,
                    CornerRadius::same(10),
                    Color32::from_rgba_unmultiplied(24, 27, 34, 242),
                );
                let accent_bar = Rect::from_min_size(
                    r.left_top() + Vec2::new(1.0, 8.0),
                    Vec2::new(3.0, (r.height() - 16.0).max(8.0)),
                );
                painter.rect_filled(accent_bar, 1.5, bar);
                let top_hi = Rect::from_min_size(
                    r.left_top() + Vec2::new(10.0, 1.0),
                    Vec2::new((r.width() - 20.0).max(0.0), 1.0),
                );
                painter.rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
                painter.rect_stroke(
                    r,
                    CornerRadius::same(10),
                    Stroke::new(1.0, theme::line_strong()),
                    egui::StrokeKind::Inside,
                );
                painter.galley(r.min + Vec2::new(pad_l, pad_y), galley, color);
                y = r.bottom() + 8.0;
            }
        }
        self.sel_key = rows.get(self.sel).filter(|r| r.selectable).map(Row::key);
        if pending_action != Action::None {
            self.act(pending_action, prefs, out);
        }
        // A click or the pointer changed something: egui runs the frame again at once so
        // it shows (the next input may be a while away).
        if pending_action != Action::None || self.sel != sel_before {
            ui.ctx().request_discard("the overlay changed");
        }
    }

    /// The panel's last rectangle in pixels (x, y, w, h).
    pub fn panel_px(&self, ppp: f32) -> Option<[u32; 4]> {
        let p = self.panel?;
        let r = Rect::from_min_max(
            Pos2::new(p.min.x - 30.0, p.min.y - 30.0),
            Pos2::new(p.max.x + 30.0, p.max.y + 38.0),
        );
        Some([
            (r.min.x * ppp).max(0.0) as u32,
            (r.min.y * ppp).max(0.0) as u32,
            (r.width() * ppp) as u32,
            (r.height() * ppp) as u32,
        ])
    }

    /// The notifications showing now (the ones over go): what they say.
    pub fn toast_list(&mut self) -> Vec<(String, String)> {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        self.toasts
            .iter()
            .map(|t| (t.title.clone(), t.detail.clone()))
            .collect()
    }

    /// The corner notifications, drawn alone while the overlay is closed. Returns their
    /// area in points (what the host needs to show).
    pub fn toasts_frame(&mut self, ui: &mut egui::Ui) -> Option<Rect> {
        let now = Instant::now();
        self.toasts.retain(|t| t.until > now);
        if self.toasts.is_empty() {
            return None;
        }
        let screen = ui.max_rect();
        // As wide as fits a narrow pane (a quarter of a small screen).
        let w = 360.0f32.min(screen.width() - 40.0).max(160.0);
        let painter = ui.painter();
        let mut y = screen.top() + 28.0;
        let mut area = Rect::NOTHING;
        let right = if screen.width() < w + 56.0 {
            20.0
        } else {
            28.0
        };
        for t in &self.toasts {
            // A pane too short for the next one: the newest showing are enough.
            if y > screen.bottom() - 60.0 {
                break;
            }
            let mut djob =
                egui::text::LayoutJob::simple(t.detail.clone(), theme::font(12.5), DIM, w - 68.0);
            djob.wrap.max_rows = 3;
            let dg = painter.layout_job(djob);
            let h = 46.0 + dg.size().y;
            let r = Rect::from_min_size(Pos2::new(screen.right() - w - right, y), Vec2::new(w, h));
            fx::glow(painter, r, 12.0, ACCENT.gamma_multiply(0.22), 16.0);
            fx::gradient(
                painter,
                r,
                12.0,
                true,
                &[
                    (0.0, Color32::from_rgba_unmultiplied(32, 36, 47, 246)),
                    (1.0, Color32::from_rgba_unmultiplied(22, 24, 31, 246)),
                ],
            );
            // Crisp left accent bar + subtle top specular highlight.
            let accent_bar = Rect::from_min_size(
                r.left_top() + Vec2::new(1.0, 10.0),
                Vec2::new(3.0, (h - 20.0).max(8.0)),
            );
            painter.rect_filled(accent_bar, 1.5, ACCENT_HI);
            let top_hi = Rect::from_min_size(
                r.left_top() + Vec2::new(12.0, 1.0),
                Vec2::new((w - 24.0).max(0.0), 1.0),
            );
            painter.rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
            painter.rect_stroke(
                r,
                12.0,
                Stroke::new(1.0, theme::line_strong()),
                egui::StrokeKind::Inside,
            );
            let tile = Rect::from_min_size(r.left_top() + Vec2::new(16.0, 14.0), Vec2::splat(28.0));
            peerparty_launcher_ui_kit::shared::brand_mark(painter, tile);
            let tw = (w - 68.0).max(40.0);
            let mut tjob = egui::text::LayoutJob::simple_singleline(
                t.title.clone(),
                theme::strong(15.0),
                TEXT,
            );
            tjob.wrap = egui::text::TextWrapping::truncate_at_width(tw);
            let tg = painter.layout_job(tjob);
            painter
                .with_clip_rect(Rect::from_min_size(
                    Pos2::new(tile.right() + 12.0, r.top() + 12.0),
                    Vec2::new(tw, 24.0),
                ))
                .galley(Pos2::new(tile.right() + 12.0, r.top() + 15.0), tg, TEXT);
            painter.galley(Pos2::new(tile.right() + 12.0, r.top() + 37.0), dg, DIM);
            area = area.union(r.expand(18.0));
            y += h + 10.0;
        }
        Some(area)
    }
}

/// Where the panel goes on a screen (both in points).
pub fn panel_rect(screen: Rect) -> Rect {
    let size = Vec2::new(
        (screen.width() * 0.62).clamp(540.0, 920.0),
        (screen.height() * 0.8).clamp(400.0, 700.0),
    );
    // Never bigger than the screen (a split-screen player's small pane): cut off, its
    // footer and Close would be out of reach.
    Rect::from_center_size(screen.center(), size.min(screen.size()))
}

/// The panel's background: its light, gradient and edge. The same every frame, so the
/// host draws it once and keeps it (its lights alone would cost most of a frame).
pub fn background(panel: Rect) -> Vec<egui::Shape> {
    let r = 16.0;
    let top_hi = Rect::from_min_size(
        panel.min + Vec2::new(r, 1.0),
        Vec2::new((panel.width() - 2.0 * r).max(0.0), 1.0),
    );
    vec![
        egui::Shadow {
            offset: [0, 10],
            blur: 24,
            spread: 0,
            color: Color32::from_black_alpha(130),
        }
        .as_shape(panel, r)
        .into(),
        fx::glow_shape(panel, r, ACCENT.gamma_multiply(0.14), 28.0),
        fx::gradient_shape(panel, r, true, &[(0.0, PANEL_TOP), (1.0, PANEL)]),
        fx::spotlight_shape(
            panel,
            r,
            Pos2::new(panel.left() + panel.width() * 0.3, panel.top() + 2.0),
            panel.width() * 0.7,
            ACCENT.gamma_multiply(0.10),
        ),
        egui::Shape::rect_filled(top_hi, 0.5, Color32::from_white_alpha(28)),
        egui::Shape::rect_stroke(
            panel,
            r,
            Stroke::new(1.0, theme::line_strong()),
            egui::StrokeKind::Inside,
        ),
    ]
}

/// Health indicator color for live per-copy FPS / frame-time telemetry:
/// green (>=55 fps or <=18 ms), amber (30-54 fps or <=33.4 ms), red (<30 fps).
pub(crate) fn telemetry_health_color(fps: Option<f32>, frame_ms: Option<f32>) -> Color32 {
    if let Some(f) = fps {
        if f >= 55.0 {
            GOOD
        } else if f >= 30.0 {
            theme::WARN
        } else {
            theme::BAD
        }
    } else if let Some(ms) = frame_ms {
        if ms <= 18.0 {
            GOOD
        } else if ms <= 33.4 {
            theme::WARN
        } else {
            theme::BAD
        }
    } else {
        theme::TEXT3
    }
}

/// Formatted live telemetry string for the header status pill (e.g. `"60 FPS · 16.6 ms"`).
pub(crate) fn telemetry_text(fps: Option<f32>, frame_ms: Option<f32>) -> Option<String> {
    match (fps, frame_ms) {
        (Some(f), Some(ms)) => Some(format!("{:.0} FPS · {:.1} ms", f.max(0.0), ms.max(0.0))),
        (Some(f), None) => Some(format!("{:.0} FPS", f.max(0.0))),
        (None, Some(ms)) => Some(format!("{:.1} ms", ms.max(0.0))),
        (None, None) => None,
    }
}

/// PeerParty's 3-node brand mark (shared with the launcher window).
pub(super) fn brand(p: &egui::Painter, r: Rect) {
    peerparty_launcher_ui_kit::shared::brand_mark(p, r);
}

pub fn sdk_label(s: &str) -> &str {
    match s {
        "Eos" => "Epic Online Services",
        "Steam" => "Steam",
        "Party" => "PlayFab Party",
        "PlayFab" => "PlayFab",
        "PfLobby" => "PlayFab Lobby",
        "Galaxy" => "GOG Galaxy",
        "Ugs" => "Unity Gaming Services",
        "RallyHere" => "RallyHere",
        other => other,
    }
}

/// The service a lobby belongs to, from its namespace ("steam.lobby").
pub fn lobby_kind(ns: &str) -> Option<&'static str> {
    Some(match ns.split('.').next().unwrap_or_default() {
        "steam" => "Steam",
        "eos" => "Epic Online Services",
        "playfab" | "party" => "PlayFab",
        "galaxy" => "GOG Galaxy",
        "ugs" => "Unity",
        "rallyhere" => "RallyHere",
        _ => return None,
    })
}

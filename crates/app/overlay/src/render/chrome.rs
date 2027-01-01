use std::time::Instant;

use egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2};

use super::{FrameCtx, telemetry_health_color, telemetry_text};
use crate::{Action, DIM, Icon, LIST_ROOM, Overlay, Page, ROW_SEL, Row, TEXT, tab_icon, tab_name};
use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::{self, Glyph};
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, GOOD, TEXT2};

impl Overlay {
    pub(super) fn paint_panel_chrome(&self, painter: &egui::Painter, panel: Rect, accent: Color32) {
        if self.paints_background {
            painter.extend(super::background(panel));
        }
        // Crisp player-colored top accent hairline + subtle glassmorphic rim.
        let bar_inset = 20.0f32.min(panel.width() * 0.12);
        let top_bar = Rect::from_min_size(
            Pos2::new(panel.left() + bar_inset, panel.top() + 1.0),
            Vec2::new((panel.width() - bar_inset * 2.0).max(0.0), 2.5),
        );
        if top_bar.width() > 8.0 {
            fx::glow(painter, top_bar, 1.25, accent.gamma_multiply(0.38), 10.0);
            fx::gradient(
                painter,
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
    }

    pub(super) fn paint_header(&self, ctx: &FrameCtx<'_>) {
        // Header: the mark, the game, live status pill, and you.
        let painter = ctx.painter;
        let inner = ctx.inner;
        let narrow = ctx.narrow;
        let mark_sz = if narrow { 32.0 } else { 38.0 };
        let mark =
            Rect::from_min_size(inner.left_top() + Vec2::new(0.0, 2.0), Vec2::splat(mark_sz));
        peerparty_ui_kit::shared::brand_mark(painter, mark);
        let brand = super::cached_brand_galley(painter, narrow);
        painter.galley(mark.right_top() + Vec2::new(10.0, 0.0), brand, ACCENT_HI);

        let tel_text = telemetry_text(self.fps, self.frame_ms);
        let mon_label = self.monitor_label.as_deref().filter(|m| !m.is_empty());
        let show_pill = self.split()
            || self.can_open_full_menu
            || mon_label.is_some()
            || tel_text.is_some()
            || self.state.me_slot > 0;
        let pill_reserve = if show_pill {
            self.paint_header_status_pill(ctx, mark_sz, mon_label, tel_text)
        } else {
            0.0
        };

        let mut me_reserve = 0.0f32;
        if !self.state.me.is_empty() && (!narrow || !show_pill) {
            let max_me_w = (inner.width() * 0.32).max(72.0);
            let mg = cached_header_text_galley(
                painter,
                egui::Id::unique("overlay-header-me-galley"),
                &self.state.me,
                narrow,
                theme::strong(if narrow { 12.5 } else { 13.5 }),
                max_me_w,
            );
            let mw = mg.size().x;
            let mx = inner.right() - mw;
            let my = if show_pill {
                inner.top() + 34.0
            } else {
                inner.top() + 12.0
            };
            painter.galley(Pos2::new(mx, my - mg.size().y / 2.0), mg, TEXT2);
            Icon::Person.paint(painter, Pos2::new(mx - 14.0, my), 13.0, DIM);
            me_reserve = mw + 28.0;
        }
        let title_x = mark.right() + 10.0;
        let title_reserve = me_reserve.max(pill_reserve);
        let tw = (inner.right() - title_x - title_reserve - 8.0).max(72.0);
        let title = cached_header_text_galley(
            painter,
            egui::Id::unique("overlay-header-title-galley"),
            &self.game_name,
            narrow,
            theme::strong(if narrow { 17.5 } else { 20.0 }),
            tw,
        );
        let title_y = mark.top() + if narrow { 12.0 } else { 14.0 };
        painter
            .with_clip_rect(Rect::from_min_size(
                Pos2::new(title_x, title_y),
                Vec2::new(tw, 28.0),
            ))
            .galley(Pos2::new(title_x, title_y), title, TEXT);
    }

    pub(super) fn paint_header_status_pill(
        &self,
        ctx: &FrameCtx<'_>,
        mark_sz: f32,
        mon_label: Option<&str>,
        tel_text: Option<String>,
    ) -> f32 {
        let painter = ctx.painter;
        let inner = ctx.inner;
        let accent = ctx.accent;
        let slot_lbl: std::borrow::Cow<'static, str> = match self.player_slot() {
            0 => std::borrow::Cow::Borrowed("P1"),
            1 => std::borrow::Cow::Borrowed("P2"),
            2 => std::borrow::Cow::Borrowed("P3"),
            3 => std::borrow::Cow::Borrowed("P4"),
            n => std::borrow::Cow::Owned(format!("P{}", n + 1)),
        };
        let slot_g = cached_header_pill_galley(
            painter,
            HeaderPillField::Slot,
            &slot_lbl,
            theme::strong(11.5),
        );
        let mon_g = mon_label.map(|m| {
            cached_header_pill_galley(painter, HeaderPillField::Mon, m, theme::strong(11.0))
        });
        let tel_g = tel_text.as_deref().map(|t| {
            cached_header_pill_galley(painter, HeaderPillField::Tel, t, theme::font(11.5))
        });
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
        pill_w + 10.0
    }

    pub(super) fn draw_tabs(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &FrameCtx<'_>,
        tabs: &[Page],
        tab_i: usize,
    ) -> f32 {
        // Tabs, with LB / RB either side (tightened on narrow split-screen panes so tabs never clip).
        let painter = ctx.painter;
        let inner = ctx.inner;
        let tabs_y = inner.top() + if ctx.narrow { 50.0 } else { 58.0 };
        let has_net_problems = tabs.contains(&Page::Network) && self.has_problems();
        type TabMeta = (
            std::sync::Arc<egui::Galley>,
            Option<(std::borrow::Cow<'static, str>, Color32)>,
            f32,
        );
        let mut tab_metas: [Option<TabMeta>; 3] = [const { None }; 3];
        let mut full_tabs_w: f32 = 68.0;
        for (slot, page) in tab_metas.iter_mut().zip(tabs.iter()) {
            let name = tab_name(page);
            let badge = match page {
                Page::Players if !self.state.pending.is_empty() => {
                    let n = self.state.pending.len();
                    let label = super::PENDING_BADGES.get(n).copied().map_or_else(
                        || std::borrow::Cow::Owned(n.to_string()),
                        std::borrow::Cow::Borrowed,
                    );
                    Some((label, GOOD))
                }
                Page::Network if has_net_problems => {
                    Some((std::borrow::Cow::Borrowed("!"), theme::WARN))
                }
                _ => None,
            };
            let galley = cached_footer_galley(painter, name, 14.0, true);
            let tw = galley.size().x;
            full_tabs_w += 44.0 + tw + if badge.is_some() { 24.0 } else { 0.0 } + 6.0;
            *slot = Some((galley, badge, tw));
        }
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
                ctx.style,
            );
            x += 34.0;
        }
        for (i, (page, meta)) in tabs.iter().zip(tab_metas).enumerate() {
            let Some((galley, badge, tw)) = meta else {
                continue;
            };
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
                let tab_glow = theme::mix(ACCENT_HI, ctx.accent, 0.35);
                fx::glow(&tab_painter, bar, 1.25, tab_glow.gamma_multiply(0.70), 6.0);
                tab_painter.rect_filled(
                    bar,
                    1.25,
                    theme::mix(Color32::WHITE, ctx.accent, 0.18).gamma_multiply(0.92),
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
            let gh = galley.size().y;
            tab_painter.galley(Pos2::new(label_x, rr.center().y - gh / 2.0), galley, col);
            if let Some((b, c)) = badge {
                let bc = Pos2::new(rr.right() - 14.0, rr.center().y);
                tab_painter.circle_filled(bc, 9.0, c);
                tab_painter.text(
                    bc,
                    Align2::CENTER_CENTER,
                    b.as_ref(),
                    theme::strong(11.0),
                    Color32::BLACK,
                );
            }
            if resp.clicked() && !ctx.replay {
                self.open(page.clone(), false);
            }
            x += w + tab_gap;
        }
        if !tight_tabs {
            icons::glyph(
                &tab_painter,
                Pos2::new(x + 13.0, tabs_y + 16.0),
                Glyph::Rb,
                ctx.style,
            );
        }
        tabs_y
    }

    pub(super) fn draw_crumb_or_caption(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &FrameCtx<'_>,
        mut top: f32,
    ) -> f32 {
        // A sub-page says where it is, and a click there goes back; Players says which
        // lobby the game is in.
        let painter = ctx.painter;
        let inner = ctx.inner;
        let crumb = match &self.page {
            Page::Profile(_) => Some(t!("overlay.crumb_player")),
            Page::Details => Some(t!("overlay.details_title")),
            _ => None,
        };
        if let Some(c) = crumb {
            let cg =
                painter.layout_no_wrap(c.to_string(), theme::strong(13.0), Color32::PLACEHOLDER);
            let cw = cg.size().x;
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
                painter,
                Pos2::new(inner.left() + 8.0, top + 9.0),
                12.0,
                if cresp.hovered() { TEXT } else { DIM },
            );
            let ch = cg.size().y;
            painter.galley(
                Pos2::new(inner.left() + 22.0, top + 9.0 - ch / 2.0),
                cg,
                if cresp.hovered() { TEXT } else { TEXT2 },
            );
            if cresp.clicked()
                && !ctx.replay
                && let Some(parent) = self.parent()
            {
                self.open(parent, false);
                ui.ctx().request_discard("the overlay went back");
            }
            top += 24.0;
        } else if let Some(c) = self.caption() {
            Icon::Gamepad.paint(painter, Pos2::new(inner.left() + 8.0, top + 9.0), 12.0, DIM);
            painter.text(
                Pos2::new(inner.left() + 22.0, top + 9.0),
                Align2::LEFT_CENTER,
                c,
                theme::font(13.0),
                DIM,
            );
            top += 24.0;
        }
        top
    }

    pub(super) fn paint_footer(&self, ctx: &FrameCtx<'_>, rows: &[Row]) {
        // Footer: what the buttons do on the selected row (only the ones that do
        // something there), and Back.
        let painter = ctx.painter;
        let inner = ctx.inner;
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
        let close_g = cached_footer_galley(painter, &close_txt, 12.0, false);
        let close_sz = close_g.size();
        let close_w = close_sz.x;
        let mut hints_w = 0.0f32;
        let mut laid_hints: [Option<(Glyph, f32, std::sync::Arc<egui::Galley>)>; 4] =
            [None, None, None, None];
        for (slot, (g, lbl)) in laid_hints.iter_mut().zip(hints) {
            let gw = icons::glyph_width(g);
            let galley = cached_footer_galley(painter, lbl, 13.0, false);
            hints_w += gw + 7.0 + galley.size().x + 18.0;
            *slot = Some((g, gw, galley));
        }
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
        let footer_p = painter.with_clip_rect(footer_clip);
        let mut hx = inner.left();
        for (g, gw, galley) in laid_hints.into_iter().flatten() {
            let half_w = gw * 0.5;
            icons::glyph(&footer_p, Pos2::new(hx + half_w, fy), g, ctx.style);
            let tx = hx + half_w * 2.0 + 7.0;
            let sz = galley.size();
            footer_p.galley(Pos2::new(tx, fy - sz.y * 0.5), galley, DIM);
            hx = tx + sz.x + 18.0;
        }
        if show_close {
            painter.galley(
                Pos2::new(inner.right() - close_sz.x, fy - close_sz.y / 2.0),
                close_g,
                DIM,
            );
        }
    }

    pub(super) fn paint_bottom_plates(
        &self,
        painter: &egui::Painter,
        screen: Rect,
        panel: Rect,
        now: Instant,
    ) {
        // Messages under the panel (clamped inside the viewport on short split-screen panes),
        // each on a dark plate of its own so it reads over any game.
        let mut plates: Vec<(&str, f32, Color32, Color32)> = Vec::new();
        if let Some((text, until)) = &self.notice
            && *until > now
        {
            plates.push((text.as_str(), 15.0, TEXT, ACCENT_HI));
        }
        if let Some(tip) = &self.tip {
            plates.push((tip.as_str(), 13.0, TEXT, theme::WARN));
        }
        if plates.is_empty() {
            return;
        }
        let pad_l = 18.0;
        let pad_r = 16.0;
        let pad_y = 9.0;
        let max_text_w = (panel.width() - pad_l - pad_r - 8.0).max(120.0);
        let laid: Vec<_> = plates
            .iter()
            .map(|(text, size, color, bar)| {
                let g = painter.layout((*text).to_string(), theme::font(*size), *color, max_text_w);
                (g, *color, *bar)
            })
            .collect();
        let total_h: f32 = laid
            .iter()
            .map(|(g, _, _)| g.size().y + pad_y * 2.0)
            .sum::<f32>()
            + 8.0 * (laid.len().saturating_sub(1) as f32);
        let mut y =
            (panel.bottom() + 14.0).min((screen.bottom() - total_h - 8.0).max(screen.top() + 8.0));
        for (galley, color, bar) in laid {
            let sz = Vec2::new(
                galley.size().x + pad_l + pad_r,
                galley.size().y + pad_y * 2.0,
            );
            let r = Rect::from_min_size(Pos2::new(panel.center().x - sz.x / 2.0, y), sz);
            fx::shadow(painter, r, 10.0, 18, 6, 120);
            fx::glow(painter, r, 10.0, bar.gamma_multiply(0.16), 12.0);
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

    /// The corner notifications, drawn alone while the overlay is closed. Returns their
    /// area in points (what the host needs to show).
    pub fn toasts_frame(&mut self, ui: &mut egui::Ui) -> Option<Rect> {
        if self.toasts.is_empty() {
            self.next_toast_expire = None;
            return None;
        }
        self.prune_toasts_at(Instant::now());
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
            peerparty_ui_kit::shared::brand_mark(painter, tile);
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

#[derive(Clone, Copy)]
enum HeaderPillField {
    Slot,
    Mon,
    Tel,
}

#[derive(Clone)]
struct CachedPillText {
    text: String,
    galley: std::sync::Arc<egui::Galley>,
}

#[derive(Clone)]
struct HeaderPillGalleyCache {
    ppp_bits: u32,
    slot: Option<CachedPillText>,
    mon: Option<CachedPillText>,
    tel: Option<CachedPillText>,
}

impl HeaderPillGalleyCache {
    fn new(ppp_bits: u32) -> Self {
        Self {
            ppp_bits,
            slot: None,
            mon: None,
            tel: None,
        }
    }

    fn reset_if_ppp_changed(&mut self, ppp_bits: u32) {
        if self.ppp_bits != ppp_bits {
            self.ppp_bits = ppp_bits;
            self.slot = None;
            self.mon = None;
            self.tel = None;
        }
    }

    fn entry_mut(&mut self, field: HeaderPillField) -> &mut Option<CachedPillText> {
        match field {
            HeaderPillField::Slot => &mut self.slot,
            HeaderPillField::Mon => &mut self.mon,
            HeaderPillField::Tel => &mut self.tel,
        }
    }
}

fn cached_header_pill_galley(
    painter: &egui::Painter,
    field: HeaderPillField,
    text: &str,
    font: egui::FontId,
) -> std::sync::Arc<egui::Galley> {
    let ppp_bits = painter.ctx().pixels_per_point().to_bits();
    let id = egui::Id::unique("overlay-header-pill-galley-cache");
    if let Some(hit) = painter.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || HeaderPillGalleyCache::new(ppp_bits));
        c.reset_if_ppp_changed(ppp_bits);
        c.entry_mut(field)
            .as_ref()
            .filter(|e| e.text == text)
            .map(|e| std::sync::Arc::clone(&e.galley))
    }) {
        return hit;
    }
    let gal = painter.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    painter.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || HeaderPillGalleyCache::new(ppp_bits));
        c.reset_if_ppp_changed(ppp_bits);
        *c.entry_mut(field) = Some(CachedPillText {
            text: text.to_owned(),
            galley: std::sync::Arc::clone(&gal),
        });
    });
    gal
}

#[derive(Clone)]
struct CachedHeaderText {
    ppp_bits: u32,
    narrow: bool,
    max_w_bits: u32,
    text: String,
    galley: std::sync::Arc<egui::Galley>,
}

fn cached_header_text_galley(
    painter: &egui::Painter,
    id: egui::Id,
    text: &str,
    narrow: bool,
    font: egui::FontId,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    let ctx = painter.ctx();
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let max_w_bits = max_w.to_bits();
    if let Some(hit) = ctx.data(|d| {
        d.get_temp::<CachedHeaderText>(id)
            .filter(|e| {
                e.ppp_bits == ppp_bits
                    && e.narrow == narrow
                    && e.max_w_bits == max_w_bits
                    && e.text == text
            })
            .map(|e| std::sync::Arc::clone(&e.galley))
    }) {
        return hit;
    }
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let galley = painter.layout_job(job);
    let entry = CachedHeaderText {
        ppp_bits,
        narrow,
        max_w_bits,
        text: text.to_owned(),
        galley: std::sync::Arc::clone(&galley),
    };
    ctx.data_mut(|d| d.insert_temp(id, entry));
    galley
}

const MAX_FOOTER_HINT_CACHE: usize = 32;

fn cached_footer_galley(
    painter: &egui::Painter,
    label: &str,
    size: f32,
    strong: bool,
) -> std::sync::Arc<egui::Galley> {
    use std::collections::HashMap;
    use std::hash::{DefaultHasher, Hash, Hasher};
    type Cache = (
        u32,
        &'static str,
        HashMap<(u64, usize, u32, bool), std::sync::Arc<egui::Galley>>,
    );
    let (ctx, mut hasher) = (painter.ctx(), DefaultHasher::new());
    label.hash(&mut hasher);
    let key = (hasher.finish(), label.len(), size.to_bits(), strong);
    let (ppp, lang) = (ctx.pixels_per_point().to_bits(), peerparty_rt::i18n::code());
    let id = egui::Id::unique("overlay-footer-galley-cache");
    if let Some(hit) = ctx.data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with::<Cache>(id, || (ppp, lang, HashMap::new()));
        if c.0 != ppp || c.1 != lang {
            *c = (ppp, lang, HashMap::new());
        }
        c.2.get(&key).cloned()
    }) {
        return hit;
    }
    let font = if strong {
        theme::strong(size)
    } else {
        theme::font(size)
    };
    let galley = painter.layout_no_wrap(label.to_owned(), font, Color32::PLACEHOLDER);
    let cached = std::sync::Arc::clone(&galley);
    ctx.data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with::<Cache>(id, || (ppp, lang, HashMap::new()));
        if c.0 != ppp || c.1 != lang || c.2.len() >= MAX_FOOTER_HINT_CACHE {
            *c = (ppp, lang, HashMap::new());
        }
        c.2.insert(key, cached);
    });
    galley
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn header_and_footer_galley_caches_hit_and_invalidate() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let id = egui::Id::unique("overlay-test-header-text");
        let (mut h_1x, mut c_1x, mut f_1x) = (None, None, None);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let h1 = cached_header_text_galley(p, id, "Alice", false, theme::strong(13.5), 180.0);
            let h2 = cached_header_text_galley(p, id, "Alice", false, theme::strong(13.5), 180.0);
            assert!(std::sync::Arc::ptr_eq(&h1, &h2));
            let h_diff = cached_header_text_galley(p, id, "Bob", false, theme::strong(13.5), 180.0);
            assert!(!std::sync::Arc::ptr_eq(&h1, &h_diff));
            h_1x = Some(h_diff);

            let c1 = cached_footer_galley(p, "Press Esc to close", 12.0, false);
            let c2 = cached_footer_galley(p, "Press Esc to close", 12.0, false);
            assert!(std::sync::Arc::ptr_eq(&c1, &c2));
            let f1 = cached_footer_galley(p, "Select", 13.0, false);
            let t1 = cached_footer_galley(p, "Select", 13.0, true);
            assert!(!std::sync::Arc::ptr_eq(&c1, &f1));
            assert!(!std::sync::Arc::ptr_eq(&f1, &t1));
            c_1x = Some(c1);
            f_1x = Some(f1);
        })
        .textures_delta
        .clear();

        ctx.set_pixels_per_point(2.0);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let h_2x = cached_header_text_galley(p, id, "Bob", false, theme::strong(13.5), 180.0);
            let c_2x = cached_footer_galley(p, "Press Esc to close", 12.0, false);
            let f_2x = cached_footer_galley(p, "Select", 13.0, false);
            assert!(
                h_1x.as_ref()
                    .is_some_and(|h| !std::sync::Arc::ptr_eq(h, &h_2x))
            );
            assert!(
                c_1x.as_ref()
                    .is_some_and(|c| !std::sync::Arc::ptr_eq(c, &c_2x))
            );
            assert!(
                f_1x.as_ref()
                    .is_some_and(|f| !std::sync::Arc::ptr_eq(f, &f_2x))
            );
        })
        .textures_delta
        .clear();
    }

    #[test]
    fn header_pill_galley_cache_hits_and_invalidates_on_text_and_ppp() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut g_mon = None;
        let mut g_tel = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let g1 = cached_header_pill_galley(
                painter,
                HeaderPillField::Slot,
                "P1",
                theme::strong(11.5),
            );
            let g2 = cached_header_pill_galley(
                painter,
                HeaderPillField::Slot,
                "P1",
                theme::strong(11.5),
            );
            assert!(std::sync::Arc::ptr_eq(&g1, &g2));

            let g_changed = cached_header_pill_galley(
                painter,
                HeaderPillField::Slot,
                "P2",
                theme::strong(11.5),
            );
            assert!(!std::sync::Arc::ptr_eq(&g1, &g_changed));

            g_mon = Some(cached_header_pill_galley(
                painter,
                HeaderPillField::Mon,
                "1080p",
                theme::strong(11.0),
            ));
            g_tel = Some(cached_header_pill_galley(
                painter,
                HeaderPillField::Tel,
                "60 FPS",
                theme::font(11.5),
            ));
        })
        .textures_delta
        .clear();
        ctx.set_pixels_per_point(2.0);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let g_mon_2x = cached_header_pill_galley(
                painter,
                HeaderPillField::Mon,
                "1080p",
                theme::strong(11.0),
            );
            let g_tel_2x = cached_header_pill_galley(
                painter,
                HeaderPillField::Tel,
                "60 FPS",
                theme::font(11.5),
            );
            assert!(
                g_mon
                    .as_ref()
                    .is_some_and(|m| !std::sync::Arc::ptr_eq(m, &g_mon_2x))
            );
            assert!(
                g_tel
                    .as_ref()
                    .is_some_and(|t| !std::sync::Arc::ptr_eq(t, &g_tel_2x))
            );
        })
        .textures_delta
        .clear();
    }
}

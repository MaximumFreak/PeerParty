//! Library compact list view and row painting.

use eframe::egui::{self, Align2, Color32, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2};

use super::{QuickPlayStyle, paint_live_badge, paint_quick_play_button};
use crate::backend::GameEntry as Game;
use crate::desktop::{Action, App, IconSlot, fx, hover_in, widgets};
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};

/// The same for the list's rows and their 12-point focus ring bloom + outer stroke.
const LIST_PAD: f32 = 16.0;
const ROW_H: f32 = 56.0;

const LIST_QUICK_PLAY: QuickPlayStyle = QuickPlayStyle {
    radius: 14.0,
    press_shrink: 0.5,
    icon_size: 12.5,
    glow_base: 0.32,
    glow_radius: 8.0,
};

struct ListRowCtx<'a> {
    width: f32,
    list_focused: bool,
    pad_play_lbl: &'a str,
    pad_glyph_w: f32,
    uniform_pad_pill_w: f32,
}

struct RowVisuals<'a> {
    rect: Rect,
    hot: f32,
    sel: f32,
    press: f32,
    selected: bool,
    list_focused: bool,
    resp: &'a egui::Response,
}

impl App {
    pub(super) fn list(&mut self, ui: &mut egui::Ui) {
        let visible = self.visible();
        if visible.is_empty() {
            self.empty_state(ui);
            return;
        }
        let mut actions = Vec::new();
        let mut need = Vec::new();
        let scroll_to = std::mem::take(&mut self.lib.scroll_to_selected);
        let width = ui.available_width();
        let list_focused = widgets::nav_mode()
            && ui.ctx().memory(|m| m.focused()).is_none()
            && self.modals.input_stage.is_none()
            && !egui::Popup::is_any_open(ui.ctx());
        let pad_play_lbl = t!("hint.play");
        let pad_glyph_w = peerparty_launcher_ui_kit::icons::glyph_width(
            peerparty_launcher_ui_kit::icons::Glyph::South,
        );
        let uniform_pad_pill_w =
            if self.nav.pad_mode && list_focused && self.modals.welcome.is_none() {
                let w = ui
                    .painter()
                    .layout_no_wrap(pad_play_lbl.into(), theme::strong(11.5), Color32::WHITE)
                    .size()
                    .x;
                pad_glyph_w + w + 20.0
            } else {
                0.0
            };
        let row_ctx = ListRowCtx {
            width,
            list_focused,
            pad_play_lbl,
            pad_glyph_w,
            uniform_pad_pill_w,
        };
        widgets::bleed(ui, LIST_PAD, |ui| {
            let mut area = widgets::vscroll()
                .id_salt("list")
                .auto_shrink([false, false]);
            if scroll_to
                && let Some(o) =
                    self.scroll_offset_for_selected(ui, &visible, "list", 1, ROW_H, LIST_PAD)
            {
                area = area.vertical_scroll_offset(o);
            }
            area.show_rows(ui, ROW_H, visible.len(), |ui, range| {
                self.apply_pad_scroll(ui);
                // Room at the top in every pass, so a row's place doesn't depend on which rows
                // are drawn; and at the left, where the scroll area starts before the column.
                ui.add_space(LIST_PAD);
                let last = range.end == visible.len();
                for &i in &visible[range] {
                    self.list_row(ui, i, &row_ctx, &mut actions, &mut need);
                }
                if last {
                    ui.add_space(LIST_PAD);
                }
            });
        });
        self.request_icons(need);
        self.apply(actions);
    }

    fn list_row(
        &self,
        ui: &mut egui::Ui,
        i: usize,
        row_ctx: &ListRowCtx<'_>,
        actions: &mut Vec<Action>,
        need: &mut Vec<String>,
    ) {
        let g = &self.lib.entries[i];
        let key = self.lib.entry_key(i);
        let row_id = ui.make_persistent_id(("lib-row", key.as_ref()));
        let (rect, resp) = ui
            .horizontal(|ui| {
                ui.add_space(LIST_PAD);
                let (r, _) =
                    ui.allocate_exact_size(vec2(row_ctx.width, ROW_H - 6.0), Sense::hover());
                (r, ui.interact(r, row_id, Sense::click()))
            })
            .inner;
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        widgets::scroll_focused_into_view(ui, &resp);
        let selected = self.lib.selected.as_deref() == Some(key.as_ref());
        let running = !self.sessions.running(&key).is_empty();
        let can_play = self.can_play_game(&key, running);
        let qp_rect = Rect::from_center_size(
            pos2(rect.right() - 26.0, rect.center().y),
            Vec2::splat(28.0),
        );
        let qp_hovered =
            can_play && self.modals.welcome.is_none() && hover_in(ui, qp_rect).is_some();
        let hot = theme::anim(ui.ctx(), resp.id.with("hot"), resp.hovered() || qp_hovered);
        let sel = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
        let press = theme::anim(
            ui.ctx(),
            resp.id.with("down"),
            resp.is_pointer_button_down_on(),
        );
        let p = ui.painter().clone();
        let vis = RowVisuals {
            rect,
            hot,
            sel,
            press,
            selected,
            list_focused: row_ctx.list_focused,
            resp: &resp,
        };
        self.list_row_backdrop(ui, &p, g, &key, &vis);

        let icon = Rect::from_min_size(
            rect.min + vec2(10.0, 7.0),
            Vec2::splat(rect.height() - 14.0),
        );
        self.list_row_icon(&p, g, &key, icon, need);

        let show_pad_play = self.nav.pad_mode
            && sel > 0.02
            && row_ctx.list_focused
            && can_play
            && self.modals.welcome.is_none();
        let show_qp = !self.nav.pad_mode && hot > 0.05 && can_play && self.modals.welcome.is_none();
        let pad_lg = show_pad_play.then(|| {
            p.layout_no_wrap(
                row_ctx.pad_play_lbl.into(),
                theme::strong(11.5),
                Color32::WHITE.gamma_multiply(sel),
            )
        });
        let qp_reserve = if row_ctx.uniform_pad_pill_w > 0.0 {
            row_ctx.uniform_pad_pill_w + 10.0
        } else if !self.nav.pad_mode && can_play && self.modals.welcome.is_none() {
            36.0 * hot
        } else {
            0.0
        };
        let right_anchor = rect.right() - 14.0 - qp_reserve;
        let badge_left = self.list_row_badges(&p, g, &key, rect, running, right_anchor);

        let tx = icon.right() + 12.0;
        let text_w = (badge_left - tx - 12.0).max(40.0);
        let clip = Rect::from_min_max(
            pos2(tx, rect.top()),
            pos2((badge_left - 8.0).max(tx), rect.bottom()),
        );
        let mut name_job =
            egui::text::LayoutJob::simple_singleline(g.name.clone(), theme::strong(14.5), TEXT);
        name_job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
        let name_gal = p.layout_job(name_job);
        p.with_clip_rect(clip).galley(
            pos2(tx, rect.center().y - 8.0 - name_gal.size().y * 0.5),
            name_gal,
            TEXT,
        );
        let mut path_job = egui::text::LayoutJob::simple_singleline(
            g.exe.display().to_string(),
            theme::font(11.5),
            TEXT3,
        );
        path_job.wrap = egui::text::TextWrapping::truncate_at_width(text_w);
        let path_gal = p.layout_job(path_job);
        p.with_clip_rect(clip)
            .galley(pos2(tx, rect.center().y + 3.0), path_gal, TEXT3);

        if let Some(lg) = pad_lg {
            self.list_row_pad_play_pill(&p, rect, sel, row_ctx, lg);
        }
        let mut quick_played = false;
        if show_qp && paint_quick_play_button(ui, &p, qp_rect, resp.id, hot, LIST_QUICK_PLAY) {
            actions.push(Action::Play(key.to_string()));
            quick_played = true;
        }
        if !quick_played && resp.clicked() {
            actions.push(Action::Select(key.to_string()));
        }
        if !quick_played && resp.double_clicked() {
            actions.push(Action::Play(key.to_string()));
        }
        resp.context_menu(|ui| self.menu(ui, g, &key, actions));
    }

    fn list_row_backdrop(
        &self,
        ui: &egui::Ui,
        p: &egui::Painter,
        g: &Game,
        key: &str,
        vis: &RowVisuals<'_>,
    ) {
        let RowVisuals {
            rect,
            hot,
            sel,
            press,
            selected,
            list_focused,
            resp,
        } = *vis;
        if sel > 0.01 {
            let aura = theme::mix(ACCENT, self.icons.glow_of(g, key), 0.35);
            fx::glow(
                p,
                rect,
                10.0,
                aura.gamma_multiply(0.34 * sel * (1.0 - 0.25 * press)),
                12.0,
            );
            let left_col = theme::mix(
                theme::mix(
                    theme::mix(theme::CARD, theme::CARD_HI, hot),
                    aura,
                    0.35 * sel,
                ),
                theme::CARD,
                0.22 * press,
            );
            let right_col = theme::mix(
                theme::mix(theme::CARD, theme::CARD_HI, hot * 0.5),
                theme::CARD,
                0.22 * press,
            );
            fx::gradient(p, rect, 10.0, false, &[(0.0, left_col), (1.0, right_col)]);
        } else {
            let base = theme::mix(theme::CARD, theme::CARD_HI, hot);
            p.rect_filled(rect, 10.0, theme::mix(base, theme::CARD, 0.35 * press));
        }
        if hot > 0.01 || sel > 0.01 {
            let top_hi = Rect::from_min_size(
                rect.min + vec2(10.0, 1.0),
                vec2((rect.width() - 20.0).max(0.0), 1.0),
            );
            p.rect_filled(
                top_hi,
                0.5,
                Color32::from_white_alpha((24.0 * hot.max(sel)) as u8),
            );
        }
        if let Some(at) = hover_in(ui, rect).filter(|_| self.modals.welcome.is_none()) {
            fx::spotlight(
                p,
                rect,
                10.0,
                at,
                220.0,
                Color32::from_white_alpha((14.0 * hot) as u8),
            );
        }
        if (selected && list_focused) || self.is_widget_focused(ui, resp) {
            fx::focus_ring(p, rect, 10.0);
        } else {
            let stroke_col = if sel > 0.01 {
                let alpha = if widgets::nav_mode() {
                    0.45 * sel
                } else {
                    0.65 * sel
                };
                theme::mix(theme::line(), ACCENT_HI, alpha)
            } else {
                theme::mix(theme::line(), theme::line_strong(), hot)
            };
            p.rect_stroke(rect, 10.0, Stroke::new(1.0, stroke_col), StrokeKind::Inside);
        }
    }

    fn list_row_icon(
        &self,
        p: &egui::Painter,
        g: &Game,
        key: &str,
        icon: Rect,
        need: &mut Vec<String>,
    ) {
        match self.icons.icons.get(key) {
            Some(IconSlot::Ready(tex)) => {
                p.image(
                    tex.id(),
                    icon,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            None => need.push(key.to_string()),
            _ => {
                let base = theme::tint_for(&g.name);
                let glow = self.icons.glow_of(g, key);
                fx::gradient(
                    p,
                    icon,
                    7.0,
                    true,
                    &[
                        (0.0, theme::mix(base, glow, 0.16)),
                        (1.0, theme::mix(base, Color32::BLACK, 0.45)),
                    ],
                );
                p.rect_stroke(
                    icon,
                    7.0,
                    Stroke::new(1.0, Color32::from_white_alpha(22)),
                    StrokeKind::Inside,
                );
                let letter = g
                    .name
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .to_string();
                p.text(
                    icon.center(),
                    Align2::CENTER_CENTER,
                    letter,
                    theme::strong(18.0),
                    Color32::from_white_alpha(200),
                );
            }
        }
    }

    fn list_row_badges(
        &self,
        p: &egui::Painter,
        g: &Game,
        key: &str,
        rect: Rect,
        running: bool,
        right_anchor: f32,
    ) -> f32 {
        let origin = self.origin(g, key);
        let bw = (p
            .layout_no_wrap(origin.to_string(), theme::strong(11.0), TEXT)
            .size()
            .x
            + 14.0)
            .min(110.0);
        let players = self.settings.options(key).players;
        let anticheat = self
            .lib
            .compat
            .get(key)
            .is_some_and(|c| c.anticheat.is_some());
        let live_lbl = t!("library.live");
        let ac_lbl = t!("library.anticheat");
        let live_w = if running {
            p.layout_no_wrap(live_lbl.into(), theme::strong(10.5), theme::GOOD)
                .size()
                .x
                + 22.0
        } else {
            0.0
        };
        let ac_w = if anticheat && !running {
            (p.layout_no_wrap(ac_lbl.into(), theme::strong(11.0), theme::WARN)
                .size()
                .x
                + 14.0)
                .min(110.0)
        } else {
            0.0
        };
        let pw = if players > 1 && !running && ac_w == 0.0 {
            p.layout_no_wrap(format!("{players}P"), theme::strong(11.0), Color32::WHITE)
                .size()
                .x
                + 14.0
        } else {
            0.0
        };
        let extra_right = if running {
            live_w + 6.0
        } else if ac_w > 0.0 {
            ac_w + 6.0
        } else if pw > 0.0 {
            pw + 6.0
        } else {
            0.0
        };
        widgets::badge_capped(
            p,
            pos2(right_anchor - bw, rect.center().y - 10.0),
            origin,
            TEXT2,
            false,
            110.0,
        );
        let badge_y = rect.center().y - 10.0;
        if running {
            paint_live_badge(
                p,
                pos2(right_anchor - bw - 6.0 - live_w, badge_y),
                live_w,
                live_lbl,
            );
        } else if ac_w > 0.0 {
            widgets::badge_capped(
                p,
                pos2(right_anchor - bw - 6.0 - ac_w, badge_y),
                ac_lbl,
                theme::WARN,
                false,
                110.0,
            );
        } else if pw > 0.0 {
            widgets::badge(
                p,
                pos2(right_anchor - bw - 6.0 - pw, badge_y),
                &format!("{players}P"),
                ACCENT,
                false,
            );
        }
        right_anchor - bw - extra_right
    }

    fn list_row_pad_play_pill(
        &self,
        p: &egui::Painter,
        rect: Rect,
        sel: f32,
        row_ctx: &ListRowCtx<'_>,
        lg: std::sync::Arc<egui::Galley>,
    ) {
        let slide_x = (1.0 - sel) * 4.0;
        let pill = Rect::from_min_size(
            pos2(
                rect.right() - 12.0 - row_ctx.uniform_pad_pill_w + slide_x,
                rect.center().y - 13.0,
            ),
            vec2(row_ctx.uniform_pad_pill_w, 26.0),
        );
        fx::shadow(p, pill, 13.0, 12, 3, (120.0 * sel) as u8);
        fx::glow(p, pill, 13.0, ACCENT.gamma_multiply(0.32 * sel), 8.0);
        p.rect_filled(
            pill,
            13.0,
            Color32::from_rgba_unmultiplied(16, 20, 32, (232.0 * sel) as u8),
        );
        let phi = Rect::from_min_size(
            pill.min + vec2(10.0, 1.0),
            vec2((pill.width() - 20.0).max(0.0), 1.0),
        );
        p.rect_filled(phi, 0.5, Color32::from_white_alpha((44.0 * sel) as u8));
        p.rect_stroke(
            pill,
            13.0,
            Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.65 * sel)),
            StrokeKind::Inside,
        );
        peerparty_launcher_ui_kit::icons::glyph_alpha(
            p,
            pos2(
                pill.left() + 8.0 + row_ctx.pad_glyph_w * 0.5,
                pill.center().y,
            ),
            peerparty_launcher_ui_kit::icons::Glyph::South,
            self.glyph_style(),
            sel,
        );
        p.galley(
            pos2(
                pill.left() + 8.0 + row_ctx.pad_glyph_w + 5.0,
                pill.center().y - lg.size().y * 0.5,
            ),
            lg,
            Color32::WHITE,
        );
    }
}

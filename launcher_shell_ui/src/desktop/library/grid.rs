//! Library cover-art grid layout, card painting, badges, and context menu.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use super::{QuickPlayStyle, pad_pill_layout, paint_live_badge, paint_quick_play_button};
use crate::backend::{GameEntry as Game, GameSource as Source};
use crate::desktop::{Action, App, IconSlot, file_uri, fx, hover_in, widgets};
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT};

pub(super) const CARD_W: f32 = 164.0;
pub(super) const CARD_H: f32 = 246.0;
const GAP: f32 = 18.0;
/// Room around the covers inside the grid's scroll area, for a hovered or selected
/// card's grown edge and glow (2.5 + 14): the area reaches this far past the content
/// column on the left and right (into the page's margin), so the covers still line up
/// with the search box above them.
const GRID_PAD: f32 = 18.0;

const CARD_QUICK_PLAY: QuickPlayStyle = QuickPlayStyle {
    radius: 16.0,
    press_shrink: 0.6,
    icon_size: 14.0,
    glow_base: 0.35,
    glow_radius: 10.0,
};

struct CardFrame<'a> {
    rect: Rect,
    r: f32,
    hot: f32,
    sel: f32,
    resp: &'a egui::Response,
}

impl App {
    pub(super) fn grid(&mut self, ui: &mut egui::Ui) {
        let visible = self.visible();
        if visible.is_empty() {
            self.empty_state(ui);
            return;
        }
        let width = ui.available_width().max(CARD_W);
        let cols = (((width + GAP) / (CARD_W + GAP)).floor() as usize).max(1);
        self.lib.grid_cols = cols;
        let rows = visible.len().div_ceil(cols);
        let mut actions = Vec::new();
        let mut need = Vec::new();
        // Cards spread evenly across the width.
        let spare = (width - cols as f32 * CARD_W - (cols - 1) as f32 * GAP).max(0.0);
        let gap = GAP
            + if cols > 1 {
                spare / (cols - 1) as f32
            } else {
                0.0
            };
        let scroll_to = std::mem::take(&mut self.lib.scroll_to_selected);
        widgets::bleed(ui, GRID_PAD, |ui| {
            let mut area = widgets::vscroll()
                .id_salt("grid")
                .auto_shrink([false, false]);
            if scroll_to
                && let Some(o) = self.scroll_offset_for_selected(
                    ui,
                    &visible,
                    "grid",
                    cols,
                    CARD_H + GAP,
                    GRID_PAD,
                )
            {
                area = area.vertical_scroll_offset(o);
            }
            area.show_rows(ui, CARD_H + GAP, rows, |ui, range| {
                self.apply_pad_scroll(ui);
                ui.spacing_mut().item_spacing.y = 0.0;
                // Every pass adds the top room, so a row's place doesn't depend on which
                // rows are drawn.
                ui.add_space(GRID_PAD);
                let last = range.end == rows;
                for row in range {
                    ui.horizontal(|ui| {
                        ui.add_space(GRID_PAD);
                        ui.spacing_mut().item_spacing.x = gap.min(GAP + 24.0);
                        for &i in visible.iter().skip(row * cols).take(cols) {
                            self.card(ui, i, &mut actions, &mut need);
                        }
                    });
                    ui.add_space(GAP);
                }
                if last {
                    ui.add_space(GRID_PAD - GAP.min(GRID_PAD));
                }
            });
        });
        self.request_icons(need);
        self.apply(actions);
    }

    /// A game's picture, filling `rect`: its cover, else its art across a lit
    /// background, else its icon on one.
    pub(crate) fn paint_picture(
        &self,
        ui: &egui::Ui,
        g: &Game,
        key: &str,
        rect: Rect,
        round: CornerRadius,
        need: &mut Vec<String>,
    ) {
        if let Some(cover) = &g.cover {
            egui::Image::from_uri(file_uri(cover))
                .corner_radius(round)
                .fit_to_exact_size(rect.size())
                .paint_at(ui, rect);
            return;
        }
        let p = ui.painter_at(rect);
        let glow = self.icons.glow_of(g, key);
        let base = theme::tint_for(&g.name);
        let r = round.nw as f32;
        fx::gradient(
            &p,
            rect,
            r,
            true,
            &[
                (0.0, theme::mix(base, glow, 0.10)),
                (1.0, theme::mix(base, Color32::BLACK, 0.6)),
            ],
        );
        fx::light(
            &p,
            rect.center() - vec2(0.0, rect.height() * 0.12),
            Vec2::splat(rect.width() * 0.75),
            glow.gamma_multiply(0.16),
        );
        if let Some(art) = &g.art
            && g.source == Source::Steam
        {
            // A wide header: fit across the middle.
            let h = rect.width() * 215.0 / 460.0;
            let r = Rect::from_center_size(
                rect.center() - vec2(0.0, rect.height() * 0.08),
                vec2(rect.width(), h),
            );
            egui::Image::from_uri(file_uri(art))
                .fit_to_exact_size(r.size())
                .paint_at(ui, r);
            return;
        }
        let side = (rect.width() * 0.46).min(96.0);
        let icon_rect = Rect::from_center_size(
            rect.center() - vec2(0.0, rect.height() * 0.1),
            Vec2::splat(side),
        );
        match self.icons.icons.get(key) {
            Some(IconSlot::Ready(tex)) => {
                p.image(
                    tex.id(),
                    icon_rect,
                    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)),
                    Color32::WHITE,
                );
            }
            Some(IconSlot::Missing) | Some(IconSlot::Loading) => {
                let letter = g
                    .name
                    .chars()
                    .next()
                    .unwrap_or('?')
                    .to_uppercase()
                    .to_string();
                p.text(
                    icon_rect.center(),
                    Align2::CENTER_CENTER,
                    letter,
                    theme::strong(side * 0.62),
                    Color32::from_white_alpha(170),
                );
            }
            None => need.push(key.to_string()),
        }
    }

    fn card(&self, ui: &mut egui::Ui, i: usize, actions: &mut Vec<Action>, need: &mut Vec<String>) {
        let g = &self.lib.entries[i];
        let key = self.lib.entry_key(i);
        let id = ui.make_persistent_id(("lib-card", key.as_ref()));
        let (rect, _) = ui.allocate_exact_size(vec2(CARD_W, CARD_H), Sense::hover());
        let resp = ui
            .interact(rect, id, Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        widgets::scroll_focused_into_view(ui, &resp);
        if !ui.is_rect_visible(rect) {
            return;
        }
        #[cfg(test)]
        ui.ctx()
            .data_mut(|d| d.insert_temp(egui::Id::unique(("card-rect", key.as_ref())), rect));
        if g.cover.is_none() && !self.icons.icons.contains_key(key.as_ref()) {
            need.push(key.to_string());
        }
        let selected = self.lib.selected.as_deref() == Some(key.as_ref());
        let qp_rect = Rect::from_center_size(
            pos2(rect.right() - 24.0, rect.bottom() - 66.0),
            Vec2::splat(32.0),
        );
        let qp_hovered = self.modals.welcome.is_none() && hover_in(ui, qp_rect).is_some();
        let hot = theme::anim(ui.ctx(), resp.id.with("hot"), resp.hovered() || qp_hovered);
        let sel = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
        let press = theme::anim(
            ui.ctx(),
            resp.id.with("down"),
            resp.is_pointer_button_down_on(),
        );
        let rect = rect.expand(2.5 * hot.max(sel) - 1.0 * press);
        let r = 12.0;
        let p = ui.painter().clone();
        let glow = self.icons.glow_of(g, &key);
        fx::shadow(&p, rect, r, 16 + (8.0 * hot) as u8, 6, 110);
        if sel > 0.0 {
            let aura = theme::mix(ACCENT, glow, 0.40);
            fx::glow(&p, rect, r, aura.gamma_multiply(0.55 * sel), 16.0);
        } else if hot > 0.0 {
            fx::glow(&p, rect, r, glow.gamma_multiply(0.22 * hot), 14.0);
        }
        self.paint_picture(ui, g, &key, rect, CornerRadius::same(r as u8), need);
        // The name on a dark fade at the bottom.
        fx::gradient(
            &p,
            rect,
            r,
            true,
            &[
                (0.0, Color32::TRANSPARENT),
                (0.55, Color32::TRANSPARENT),
                (0.82, Color32::from_black_alpha(150)),
                (1.0, Color32::from_black_alpha(220)),
            ],
        );
        let mut job =
            egui::text::LayoutJob::simple(g.name.clone(), theme::strong(14.0), TEXT, CARD_W - 24.0);
        job.wrap.max_rows = 2;
        let galley = p.layout_job(job);
        let cut = galley.elided;
        p.galley(
            pos2(rect.left() + 12.0, rect.bottom() - 12.0 - galley.size().y),
            galley,
            TEXT,
        );
        let running = !self.sessions.running(&key).is_empty();
        self.card_badges(&p, g, &key, rect, running);

        let grid_focused = widgets::nav_mode()
            && ui.ctx().memory(|m| m.focused()).is_none()
            && self.modals.input_stage.is_none()
            && !egui::Popup::is_any_open(ui.ctx());
        let frame = CardFrame {
            rect,
            r,
            hot,
            sel,
            resp: &resp,
        };
        self.card_lighting_and_focus(ui, &p, &frame, selected, grid_focused);

        let mut quick_played = false;
        let can_play = self.can_play_game(&key, running);
        if self.nav.pad_mode && sel > 0.02 && grid_focused && self.modals.welcome.is_none() {
            self.card_pad_action_pills(&p, rect, sel, can_play);
        }
        if !self.nav.pad_mode && hot > 0.05 && can_play && self.modals.welcome.is_none() {
            let qp = Rect::from_center_size(
                pos2(rect.right() - 24.0, rect.bottom() - 66.0),
                Vec2::splat(32.0),
            );
            if paint_quick_play_button(ui, &p, qp, resp.id, hot, CARD_QUICK_PLAY) {
                actions.push(Action::Play(key.to_string()));
                quick_played = true;
            }
        }
        if !quick_played && resp.clicked() {
            actions.push(Action::Select(key.to_string()));
        }
        if !quick_played && resp.double_clicked() {
            actions.push(Action::Play(key.to_string()));
        }
        // Only a name cut short has a tooltip (the whole name); the program's path is in
        // the list view and the game's Advanced.
        let resp = if self.modals.welcome.is_none() && cut {
            resp.on_hover_text(&g.name)
        } else {
            resp
        };
        resp.context_menu(|ui| self.menu(ui, g, &key, actions));
    }

    fn card_badges(&self, p: &egui::Painter, g: &Game, key: &str, rect: Rect, running: bool) {
        let players = self.settings.options(key).players;
        let anticheat = self
            .lib
            .compat
            .get(key)
            .is_some_and(|c| c.anticheat.is_some());
        let live_lbl = t!("library.live");
        let ac_lbl = t!("library.anticheat");
        let right_badge_w = if running {
            p.layout_no_wrap(live_lbl.into(), theme::strong(10.5), theme::GOOD)
                .size()
                .x
                + 22.0
        } else if anticheat {
            (p.layout_no_wrap(ac_lbl.into(), theme::strong(11.0), theme::WARN)
                .size()
                .x
                + 14.0)
                .min(88.0)
        } else if players > 1 {
            p.layout_no_wrap(format!("{players}P"), theme::strong(11.0), Color32::WHITE)
                .size()
                .x
                + 14.0
        } else {
            0.0
        };
        let origin_max_w = (rect.width()
            - 20.0
            - if right_badge_w > 0.0 {
                right_badge_w + 6.0
            } else {
                0.0
            })
        .max(48.0);
        widgets::badge_capped(
            p,
            rect.left_top() + vec2(10.0, 10.0),
            self.origin(g, key),
            TEXT,
            true,
            origin_max_w,
        );
        let right_pos = pos2(rect.right() - 10.0 - right_badge_w, rect.top() + 10.0);
        if running {
            paint_live_badge(p, right_pos, right_badge_w, live_lbl);
        } else if anticheat {
            widgets::badge_capped(p, right_pos, ac_lbl, theme::WARN, false, 88.0);
        } else if players > 1 {
            widgets::badge(p, right_pos, &format!("{players}P"), ACCENT, false);
        }
    }

    fn card_lighting_and_focus(
        &self,
        ui: &egui::Ui,
        p: &egui::Painter,
        frame: &CardFrame<'_>,
        selected: bool,
        grid_focused: bool,
    ) {
        let CardFrame {
            rect,
            r,
            hot,
            sel,
            resp,
        } = *frame;
        if hot > 0.01 || sel > 0.01 {
            let hi_a = (26.0 * hot.max(sel)) as u8;
            let top_hi = Rect::from_min_size(
                rect.min + vec2(r, 1.0),
                vec2((rect.width() - 2.0 * r).max(0.0), 1.0),
            );
            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(hi_a));
        }
        if let Some(at) = hover_in(ui, rect).filter(|_| self.modals.welcome.is_none()) {
            fx::spotlight(
                p,
                rect,
                r,
                at,
                150.0,
                Color32::from_white_alpha((30.0 * hot) as u8),
            );
            fx::rim(
                p,
                rect,
                r,
                at,
                140.0,
                Color32::from_white_alpha(18),
                Color32::from_white_alpha((150.0 * hot) as u8),
                1.2,
            );
        } else {
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0, Color32::from_white_alpha(16)),
                StrokeKind::Inside,
            );
        }
        if (selected && grid_focused) || self.is_widget_focused(ui, resp) {
            fx::focus_ring(p, rect, r);
        } else if sel > 0.0 {
            let alpha = if widgets::nav_mode() { 0.55 * sel } else { sel };
            p.rect_stroke(
                rect,
                r,
                Stroke::new(2.0, ACCENT_HI.gamma_multiply(alpha)),
                StrokeKind::Inside,
            );
        }
    }

    /// Flagship console-style "[A] Play" + "[X] Options" floating action pills with smooth
    /// spring-in. Fits side-by-side on standard/handheld cards and stacks cleanly if a
    /// narrow card or verbose locale would otherwise clip the "Options" label.
    fn card_pad_action_pills(&self, p: &egui::Painter, rect: Rect, sel: f32, can_play: bool) {
        let g_style = self.glyph_style();
        let slide_y = (1.0 - sel) * 4.0;
        let max_row_w = (rect.width() - 12.0).max(40.0);

        let opt_glyph = peerparty_launcher_ui_kit::icons::Glyph::West;
        let opt_gw = peerparty_launcher_ui_kit::icons::glyph_width(opt_glyph);
        let opt_lbl = t!("hint.options");
        let opt_gal = p.layout_no_wrap(
            opt_lbl.into(),
            theme::strong(10.5),
            TEXT.gamma_multiply(sel),
        );
        let opt_w = (opt_gw + opt_gal.size().x + 15.0).min(max_row_w);

        let play_info = can_play.then(|| {
            let play_lbl = t!("hint.play");
            let gw = peerparty_launcher_ui_kit::icons::glyph_width(
                peerparty_launcher_ui_kit::icons::Glyph::South,
            );
            let lg = p.layout_no_wrap(
                play_lbl.into(),
                theme::strong(11.0),
                Color32::WHITE.gamma_multiply(sel),
            );
            let pw = (gw + lg.size().x + 16.0).min(max_row_w);
            (gw, lg, pw)
        });

        let (play_rect, opt_rect) = pad_pill_layout(
            rect,
            play_info.as_ref().map(|(_, _, pw)| *pw),
            opt_w,
            slide_y,
        );

        if let (Some((glyph_w, lg, _)), Some(pill)) = (play_info, play_rect) {
            fx::shadow(p, pill, 12.5, 12, 3, (120.0 * sel) as u8);
            fx::glow(p, pill, 12.5, ACCENT.gamma_multiply(0.32 * sel), 8.0);
            p.rect_filled(
                pill,
                12.5,
                Color32::from_rgba_unmultiplied(16, 20, 32, (232.0 * sel) as u8),
            );
            let phi = Rect::from_min_size(
                pill.min + vec2(10.0, 1.0),
                vec2((pill.width() - 20.0).max(0.0), 1.0),
            );
            p.rect_filled(phi, 0.5, Color32::from_white_alpha((44.0 * sel) as u8));
            p.rect_stroke(
                pill,
                12.5,
                Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.65 * sel)),
                StrokeKind::Inside,
            );
            peerparty_launcher_ui_kit::icons::glyph_alpha(
                p,
                pos2(pill.left() + 6.0 + glyph_w * 0.5, pill.center().y),
                peerparty_launcher_ui_kit::icons::Glyph::South,
                g_style,
                sel,
            );
            p.galley(
                pos2(
                    pill.left() + 6.0 + glyph_w + 4.0,
                    pill.center().y - lg.size().y * 0.5,
                ),
                lg,
                Color32::WHITE,
            );
        }

        let pill = opt_rect;
        fx::shadow(p, pill, 12.5, 10, 3, (100.0 * sel) as u8);
        p.rect_filled(
            pill,
            12.5,
            Color32::from_rgba_unmultiplied(16, 20, 32, (224.0 * sel) as u8),
        );
        let phi = Rect::from_min_size(
            pill.min + vec2(10.0, 1.0),
            vec2((pill.width() - 20.0).max(0.0), 1.0),
        );
        p.rect_filled(phi, 0.5, Color32::from_white_alpha((28.0 * sel) as u8));
        p.rect_stroke(
            pill,
            12.5,
            Stroke::new(1.0, theme::line_strong().gamma_multiply(sel)),
            StrokeKind::Inside,
        );
        peerparty_launcher_ui_kit::icons::glyph_alpha(
            p,
            pos2(pill.left() + 6.0 + opt_gw * 0.5, pill.center().y),
            opt_glyph,
            g_style,
            sel,
        );
        p.with_clip_rect(pill.shrink2(vec2(4.0, 0.0))).galley(
            pos2(
                pill.left() + 6.0 + opt_gw + 4.0,
                pill.center().y - opt_gal.size().y * 0.5,
            ),
            opt_gal,
            TEXT,
        );
    }

    pub(super) fn menu(&self, ui: &mut egui::Ui, g: &Game, key: &str, actions: &mut Vec<Action>) {
        ui.set_min_width(220.0);
        ui.spacing_mut().item_spacing.y = 2.0;
        let can_play = self.sessions.running(key).is_empty()
            || self.sessions.pending.iter().any(|p| p.key == key);
        if ui
            .add_enabled_ui(can_play, |ui| {
                widgets::menu_item(ui, Some(Icon::Play), t!("game.play"), false)
            })
            .inner
            .clicked()
        {
            actions.push(Action::Play(key.into()));
            ui.close();
        }
        widgets::divider(ui);
        if widgets::menu_item(ui, Some(Icon::Folder), t!("game.show_in_folder"), false).clicked() {
            actions.push(Action::Reveal(g.exe.clone()));
            ui.close();
        }
        if widgets::menu_item(ui, Some(Icon::Code), t!("game.save_bat"), false).clicked() {
            actions.push(Action::MakeBat(key.into()));
            ui.close();
        }
        let hidden = self.hidden(key);
        if widgets::menu_item(
            ui,
            Some(Icon::Hidden),
            if hidden {
                t!("game.unhide")
            } else {
                t!("game.hide")
            },
            false,
        )
        .clicked()
        {
            actions.push(Action::Hide(key.into(), !hidden));
            ui.close();
        }
    }
}

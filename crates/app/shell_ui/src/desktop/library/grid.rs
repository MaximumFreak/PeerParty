//! Library cover-art grid layout, card painting, badges, and context menu.

use eframe::egui::{
    self, Color32, CornerRadius, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use super::chrome::{
    PadPillStyle, QuickPlayStyle, pad_pill_layout, paint_badge_galley, paint_live_badge,
    paint_pad_pill_chrome, paint_quick_play_button,
};
use crate::backend::{GameEntry as Game, GameSource as Source};
use crate::desktop::{Action, App, IconSlot, file_uri, hover_in};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT};
use peerparty_ui_kit::{fx, widgets};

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

pub(crate) struct PictureMedia<'a> {
    pub(crate) key: &'a str,
    pub(crate) cover_uri: Option<&'a str>,
    pub(crate) art_uri: Option<&'a str>,
    pub(crate) glow: Color32,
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
        media: PictureMedia<'_>,
        area: (Rect, CornerRadius),
        need: &mut Vec<String>,
    ) {
        let PictureMedia {
            key,
            cover_uri,
            art_uri,
            glow,
        } = media;
        let (rect, round) = area;
        if let Some(cover) = &g.cover {
            let uri = cover_uri.map_or_else(
                || std::borrow::Cow::Owned(file_uri(cover)),
                std::borrow::Cow::Borrowed,
            );
            egui::Image::from_uri(uri)
                .corner_radius(round)
                .fit_to_exact_size(rect.size())
                .paint_at(ui, rect);
            return;
        }
        let p = ui.painter_at(rect);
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
            let uri = art_uri.map_or_else(
                || std::borrow::Cow::Owned(file_uri(art)),
                std::borrow::Cow::Borrowed,
            );
            egui::Image::from_uri(uri)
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
                let ch = g.name.chars().next().unwrap_or('?');
                let size = side * 0.62;
                let color = Color32::from_white_alpha(170);
                let gal = cached_initial_galley(&p, ch, size, color);
                p.galley(icon_rect.center() - gal.size() * 0.5, gal, color);
            }
            None => need.push(key.to_string()),
        }
    }

    fn card(&self, ui: &mut egui::Ui, i: usize, actions: &mut Vec<Action>, need: &mut Vec<String>) {
        let Some(g) = self.lib.entries.get(i) else {
            return;
        };
        let (key, cover_uri, art_uri) = self.lib.entry_key_and_media_uris(i);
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
        self.paint_picture(
            ui,
            g,
            PictureMedia {
                key: &key,
                cover_uri: cover_uri.as_deref(),
                art_uri: art_uri.as_deref(),
                glow,
            },
            (rect, CornerRadius::same(r as u8)),
            need,
        );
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
        let galley = cached_card_title_galley(&p, &key, &g.name);
        let cut = galley.elided;
        p.galley(
            pos2(rect.left() + 12.0, rect.bottom() - 12.0 - galley.size().y),
            galley,
            TEXT,
        );
        let running = !self.sessions.running(&key).is_empty();
        self.card_badges(&p, g, &key, rect, running);

        let grid_focused = widgets::nav_mode(ui.ctx())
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
}

pub(super) enum StatusBadge {
    Live(std::sync::Arc<egui::Galley>, f32),
    Anticheat(std::sync::Arc<egui::Galley>, f32),
    Players(std::sync::Arc<egui::Galley>, f32),
    None,
}

impl StatusBadge {
    pub(super) fn width(&self) -> f32 {
        match self {
            Self::Live(_, w) | Self::Anticheat(_, w) | Self::Players(_, w) => *w,
            Self::None => 0.0,
        }
    }

    pub(super) fn paint(&self, p: &egui::Painter, pos: egui::Pos2, max_w: f32) {
        match self {
            Self::Live(gal, w) => paint_live_badge(p, pos, *w, std::sync::Arc::clone(gal)),
            Self::Anticheat(gal, _) => {
                paint_badge_galley(p, pos, std::sync::Arc::clone(gal), theme::WARN, max_w);
            }
            Self::Players(gal, _) => {
                paint_badge_galley(p, pos, std::sync::Arc::clone(gal), ACCENT, f32::INFINITY);
            }
            Self::None => {}
        }
    }
}

impl App {
    pub(super) fn resolve_status_badge(
        &self,
        p: &egui::Painter,
        key: &str,
        running: bool,
        max_w: f32,
    ) -> StatusBadge {
        let players = self.settings.options(key).players;
        let anticheat = self
            .lib
            .compat
            .get(key)
            .is_some_and(|c| c.anticheat.is_some());
        if running {
            let (gal, w) = cached_status_badge(p, max_w, CachedStatusKind::Live);
            StatusBadge::Live(gal, w)
        } else if anticheat {
            let (gal, w) = cached_status_badge(p, max_w, CachedStatusKind::Anticheat);
            StatusBadge::Anticheat(gal, w)
        } else if players > 1 {
            if (1..=16).contains(&players) {
                let (gal, w) = cached_status_badge(p, max_w, CachedStatusKind::Players(players));
                StatusBadge::Players(gal, w)
            } else {
                let gal = p.layout_no_wrap(
                    format!("{players}P"),
                    theme::strong(11.0),
                    Color32::PLACEHOLDER,
                );
                let w = gal.size().x + 14.0;
                StatusBadge::Players(gal, w)
            }
        } else {
            StatusBadge::None
        }
    }

    fn card_badges(&self, p: &egui::Painter, g: &Game, key: &str, rect: Rect, running: bool) {
        let badge = self.resolve_status_badge(p, key, running, 88.0);
        let right_badge_w = badge.width();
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
        badge.paint(p, right_pos, 88.0);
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
            fx::paint_top_hairline(p, rect, r, hi_a);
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
                fx::RimStyle {
                    r,
                    at,
                    reach: 140.0,
                    base: Color32::from_white_alpha(18),
                    color: Color32::from_white_alpha((150.0 * hot) as u8),
                    width: 1.2,
                },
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
            let alpha = if widgets::nav_mode(ui.ctx()) {
                0.55 * sel
            } else {
                sel
            };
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

        let (opt_gal, play_gal) = cached_pad_pill_galleys(p);
        let opt_glyph = peerparty_ui_kit::icons::Glyph::West;
        let opt_gw = peerparty_ui_kit::icons::glyph_width(opt_glyph);
        let opt_w = (opt_gw + opt_gal.size().x + 15.0).min(max_row_w);

        let play_info = can_play.then(|| {
            let gw = peerparty_ui_kit::icons::glyph_width(peerparty_ui_kit::icons::Glyph::South);
            let pw = (gw + play_gal.size().x + 16.0).min(max_row_w);
            (gw, play_gal, pw)
        });

        let (play_rect, opt_rect) = pad_pill_layout(
            rect,
            play_info.as_ref().map(|(_, _, pw)| *pw),
            opt_w,
            slide_y,
        );

        if let (Some((glyph_w, lg, _)), Some(pill)) = (play_info, play_rect) {
            paint_pad_pill_chrome(
                p,
                pill,
                sel,
                PadPillStyle {
                    radius: 12.5,
                    shadow_blur: 12,
                    shadow_alpha: 120.0,
                    fill_alpha: 232.0,
                    hairline_alpha: 44.0,
                    accent: true,
                },
            );
            peerparty_ui_kit::icons::glyph_alpha(
                p,
                pos2(pill.left() + 6.0 + glyph_w * 0.5, pill.center().y),
                peerparty_ui_kit::icons::Glyph::South,
                g_style,
                sel,
            );
            p.galley(
                pos2(
                    pill.left() + 6.0 + glyph_w + 4.0,
                    pill.center().y - lg.size().y * 0.5,
                ),
                lg,
                Color32::WHITE.gamma_multiply(sel),
            );
        }

        let pill = opt_rect;
        paint_pad_pill_chrome(
            p,
            pill,
            sel,
            PadPillStyle {
                radius: 12.5,
                shadow_blur: 10,
                shadow_alpha: 100.0,
                fill_alpha: 224.0,
                hairline_alpha: 28.0,
                accent: false,
            },
        );
        peerparty_ui_kit::icons::glyph_alpha(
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
            TEXT.gamma_multiply(sel),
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

struct CardTitleGalleyCache {
    ppp: u32,
    lang: &'static str,
    name: String,
    galley: std::sync::Arc<egui::Galley>,
}

fn cached_card_title_galley(
    p: &egui::Painter,
    key: &str,
    name: &str,
) -> std::sync::Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let id = egui::Id::unique(("grid-title", key));
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<std::sync::Arc<CardTitleGalleyCache>>(id)
            .filter(|c| c.ppp == ppp && c.lang == lang && c.name == name)
            .map(|c| std::sync::Arc::clone(&c.galley))
    }) {
        return hit;
    }
    let mut job =
        egui::text::LayoutJob::simple(name.to_owned(), theme::strong(14.0), TEXT, CARD_W - 24.0);
    job.wrap.max_rows = 2;
    let gal = p.layout_job(job);
    let entry = std::sync::Arc::new(CardTitleGalleyCache {
        ppp,
        lang,
        name: name.to_owned(),
        galley: std::sync::Arc::clone(&gal),
    });
    p.ctx().data_mut(|d| {
        d.insert_temp(id, entry);
    });
    gal
}

enum CachedStatusKind {
    Live,
    Anticheat,
    Players(u8),
}

struct BadgeGalleyCache {
    ppp: u32,
    lang: &'static str,
    max_w_bits: u32,
    live: (std::sync::Arc<egui::Galley>, f32),
    anticheat: (std::sync::Arc<egui::Galley>, f32),
    players: Vec<(std::sync::Arc<egui::Galley>, f32)>,
}

fn cached_status_badge(
    p: &egui::Painter,
    max_w: f32,
    kind: CachedStatusKind,
) -> (std::sync::Arc<egui::Galley>, f32) {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let max_w_bits = max_w.to_bits();
    let id = egui::Id::unique("grid-status-badge-cache");
    let cache = if let Some(c) = p.ctx().data(|d| {
        d.get_temp::<std::sync::Arc<BadgeGalleyCache>>(id)
            .filter(|c| c.ppp == ppp && c.lang == lang && c.max_w_bits == max_w_bits)
    }) {
        c
    } else {
        let live_gal =
            p.layout_no_wrap(t!("library.live").into(), theme::strong(10.5), theme::GOOD);
        let live_w = live_gal.size().x + 22.0;

        let mut ac_job = egui::text::LayoutJob::simple_singleline(
            t!("library.anticheat").into(),
            theme::strong(11.0),
            Color32::PLACEHOLDER,
        );
        ac_job.wrap = egui::text::TextWrapping::truncate_at_width((max_w - 14.0).max(20.0));
        let ac_gal = p.layout_job(ac_job);
        let ac_w = (ac_gal.size().x + 14.0).min(max_w);

        const LABELS: [&str; 16] = [
            "1P", "2P", "3P", "4P", "5P", "6P", "7P", "8P", "9P", "10P", "11P", "12P", "13P",
            "14P", "15P", "16P",
        ];
        let players = LABELS
            .iter()
            .map(|lbl| {
                let gal =
                    p.layout_no_wrap((*lbl).to_owned(), theme::strong(11.0), Color32::PLACEHOLDER);
                let w = gal.size().x + 14.0;
                (gal, w)
            })
            .collect();

        let built = std::sync::Arc::new(BadgeGalleyCache {
            ppp,
            lang,
            max_w_bits,
            live: (live_gal, live_w),
            anticheat: (ac_gal, ac_w),
            players,
        });
        p.ctx().data_mut(|d| {
            d.insert_temp(id, std::sync::Arc::clone(&built));
        });
        built
    };
    match kind {
        CachedStatusKind::Live => (std::sync::Arc::clone(&cache.live.0), cache.live.1),
        CachedStatusKind::Anticheat => {
            (std::sync::Arc::clone(&cache.anticheat.0), cache.anticheat.1)
        }
        CachedStatusKind::Players(n) => (n as usize)
            .checked_sub(1)
            .and_then(|idx| cache.players.get(idx))
            .map_or_else(
                || (std::sync::Arc::clone(&cache.live.0), cache.live.1),
                |(g, w)| (std::sync::Arc::clone(g), *w),
            ),
    }
}

struct PadPillGalleyCache {
    ppp: u32,
    lang: &'static str,
    opt: std::sync::Arc<egui::Galley>,
    play: std::sync::Arc<egui::Galley>,
}

fn cached_pad_pill_galleys(
    p: &egui::Painter,
) -> (std::sync::Arc<egui::Galley>, std::sync::Arc<egui::Galley>) {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let id = egui::Id::unique("grid-pad-pill-galley-cache");
    if let Some(c) = p.ctx().data(|d| {
        d.get_temp::<std::sync::Arc<PadPillGalleyCache>>(id)
            .filter(|c| c.ppp == ppp && c.lang == lang)
    }) {
        return (
            std::sync::Arc::clone(&c.opt),
            std::sync::Arc::clone(&c.play),
        );
    }
    let opt = p.layout_no_wrap(
        t!("hint.options").into(),
        theme::strong(10.5),
        Color32::PLACEHOLDER,
    );
    let play = p.layout_no_wrap(
        t!("hint.play").into(),
        theme::strong(11.0),
        Color32::PLACEHOLDER,
    );
    p.ctx().data_mut(|d| {
        d.insert_temp(
            id,
            std::sync::Arc::new(PadPillGalleyCache {
                ppp,
                lang,
                opt: std::sync::Arc::clone(&opt),
                play: std::sync::Arc::clone(&play),
            }),
        );
    });
    (opt, play)
}

const MAX_INITIAL_GALLEY_CACHE: usize = 256;

type InitialGalleyKey = (char, u32, Color32, u32, u64);

pub(super) fn cached_initial_galley(
    p: &egui::Painter,
    ch: char,
    size: f32,
    color: Color32,
) -> std::sync::Arc<egui::Galley> {
    let key: InitialGalleyKey = (
        ch,
        size.to_bits(),
        color,
        p.ctx().pixels_per_point().to_bits(),
        theme::font_gen(),
    );
    let cache_id = egui::Id::unique("lib-initial-galleys");
    if let Some(gal) = p.ctx().data_mut(|d| {
        d.get_temp_mut_or_insert_with(
            cache_id,
            std::collections::HashMap::<InitialGalleyKey, std::sync::Arc<egui::Galley>>::new,
        )
        .get(&key)
        .cloned()
    }) {
        return gal;
    }
    let gal = p.layout_no_wrap(ch.to_uppercase().to_string(), theme::strong(size), color);
    p.ctx().data_mut(|d| {
        let map = d.get_temp_mut_or_insert_with(
            cache_id,
            std::collections::HashMap::<InitialGalleyKey, std::sync::Arc<egui::Galley>>::new,
        );
        if map.len() >= MAX_INITIAL_GALLEY_CACHE {
            map.clear();
        }
        map.insert(key, std::sync::Arc::clone(&gal));
    });
    gal
}

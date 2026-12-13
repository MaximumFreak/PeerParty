//! The library: search, filters, and the games as covers (or a list). A card lights up
//! where the pointer is and its edge catches that light; the selected one glows.

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use super::icons::Icon;
use super::scan::{Game, Source};
use super::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};
use super::{Action, App, Category, IconSlot, file_uri, first_focus, fx, hover_in, widgets};
use crate::t;

const CARD_W: f32 = 164.0;
const CARD_H: f32 = 246.0;
const GAP: f32 = 18.0;
/// Room around the covers inside the grid's scroll area, for a hovered or selected
/// card's grown edge and glow (2.5 + 14): the area reaches this far past the content
/// column on the left and right (into the page's margin), so the covers still line up
/// with the search box above them.
const GRID_PAD: f32 = 18.0;
/// The same for the list's rows and their 12-point focus ring bloom + outer stroke.
const LIST_PAD: f32 = 16.0;
const ROW_H: f32 = 56.0;
/// The top bar's buttons (list / grid, rescan, Add) with their gaps: with Add's label,
/// and with its icon alone.
const TOP_BUTTONS: f32 = 170.0;
const TOP_BUTTONS_COMPACT: f32 = 130.0;
/// The search box: as narrow as it gets, where it's wide enough for its hint, and as
/// wide as it gets.
const SEARCH_MIN: f32 = 96.0;
const SEARCH_HINT_MIN: f32 = 220.0;
const SEARCH_MAX: f32 = 460.0;

/// The search box's width in a top bar `available` wide, and whether Add goes without
/// its label to make room for it.
fn top_bar_fit(available: f32) -> (f32, bool) {
    let compact = available - TOP_BUTTONS < SEARCH_HINT_MIN;
    let buttons = if compact {
        TOP_BUTTONS_COMPACT
    } else {
        TOP_BUTTONS
    };
    ((available - buttons).clamp(SEARCH_MIN, SEARCH_MAX), compact)
}

impl App {
    pub(super) fn library(&mut self, ui: &mut egui::Ui) {
        self.lib.top_bar_ids.clear();
        self.lib.chip_ids.clear();
        self.lib.steamos_banner_ids.clear();
        self.lib.steamos_banner_first = None;
        self.lib.empty_state_first = None;
        ui.add_space(20.0);
        ui.push_id("lib-top-bar", |ui| self.top_bar(ui));
        ui.add_space(10.0);
        ui.push_id("lib-chips", |ui| self.chips(ui));
        ui.push_id("lib-steamos-banner", |ui| {
            if self.show_steamos_prompt() {
                ui.add_space(10.0);
                self.steamos_banner(ui);
            }
        });
        // The scroll areas' own room (GRID_PAD / LIST_PAD) makes up the gap below the chips.
        ui.push_id("lib-items", |ui| {
            if self.settings.list_view {
                self.list(ui);
            } else {
                self.grid(ui);
            }
        });
    }

    fn steamos_banner(&mut self, ui: &mut egui::Ui) {
        let mut accept = false;
        let mut not_now = false;
        let mut dont_ask = false;
        let busy = self.steamos.install.is_installing();
        let out = egui::Frame::new()
            .fill(theme::CARD)
            .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.45)))
            .corner_radius(CornerRadius::same(12))
            .inner_margin(Margin::symmetric(14, 12))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 10.0;
                    let (ir, _) = ui.allocate_exact_size(vec2(28.0, 28.0), Sense::hover());
                    ui.painter().rect_filled(
                        ir,
                        CornerRadius::same(8),
                        ACCENT.gamma_multiply(0.16),
                    );
                    Icon::Gamepad.paint(ui.painter(), ir.center(), 16.0, ACCENT_HI);
                    ui.vertical(|ui| {
                        ui.label(
                            egui::RichText::new(t!("steamos.prompt_title"))
                                .font(theme::strong(13.5))
                                .color(TEXT),
                        );
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(t!("steamos.prompt_sub"))
                                    .size(12.0)
                                    .color(TEXT2),
                            )
                            .wrap(),
                        );
                    });
                });
                ui.add_space(8.0);
                if busy {
                    ui.horizontal(|ui| {
                        widgets::spinner(ui, 14.0, ACCENT_HI);
                        ui.label(
                            egui::RichText::new(t!("steamos.installing"))
                                .size(12.5)
                                .color(TEXT2),
                        );
                    });
                } else {
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        let r_add = widgets::button(
                            ui,
                            Some(Icon::Add),
                            t!("steamos.add_button"),
                            widgets::Kind::Primary,
                        );
                        self.lib.steamos_banner_first = Some(r_add.id);
                        self.lib.steamos_banner_ids.insert(r_add.id);
                        if r_add.clicked() {
                            accept = true;
                        }
                        let r_later = widgets::button(
                            ui,
                            None,
                            t!("steamos.not_now"),
                            widgets::Kind::Secondary,
                        );
                        self.lib.steamos_banner_ids.insert(r_later.id);
                        if r_later.clicked() {
                            not_now = true;
                        }
                        let r_never =
                            widgets::button(ui, None, t!("steamos.dont_ask"), widgets::Kind::Ghost);
                        self.lib.steamos_banner_ids.insert(r_never.id);
                        if r_never.clicked() {
                            dont_ask = true;
                        }
                    });
                }
            });
        let r = out.response.rect;
        let top_hi = Rect::from_min_size(
            r.min + vec2(12.0, 1.0),
            vec2((r.width() - 24.0).max(0.0), 1.0),
        );
        ui.painter()
            .rect_filled(top_hi, 0.5, Color32::from_white_alpha(24));
        if accept {
            self.start_steamos_install();
        } else if not_now {
            self.steamos.install = super::SteamOsInstall::Deferred;
        } else if dont_ask {
            self.settings.steamos_prompt_dismissed = true;
            self.settings.steamos_prompt_dismissed_version =
                Some(crate::steamos::current_build_id());
            self.save_settings();
        }
    }

    fn top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            // The buttons on the right keep their room. In a narrow window with a game's
            // panel open there's little left: Add loses its label and the search box its
            // hint, rather than one being drawn over the other.
            let (w, compact) = top_bar_fit(ui.available_width());
            let hint = if w >= SEARCH_HINT_MIN {
                t!("library.search")
            } else {
                ""
            };
            let search = ui.add(
                egui::TextEdit::singleline(&mut self.lib.search)
                    .hint_text(egui::RichText::new(hint).color(TEXT3))
                    .desired_width(w)
                    .margin(Margin {
                        left: 36,
                        right: 36,
                        top: 9,
                        bottom: 9,
                    })
                    .background_color(theme::FIELD),
            );
            if search.has_focus() && widgets::pad_mode(ui.ctx()) {
                ui.memory_mut(|m| m.set_focus_lock_filter(search.id, egui::EventFilter::default()));
            }
            super::nav::register_with(
                ui,
                &search,
                super::nav::NavFlags {
                    locks_horizontal: !widgets::pad_mode(ui.ctx()),
                    locks_vertical: false,
                },
            );
            let foc = theme::anim(ui.ctx(), search.id.with("foc"), search.has_focus());
            let shot = theme::anim(ui.ctx(), search.id.with("hot"), search.hovered());
            if shot > 0.01 {
                ui.painter().rect_stroke(
                    search.rect,
                    6.0,
                    Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), shot)),
                    StrokeKind::Inside,
                );
            }
            if foc > 0.01 {
                fx::glow(
                    ui.painter(),
                    search.rect,
                    6.0,
                    ACCENT.gamma_multiply(0.26 * foc),
                    8.0,
                );
                ui.painter().rect_stroke(
                    search.rect,
                    6.0,
                    Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.62 * foc)),
                    StrokeKind::Inside,
                );
            }
            Icon::Search.paint(
                ui.painter(),
                search.rect.left_center() + vec2(18.0, 0.0),
                15.0,
                theme::mix(TEXT3, ACCENT_HI, foc),
            );
            if !self.lib.search.is_empty() {
                let cr = Rect::from_center_size(
                    pos2(search.rect.right() - 17.0, search.rect.center().y),
                    Vec2::splat(22.0),
                );
                let cresp = ui
                    .interact(cr, search.id.with("clear"), Sense::click())
                    .on_hover_cursor(egui::CursorIcon::PointingHand)
                    .on_hover_text(t!("common.clear"));
                let chot = theme::anim(
                    ui.ctx(),
                    cresp.id.with("hot"),
                    cresp.hovered() || widgets::is_focused(&cresp),
                );
                let cpress = theme::anim(
                    ui.ctx(),
                    cresp.id.with("down"),
                    cresp.is_pointer_button_down_on(),
                );
                if chot > 0.01 {
                    ui.painter().circle_filled(
                        cr.center(),
                        10.0,
                        Color32::from_white_alpha((22.0 * chot) as u8),
                    );
                }
                Icon::Close.paint(
                    ui.painter(),
                    cr.center() + vec2(0.0, 0.6 * cpress),
                    11.5,
                    theme::mix(TEXT2, TEXT, chot),
                );
                widgets::ring(ui, &cresp, 10.0);
                self.lib.top_bar_ids.insert(cresp.id);
                if cresp.clicked() {
                    self.lib.search.clear();
                }
            } else if !search.has_focus() && w >= SEARCH_HINT_MIN {
                let p = ui.painter();
                if self.nav.pad_mode {
                    let gw = super::icons::glyph_width(super::icons::Glyph::Back);
                    super::icons::glyph(
                        p,
                        pos2(
                            search.rect.right() - gw * 0.5 - 10.0,
                            search.rect.center().y,
                        ),
                        super::icons::Glyph::Back,
                        self.glyph_style(),
                    );
                } else {
                    let kg = p.layout_no_wrap("Ctrl+F".into(), theme::strong(10.0), TEXT3);
                    let kr = Rect::from_center_size(
                        pos2(
                            search.rect.right() - kg.size().x * 0.5 - 12.0,
                            search.rect.center().y,
                        ),
                        vec2(kg.size().x + 10.0, 18.0),
                    );
                    p.rect_filled(
                        kr.translate(vec2(0.0, 1.0)),
                        CornerRadius::same(4),
                        Color32::from_black_alpha(70),
                    );
                    p.rect_filled(kr, CornerRadius::same(4), theme::CARD_HI);
                    let khi = Rect::from_min_size(
                        kr.min + vec2(3.0, 1.0),
                        vec2((kr.width() - 6.0).max(0.0), 1.0),
                    );
                    p.rect_filled(khi, 0.5, Color32::from_white_alpha(24));
                    p.rect_stroke(
                        kr,
                        CornerRadius::same(4),
                        Stroke::new(1.0, theme::line_strong()),
                        StrokeKind::Inside,
                    );
                    p.galley(kr.center() - kg.size() * 0.5, kg, TEXT3);
                }
            }
            self.lib.search_id = Some(search.id);
            self.lib.top_bar_ids.insert(search.id);
            if std::mem::take(&mut self.lib.focus_search) {
                search.request_focus();
            }
            if self.lib.scanning {
                widgets::spinner(ui, 16.0, TEXT3);
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.push_id("lib-top-actions", |ui| {
                    let add = widgets::button(
                        ui,
                        Some(Icon::Add),
                        if compact { "" } else { t!("library.add") },
                        widgets::Kind::Primary,
                    );
                    let add = if compact {
                        add.on_hover_text(t!("library.add"))
                    } else {
                        add
                    };
                    self.lib.top_bar_ids.insert(add.id);
                    egui::Popup::menu(&add).show(|ui| {
                        ui.set_min_width(240.0);
                        if widgets::menu_item(ui, Some(Icon::Add), t!("library.add_game"), false)
                            .clicked()
                        {
                            ui.close();
                            self.add_game();
                        }
                        if widgets::menu_item(
                            ui,
                            Some(Icon::Folder),
                            t!("library.add_folder"),
                            false,
                        )
                        .clicked()
                        {
                            ui.close();
                            self.add_folder();
                        }
                    });
                    let r = widgets::icon_button(ui, Icon::Refresh, t!("library.rescan"));
                    self.lib.top_bar_ids.insert(r.id);
                    if r.clicked() {
                        self.rescan();
                    }
                    let (icon, tip) = if self.settings.list_view {
                        (Icon::Grid, t!("library.grid_view"))
                    } else {
                        (Icon::List, t!("library.list_view"))
                    };
                    let r = widgets::icon_button(ui, icon, tip);
                    self.lib.top_bar_ids.insert(r.id);
                    if r.clicked() {
                        self.settings.list_view = !self.settings.list_view;
                        self.save_settings();
                    }
                });
            });
        });
    }

    fn chips(&mut self, ui: &mut egui::Ui) {
        let cats = self.categories();
        if !cats.iter().any(|(c, _)| *c == self.lib.category) {
            self.lib.category = Category::All;
        }
        let show_bumpers = self.nav.pad_mode && !self.shell.embedded_live_session && cats.len() > 1;
        let g_style = self.glyph_style();
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if show_bumpers {
                let gw = super::icons::glyph_width(super::icons::Glyph::Lb);
                let (gr, _) = ui.allocate_exact_size(vec2(gw, 28.0), Sense::hover());
                super::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    super::icons::Glyph::Lb,
                    g_style,
                    0.85,
                );
            }
            for (c, n) in cats {
                let label = match c {
                    Category::All => t!("filter.all"),
                    Category::Recent => t!("filter.recent"),
                    Category::Multiplayer => t!("filter.multiplayer"),
                    Category::Hidden => t!("filter.hidden"),
                    Category::Source(s) => super::source_name(s),
                };
                let lit = self.lib.shown() == c;
                let r = widgets::chip(ui, label, Some(n), lit);
                self.lib.chip_ids.insert(r.id);
                if lit {
                    first_focus(&r, &mut self.nav.focus_first);
                }
                if r.clicked() {
                    self.lib.pick_category(c);
                }
            }
            if show_bumpers {
                let gw = super::icons::glyph_width(super::icons::Glyph::Rb);
                let (gr, _) = ui.allocate_exact_size(vec2(gw, 28.0), Sense::hover());
                super::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    super::icons::Glyph::Rb,
                    g_style,
                    0.85,
                );
            }
        });
    }

    /// The scroll offset that brings row `row` of `row_h` (after `pad` at the top) into
    /// a view `view_h` tall.
    fn offset_for(
        &self,
        ui: &egui::Ui,
        id: egui::Id,
        row: usize,
        row_h: f32,
        pad: f32,
        view_h: f32,
    ) -> Option<f32> {
        let cur =
            egui::scroll_area::State::load(ui.ctx(), id).map_or(0.0, |s| s.clamped_offset().y);
        let y = row as f32 * row_h;
        if y < cur {
            Some(y)
        } else if y + row_h + 2.0 * pad > cur + view_h {
            Some(y + row_h + 2.0 * pad - view_h)
        } else {
            None
        }
    }

    fn grid(&mut self, ui: &mut egui::Ui) {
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
            if scroll_to {
                let at = self.lib.selected.as_ref().and_then(|k| {
                    visible
                        .iter()
                        .position(|&i| self.lib.entry_key(i).as_ref() == k.as_str())
                });
                if let Some(o) = at.and_then(|a| {
                    self.offset_for(
                        ui,
                        ui.make_persistent_id("grid"),
                        a / cols,
                        CARD_H + GAP,
                        GRID_PAD,
                        ui.available_height(),
                    )
                }) {
                    area = area.vertical_scroll_offset(o);
                }
            }
            area.show_rows(ui, CARD_H + GAP, rows, |ui, range| {
                if self.nav.pad_scroll_y.abs() > 1.0
                    && self.modals.input_stage.is_none()
                    && self.should_scroll_library(ui.ctx())
                {
                    let dy = self.nav.pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
                    ui.scroll_with_delta_animation(
                        vec2(0.0, dy),
                        egui::style::ScrollAnimation::none(),
                    );
                }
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
    pub(super) fn paint_picture(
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
        let resp = ui.interact(rect, id, Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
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
        let players = self.settings.options(&key).players;
        let anticheat = self
            .lib
            .compat
            .get(key.as_ref())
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
            &p,
            rect.left_top() + vec2(10.0, 10.0),
            self.origin(g, &key),
            TEXT,
            true,
            origin_max_w,
        );
        if anticheat && !running {
            widgets::badge_capped(
                &p,
                pos2(rect.right() - 10.0 - right_badge_w, rect.top() + 10.0),
                ac_lbl,
                theme::WARN,
                false,
                88.0,
            );
        } else if players > 1 && !running {
            widgets::badge(
                &p,
                pos2(rect.right() - 10.0 - right_badge_w, rect.top() + 10.0),
                &format!("{players}P"),
                ACCENT,
                false,
            );
        }
        if running {
            let lr = Rect::from_min_size(
                pos2(rect.right() - 10.0 - right_badge_w, rect.top() + 10.0),
                vec2(right_badge_w, 20.0),
            );
            p.rect_filled(lr, 10.0, Color32::from_black_alpha(185));
            p.rect_stroke(
                lr,
                10.0,
                Stroke::new(1.0, theme::GOOD.gamma_multiply(0.6)),
                StrokeKind::Inside,
            );
            fx::dot(&p, pos2(lr.left() + 9.5, lr.center().y), 3.2, theme::GOOD);
            p.text(
                pos2(lr.left() + 16.5, lr.center().y),
                Align2::LEFT_CENTER,
                live_lbl,
                theme::strong(10.5),
                theme::GOOD,
            );
        }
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
                &p,
                rect,
                r,
                at,
                150.0,
                Color32::from_white_alpha((30.0 * hot) as u8),
            );
            fx::rim(
                &p,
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
        let grid_focused = widgets::nav_mode()
            && ui.ctx().memory(|m| m.focused()).is_none()
            && self.modals.input_stage.is_none()
            && !egui::Popup::is_any_open(ui.ctx());
        let widget_focused = widgets::is_focused(&resp)
            && self.modals.welcome.is_none()
            && self.modals.input_stage.is_none()
            && self.modals.pending_switch_game.is_none()
            && !egui::Popup::is_any_open(ui.ctx());
        if (selected && grid_focused) || widget_focused {
            fx::focus_ring(&p, rect, r);
        } else if sel > 0.0 {
            let alpha = if widgets::nav_mode() { 0.55 * sel } else { sel };
            p.rect_stroke(
                rect,
                r,
                Stroke::new(2.0, ACCENT_HI.gamma_multiply(alpha)),
                StrokeKind::Inside,
            );
        }
        let mut quick_played = false;
        let can_play = !running
            || self
                .sessions
                .pending
                .iter()
                .any(|pend| pend.key == key.as_ref());
        if self.nav.pad_mode && sel > 0.02 && grid_focused && self.modals.welcome.is_none() {
            // Flagship console-style "[A] Play" + "[X] Options" floating action pills with smooth spring-in.
            // Fits side-by-side on standard/handheld cards and stacks cleanly if a narrow card
            // or verbose locale would otherwise clip the "Options" label.
            let g_style = self.glyph_style();
            let slide_y = (1.0 - sel) * 4.0;
            let pill_h = 25.0;
            let h_gap = 5.0;
            let v_gap = 4.0;
            let max_row_w = (rect.width() - 12.0).max(40.0);

            let opt_glyph = super::icons::Glyph::West;
            let opt_gw = super::icons::glyph_width(opt_glyph);
            let opt_lbl = t!("hint.options");
            let opt_gal = p.layout_no_wrap(
                opt_lbl.into(),
                theme::strong(10.5),
                TEXT.gamma_multiply(sel),
            );
            let opt_w = (opt_gw + opt_gal.size().x + 15.0).min(max_row_w);

            let play_info = can_play.then(|| {
                let play_lbl = t!("hint.play");
                let gw = super::icons::glyph_width(super::icons::Glyph::South);
                let lg = p.layout_no_wrap(
                    play_lbl.into(),
                    theme::strong(11.0),
                    Color32::WHITE.gamma_multiply(sel),
                );
                let pw = (gw + lg.size().x + 16.0).min(max_row_w);
                (gw, lg, pw)
            });

            let side_by_side = play_info
                .as_ref()
                .is_none_or(|(_, _, pw)| *pw + h_gap + opt_w <= max_row_w);
            let bottom_y = rect.bottom() - 78.0 + slide_y;

            let (play_rect, opt_rect) = if let Some((_, _, pw)) = &play_info {
                if side_by_side {
                    let total_w = *pw + h_gap + opt_w;
                    let sx = (rect.center().x - total_w * 0.5).clamp(
                        rect.left() + 6.0,
                        (rect.right() - 6.0 - total_w).max(rect.left() + 6.0),
                    );
                    (
                        Some(Rect::from_min_size(pos2(sx, bottom_y), vec2(*pw, pill_h))),
                        Rect::from_min_size(pos2(sx + *pw + h_gap, bottom_y), vec2(opt_w, pill_h)),
                    )
                } else {
                    let px = (rect.center().x - *pw * 0.5).clamp(
                        rect.left() + 6.0,
                        (rect.right() - 6.0 - *pw).max(rect.left() + 6.0),
                    );
                    let ox = (rect.center().x - opt_w * 0.5).clamp(
                        rect.left() + 6.0,
                        (rect.right() - 6.0 - opt_w).max(rect.left() + 6.0),
                    );
                    (
                        Some(Rect::from_min_size(
                            pos2(px, bottom_y - pill_h - v_gap),
                            vec2(*pw, pill_h),
                        )),
                        Rect::from_min_size(pos2(ox, bottom_y), vec2(opt_w, pill_h)),
                    )
                }
            } else {
                let ox = (rect.center().x - opt_w * 0.5).clamp(
                    rect.left() + 6.0,
                    (rect.right() - 6.0 - opt_w).max(rect.left() + 6.0),
                );
                (
                    None,
                    Rect::from_min_size(pos2(ox, bottom_y), vec2(opt_w, pill_h)),
                )
            };

            if let (Some((glyph_w, lg, _)), Some(pill)) = (play_info, play_rect) {
                fx::shadow(&p, pill, 12.5, 12, 3, (120.0 * sel) as u8);
                fx::glow(&p, pill, 12.5, ACCENT.gamma_multiply(0.32 * sel), 8.0);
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
                super::icons::glyph_alpha(
                    &p,
                    pos2(pill.left() + 6.0 + glyph_w * 0.5, pill.center().y),
                    super::icons::Glyph::South,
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

            {
                let pill = opt_rect;
                fx::shadow(&p, pill, 12.5, 10, 3, (100.0 * sel) as u8);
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
                super::icons::glyph_alpha(
                    &p,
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
        }
        if !self.nav.pad_mode && hot > 0.05 && can_play && self.modals.welcome.is_none() {
            let qp_center = pos2(rect.right() - 24.0, rect.bottom() - 66.0);
            let qp = Rect::from_center_size(qp_center, Vec2::splat(32.0));
            let qp_resp = ui
                .interact(qp, resp.id.with("quick-play"), Sense::click())
                .on_hover_cursor(egui::CursorIcon::PointingHand)
                .on_hover_text(t!("game.play"));
            let qhot = theme::anim(ui.ctx(), resp.id.with("qhot"), qp_resp.hovered());
            let qpress = theme::anim(
                ui.ctx(),
                resp.id.with("qdown"),
                qp_resp.is_pointer_button_down_on(),
            );
            let qr = 16.0 - 0.6 * qpress;
            let fill = theme::mix(
                theme::mix(ACCENT, ACCENT_HI, 0.35 * qhot),
                theme::BG,
                0.16 * qpress,
            );
            fx::glow(
                &p,
                qp,
                16.0,
                ACCENT.gamma_multiply((0.35 + 0.25 * qhot) * (1.0 - 0.35 * qpress) * hot),
                10.0 * (1.0 - 0.3 * qpress),
            );
            p.circle_filled(qp.center(), qr, fill.gamma_multiply(hot));
            p.circle_stroke(
                qp.center(),
                qr,
                Stroke::new(
                    1.0,
                    Color32::from_white_alpha((95.0 * (1.0 - 0.35 * qpress) * hot) as u8),
                ),
            );
            Icon::Play.paint(
                &p,
                qp.center() + vec2(1.0, 0.6 * qpress),
                14.0,
                Color32::WHITE.gamma_multiply(hot),
            );
            if qp_resp.clicked() {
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

    fn menu(&self, ui: &mut egui::Ui, g: &Game, key: &str, actions: &mut Vec<Action>) {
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

    fn list(&mut self, ui: &mut egui::Ui) {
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
        let pad_glyph_w = super::icons::glyph_width(super::icons::Glyph::South);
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
        widgets::bleed(ui, LIST_PAD, |ui| {
            let mut area = widgets::vscroll()
                .id_salt("list")
                .auto_shrink([false, false]);
            if scroll_to {
                let at = self.lib.selected.as_ref().and_then(|k| {
                    visible
                        .iter()
                        .position(|&i| self.lib.entry_key(i).as_ref() == k.as_str())
                });
                if let Some(o) = at.and_then(|a| {
                    self.offset_for(
                        ui,
                        ui.make_persistent_id("list"),
                        a,
                        ROW_H,
                        LIST_PAD,
                        ui.available_height(),
                    )
                }) {
                    area = area.vertical_scroll_offset(o);
                }
            }
            area.show_rows(ui, ROW_H, visible.len(), |ui, range| {
                if self.nav.pad_scroll_y.abs() > 1.0
                    && self.modals.input_stage.is_none()
                    && self.should_scroll_library(ui.ctx())
                {
                    let dy = self.nav.pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
                    ui.scroll_with_delta_animation(
                        vec2(0.0, dy),
                        egui::style::ScrollAnimation::none(),
                    );
                }
                // Room at the top in every pass, so a row's place doesn't depend on which rows
                // are drawn; and at the left, where the scroll area starts before the column.
                ui.add_space(LIST_PAD);
                let last = range.end == visible.len();
                for &i in &visible[range] {
                    let g = &self.lib.entries[i];
                    let key = self.lib.entry_key(i);
                    let row_id = ui.make_persistent_id(("lib-row", key.as_ref()));
                    let (rect, resp) = ui
                        .horizontal(|ui| {
                            ui.add_space(LIST_PAD);
                            let (r, _) =
                                ui.allocate_exact_size(vec2(width, ROW_H - 6.0), Sense::hover());
                            (r, ui.interact(r, row_id, Sense::click()))
                        })
                        .inner;
                    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
                    widgets::scroll_focused_into_view(ui, &resp);
                    let selected = self.lib.selected.as_deref() == Some(key.as_ref());
                    let running = !self.sessions.running(&key).is_empty();
                    let can_play = !running
                        || self
                            .sessions
                            .pending
                            .iter()
                            .any(|pend| pend.key == key.as_ref());
                    let qp_rect = Rect::from_center_size(
                        pos2(rect.right() - 26.0, rect.center().y),
                        Vec2::splat(28.0),
                    );
                    let qp_hovered = can_play
                        && self.modals.welcome.is_none()
                        && hover_in(ui, qp_rect).is_some();
                    let hot =
                        theme::anim(ui.ctx(), resp.id.with("hot"), resp.hovered() || qp_hovered);
                    let sel = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
                    let press = theme::anim(
                        ui.ctx(),
                        resp.id.with("down"),
                        resp.is_pointer_button_down_on(),
                    );
                    let p = ui.painter().clone();
                    if sel > 0.01 {
                        let aura = theme::mix(ACCENT, self.icons.glow_of(g, &key), 0.35);
                        fx::glow(
                            &p,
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
                        fx::gradient(&p, rect, 10.0, false, &[(0.0, left_col), (1.0, right_col)]);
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
                            &p,
                            rect,
                            10.0,
                            at,
                            220.0,
                            Color32::from_white_alpha((14.0 * hot) as u8),
                        );
                    }
                    let widget_focused = widgets::is_focused(&resp)
                        && self.modals.welcome.is_none()
                        && self.modals.input_stage.is_none()
                        && self.modals.pending_switch_game.is_none()
                        && !egui::Popup::is_any_open(ui.ctx());
                    if (selected && list_focused) || widget_focused {
                        fx::focus_ring(&p, rect, 10.0);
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
                    let icon = Rect::from_min_size(
                        rect.min + vec2(10.0, 7.0),
                        Vec2::splat(rect.height() - 14.0),
                    );
                    match self.icons.icons.get(key.as_ref()) {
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
                            let glow = self.icons.glow_of(g, &key);
                            fx::gradient(
                                &p,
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
                    let show_pad_play = self.nav.pad_mode
                        && sel > 0.02
                        && list_focused
                        && can_play
                        && self.modals.welcome.is_none();
                    let show_qp = !self.nav.pad_mode
                        && hot > 0.05
                        && can_play
                        && self.modals.welcome.is_none();
                    let pad_lg = if show_pad_play {
                        Some(p.layout_no_wrap(
                            pad_play_lbl.into(),
                            theme::strong(11.5),
                            Color32::WHITE.gamma_multiply(sel),
                        ))
                    } else {
                        None
                    };
                    let qp_reserve = if uniform_pad_pill_w > 0.0 {
                        uniform_pad_pill_w + 10.0
                    } else if !self.nav.pad_mode && can_play && self.modals.welcome.is_none() {
                        36.0 * hot
                    } else {
                        0.0
                    };
                    let origin = self.origin(g, &key);
                    let bw = (p
                        .layout_no_wrap(origin.to_string(), theme::strong(11.0), TEXT)
                        .size()
                        .x
                        + 14.0)
                        .min(110.0);
                    let players = self.settings.options(&key).players;
                    let anticheat = self
                        .lib
                        .compat
                        .get(key.as_ref())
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
                    let right_anchor = rect.right() - 14.0 - qp_reserve;
                    let badge_left = right_anchor - bw - extra_right;
                    let tx = icon.right() + 12.0;
                    let text_w = (badge_left - tx - 12.0).max(40.0);
                    let clip = Rect::from_min_max(
                        pos2(tx, rect.top()),
                        pos2((badge_left - 8.0).max(tx), rect.bottom()),
                    );
                    let mut name_job = egui::text::LayoutJob::simple_singleline(
                        g.name.clone(),
                        theme::strong(14.5),
                        TEXT,
                    );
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
                    widgets::badge_capped(
                        &p,
                        pos2(right_anchor - bw, rect.center().y - 10.0),
                        origin,
                        TEXT2,
                        false,
                        110.0,
                    );
                    if running {
                        let lr = Rect::from_min_size(
                            pos2(right_anchor - bw - 6.0 - live_w, rect.center().y - 10.0),
                            vec2(live_w, 20.0),
                        );
                        p.rect_filled(lr, 10.0, Color32::from_black_alpha(185));
                        p.rect_stroke(
                            lr,
                            10.0,
                            Stroke::new(1.0, theme::GOOD.gamma_multiply(0.6)),
                            StrokeKind::Inside,
                        );
                        fx::dot(&p, pos2(lr.left() + 9.5, lr.center().y), 3.2, theme::GOOD);
                        p.text(
                            pos2(lr.left() + 16.5, lr.center().y),
                            Align2::LEFT_CENTER,
                            live_lbl,
                            theme::strong(10.5),
                            theme::GOOD,
                        );
                    } else if ac_w > 0.0 {
                        widgets::badge_capped(
                            &p,
                            pos2(right_anchor - bw - 6.0 - ac_w, rect.center().y - 10.0),
                            ac_lbl,
                            theme::WARN,
                            false,
                            110.0,
                        );
                    } else if pw > 0.0 {
                        widgets::badge(
                            &p,
                            pos2(right_anchor - bw - 6.0 - pw, rect.center().y - 10.0),
                            &format!("{players}P"),
                            ACCENT,
                            false,
                        );
                    }
                    if let Some(lg) = pad_lg {
                        let slide_x = (1.0 - sel) * 4.0;
                        let pill = Rect::from_min_size(
                            pos2(
                                rect.right() - 12.0 - uniform_pad_pill_w + slide_x,
                                rect.center().y - 13.0,
                            ),
                            vec2(uniform_pad_pill_w, 26.0),
                        );
                        fx::shadow(&p, pill, 13.0, 12, 3, (120.0 * sel) as u8);
                        fx::glow(&p, pill, 13.0, ACCENT.gamma_multiply(0.32 * sel), 8.0);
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
                        super::icons::glyph_alpha(
                            &p,
                            pos2(pill.left() + 8.0 + pad_glyph_w * 0.5, pill.center().y),
                            super::icons::Glyph::South,
                            self.glyph_style(),
                            sel,
                        );
                        p.galley(
                            pos2(
                                pill.left() + 8.0 + pad_glyph_w + 5.0,
                                pill.center().y - lg.size().y * 0.5,
                            ),
                            lg,
                            Color32::WHITE,
                        );
                    }
                    let mut quick_played = false;
                    if show_qp {
                        let qp_resp = ui
                            .interact(qp_rect, resp.id.with("quick-play"), Sense::click())
                            .on_hover_cursor(egui::CursorIcon::PointingHand)
                            .on_hover_text(t!("game.play"));
                        let qhot = theme::anim(ui.ctx(), resp.id.with("qhot"), qp_resp.hovered());
                        let qpress = theme::anim(
                            ui.ctx(),
                            resp.id.with("qdown"),
                            qp_resp.is_pointer_button_down_on(),
                        );
                        let qr = 14.0 - 0.5 * qpress;
                        let fill = theme::mix(
                            theme::mix(ACCENT, ACCENT_HI, 0.35 * qhot),
                            theme::BG,
                            0.16 * qpress,
                        );
                        fx::glow(
                            &p,
                            qp_rect,
                            14.0,
                            ACCENT
                                .gamma_multiply((0.32 + 0.25 * qhot) * (1.0 - 0.35 * qpress) * hot),
                            8.0 * (1.0 - 0.3 * qpress),
                        );
                        p.circle_filled(qp_rect.center(), qr, fill.gamma_multiply(hot));
                        p.circle_stroke(
                            qp_rect.center(),
                            qr,
                            Stroke::new(
                                1.0,
                                Color32::from_white_alpha(
                                    (95.0 * (1.0 - 0.35 * qpress) * hot) as u8,
                                ),
                            ),
                        );
                        Icon::Play.paint(
                            &p,
                            qp_rect.center() + vec2(1.0, 0.5 * qpress),
                            12.5,
                            Color32::WHITE.gamma_multiply(hot),
                        );
                        if qp_resp.clicked() {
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
                    resp.context_menu(|ui| self.menu(ui, g, &key, &mut actions));
                }
                if last {
                    ui.add_space(LIST_PAD);
                }
            });
        });
        self.request_icons(need);
        self.apply(actions);
    }

    fn empty_state(&mut self, ui: &mut egui::Ui) {
        ui.add_space(90.0);
        ui.vertical_centered(|ui| {
            if self.lib.scanning {
                let (r, _) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::hover());
                fx::light(
                    ui.painter(),
                    r.center(),
                    Vec2::splat(90.0),
                    ACCENT.gamma_multiply(0.18),
                );
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .max_rect(Rect::from_center_size(r.center(), Vec2::splat(40.0))),
                );
                widgets::spinner(&mut child, 40.0, ACCENT_HI);
            } else {
                let (r, _) = ui.allocate_exact_size(vec2(84.0, 84.0), Sense::hover());
                let p = ui.painter();
                fx::light(
                    p,
                    r.center(),
                    Vec2::splat(90.0),
                    ACCENT.gamma_multiply(0.16),
                );
                let icon = if self.lib.search.is_empty() {
                    Icon::Library
                } else {
                    Icon::Search
                };
                icon.paint(p, r.center(), 38.0, TEXT2);
            }
            ui.add_space(8.0);
            let (title, sub) = if self.lib.scanning {
                (t!("library.scanning").to_string(), String::new())
            } else if !self.lib.search.is_empty() {
                (
                    t!("library.no_match", text = self.lib.search),
                    t!("library.no_match_sub").to_string(),
                )
            } else if self.lib.shown() == Category::Recent {
                (
                    t!("library.no_recent").to_string(),
                    t!("library.no_recent_sub").to_string(),
                )
            } else {
                (
                    t!("library.empty").to_string(),
                    t!("library.empty_sub").to_string(),
                )
            };
            ui.label(
                egui::RichText::new(title)
                    .font(theme::strong(19.0))
                    .color(TEXT),
            );
            if !sub.is_empty() {
                ui.label(egui::RichText::new(sub).color(TEXT2));
            }
            if !self.lib.scanning && !self.lib.search.is_empty() {
                ui.add_space(10.0);
                let clear = widgets::button(
                    ui,
                    Some(Icon::Close),
                    t!("common.clear"),
                    widgets::Kind::Secondary,
                );
                self.lib.empty_state_first = Some(clear.id);
                if clear.clicked() {
                    self.lib.search.clear();
                }
            } else if !self.lib.scanning
                && self.lib.search.is_empty()
                && self.lib.shown() != Category::Recent
            {
                ui.add_space(10.0);
                let l1 = t!("library.add_game");
                let l2 = t!("library.add_folder");
                let w1 = ui
                    .painter()
                    .layout_no_wrap(l1.to_string(), theme::strong(14.0), TEXT)
                    .size()
                    .x
                    + 54.0;
                let w2 = ui
                    .painter()
                    .layout_no_wrap(l2.to_string(), theme::strong(14.0), TEXT)
                    .size()
                    .x
                    + 54.0;
                let total_w = w1 + w2 + ui.spacing().item_spacing.x;
                ui.horizontal(|ui| {
                    ui.add_space((ui.available_width() - total_w).max(0.0) / 2.0);
                    let add_g = widgets::button(ui, Some(Icon::Add), l1, widgets::Kind::Primary);
                    self.lib.empty_state_first = Some(add_g.id);
                    if add_g.clicked() {
                        self.add_game();
                    }
                    if widgets::button(ui, Some(Icon::Folder), l2, widgets::Kind::Secondary)
                        .clicked()
                    {
                        self.add_folder();
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The search box and the buttons never need more than the bar has, down to the
    /// narrowest it gets (a 900-wide window with a game's panel open: 900 - 232 - 384 - 44).
    #[test]
    fn the_top_bar_fits_its_width() {
        for available in [240.0, 300.0, 389.0, 390.0, 600.0, 780.0, 2000.0] {
            let (w, compact) = top_bar_fit(available);
            let buttons = if compact {
                TOP_BUTTONS_COMPACT
            } else {
                TOP_BUTTONS
            };
            assert!(w + buttons <= available, "{available}: {w} + {buttons}");
            assert!((SEARCH_MIN..=SEARCH_MAX).contains(&w));
        }
        assert_eq!(
            top_bar_fit(780.0),
            (SEARCH_MAX, false),
            "a wide window is as it was"
        );
        assert!(top_bar_fit(240.0).1);
    }
}

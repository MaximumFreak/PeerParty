//! The library: search, filters, and the games as covers (or a list). A card lights up
//! where the pointer is and its edge catches that light; the selected one glows.

mod grid;
mod list;
pub(crate) mod state;

use eframe::egui::{
    self, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, StrokeKind, Vec2, pos2, vec2,
};

use super::{App, Category, first_focus, fx, widgets};
#[cfg(test)]
use grid::{CARD_H, CARD_W};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};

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

#[derive(Clone, Copy)]
pub(super) struct QuickPlayStyle {
    pub(super) radius: f32,
    pub(super) press_shrink: f32,
    pub(super) icon_size: f32,
    pub(super) glow_base: f32,
    pub(super) glow_radius: f32,
}

pub(super) struct PadPillStyle {
    pub(super) radius: f32,
    pub(super) shadow_blur: u8,
    pub(super) shadow_alpha: f32,
    pub(super) fill_alpha: f32,
    pub(super) hairline_alpha: f32,
    pub(super) accent: bool,
}

pub(super) fn paint_pad_pill_chrome(p: &egui::Painter, pill: Rect, sel: f32, style: PadPillStyle) {
    fx::shadow(
        p,
        pill,
        style.radius,
        style.shadow_blur,
        3,
        (style.shadow_alpha * sel) as u8,
    );
    if style.accent {
        fx::glow(
            p,
            pill,
            style.radius,
            ACCENT.gamma_multiply(0.32 * sel),
            8.0,
        );
    }
    p.rect_filled(
        pill,
        style.radius,
        Color32::from_rgba_unmultiplied(16, 20, 32, (style.fill_alpha * sel) as u8),
    );
    let phi = Rect::from_min_size(
        pill.min + vec2(10.0, 1.0),
        vec2((pill.width() - 20.0).max(0.0), 1.0),
    );
    p.rect_filled(
        phi,
        0.5,
        Color32::from_white_alpha((style.hairline_alpha * sel) as u8),
    );
    let stroke_col = if style.accent {
        ACCENT_HI.gamma_multiply(0.65 * sel)
    } else {
        theme::line_strong().gamma_multiply(sel)
    };
    p.rect_stroke(
        pill,
        style.radius,
        Stroke::new(1.0, stroke_col),
        StrokeKind::Inside,
    );
}

pub(super) fn paint_live_badge(p: &egui::Painter, pos: egui::Pos2, width: f32, label: &str) {
    let lr = Rect::from_min_size(pos, vec2(width, 20.0));
    p.rect_filled(lr, 10.0, Color32::from_black_alpha(185));
    p.rect_stroke(
        lr,
        10.0,
        Stroke::new(1.0, theme::GOOD.gamma_multiply(0.6)),
        StrokeKind::Inside,
    );
    fx::dot(p, pos2(lr.left() + 9.5, lr.center().y), 3.2, theme::GOOD);
    p.text(
        pos2(lr.left() + 16.5, lr.center().y),
        Align2::LEFT_CENTER,
        label,
        theme::strong(10.5),
        theme::GOOD,
    );
}

pub(super) fn paint_quick_play_button(
    ui: &mut egui::Ui,
    p: &egui::Painter,
    qp_rect: Rect,
    owner_id: egui::Id,
    hot: f32,
    style: QuickPlayStyle,
) -> bool {
    let qp_resp = ui
        .interact(qp_rect, owner_id.with("quick-play"), Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(t!("game.play"));
    let qhot = theme::anim(ui.ctx(), owner_id.with("qhot"), qp_resp.hovered());
    let qpress = theme::anim(
        ui.ctx(),
        owner_id.with("qdown"),
        qp_resp.is_pointer_button_down_on(),
    );
    let qr = style.radius - style.press_shrink * qpress;
    let fill = theme::mix(
        theme::mix(ACCENT, ACCENT_HI, 0.35 * qhot),
        theme::BG,
        0.16 * qpress,
    );
    fx::glow(
        p,
        qp_rect,
        style.radius,
        ACCENT.gamma_multiply((style.glow_base + 0.25 * qhot) * (1.0 - 0.35 * qpress) * hot),
        style.glow_radius * (1.0 - 0.3 * qpress),
    );
    p.circle_filled(qp_rect.center(), qr, fill.gamma_multiply(hot));
    p.circle_stroke(
        qp_rect.center(),
        qr,
        Stroke::new(
            1.0,
            Color32::from_white_alpha((95.0 * (1.0 - 0.35 * qpress) * hot) as u8),
        ),
    );
    Icon::Play.paint(
        p,
        qp_rect.center() + vec2(1.0, style.press_shrink * qpress),
        style.icon_size,
        Color32::WHITE.gamma_multiply(hot),
    );
    qp_resp.clicked()
}

/// Computes the floating `[A] Play` and `[X] Options` pill rects on a selected library card,
/// placing them side-by-side when they fit or stacking them cleanly on narrow cards/locales.
pub(super) fn pad_pill_layout(
    card_rect: Rect,
    play_w: Option<f32>,
    opt_w: f32,
    slide_y: f32,
) -> (Option<Rect>, Rect) {
    let pill_h = 25.0;
    let h_gap = 5.0;
    let v_gap = 4.0;
    let max_row_w = (card_rect.width() - 12.0).max(40.0);
    let side_by_side = play_w.is_none_or(|pw| pw + h_gap + opt_w <= max_row_w);
    let bottom_y = card_rect.bottom() - 78.0 + slide_y;

    let clamp_x = |w: f32| {
        (card_rect.center().x - w * 0.5).clamp(
            card_rect.left() + 6.0,
            (card_rect.right() - 6.0 - w).max(card_rect.left() + 6.0),
        )
    };

    if let Some(pw) = play_w {
        if side_by_side {
            let total_w = pw + h_gap + opt_w;
            let sx = clamp_x(total_w);
            (
                Some(Rect::from_min_size(pos2(sx, bottom_y), vec2(pw, pill_h))),
                Rect::from_min_size(pos2(sx + pw + h_gap, bottom_y), vec2(opt_w, pill_h)),
            )
        } else {
            let px = clamp_x(pw);
            let ox = clamp_x(opt_w);
            (
                Some(Rect::from_min_size(
                    pos2(px, bottom_y - pill_h - v_gap),
                    vec2(pw, pill_h),
                )),
                Rect::from_min_size(pos2(ox, bottom_y), vec2(opt_w, pill_h)),
            )
        }
    } else {
        let ox = clamp_x(opt_w);
        (
            None,
            Rect::from_min_size(pos2(ox, bottom_y), vec2(opt_w, pill_h)),
        )
    }
}

impl App {
    pub(crate) fn library(&mut self, ui: &mut egui::Ui) {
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
        fx::paint_top_hairline(ui.painter(), r, 12.0, 24);
        if accept {
            self.start_steamos_install();
        } else if not_now {
            self.steamos.install = super::SteamOsInstall::Deferred;
        } else if dont_ask {
            self.settings.steamos_prompt_dismissed = true;
            self.settings.steamos_prompt_dismissed_version = Some(self.backend.steamos_build_id());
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
            peerparty_ui_kit::nav::register_with(
                ui,
                &search,
                peerparty_ui_kit::nav::NavFlags {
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
                    let gw =
                        peerparty_ui_kit::icons::glyph_width(peerparty_ui_kit::icons::Glyph::Back);
                    peerparty_ui_kit::icons::glyph(
                        p,
                        pos2(
                            search.rect.right() - gw * 0.5 - 10.0,
                            search.rect.center().y,
                        ),
                        peerparty_ui_kit::icons::Glyph::Back,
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
                let gw = peerparty_ui_kit::icons::glyph_width(peerparty_ui_kit::icons::Glyph::Lb);
                let (gr, _) = ui.allocate_exact_size(vec2(gw, 28.0), Sense::hover());
                peerparty_ui_kit::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    peerparty_ui_kit::icons::Glyph::Lb,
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
                let gw = peerparty_ui_kit::icons::glyph_width(peerparty_ui_kit::icons::Glyph::Rb);
                let (gr, _) = ui.allocate_exact_size(vec2(gw, 28.0), Sense::hover());
                peerparty_ui_kit::icons::glyph_alpha(
                    ui.painter(),
                    gr.center(),
                    peerparty_ui_kit::icons::Glyph::Rb,
                    g_style,
                    0.85,
                );
            }
        });
    }

    /// The scroll offset that brings row `row` of `row_h` (after `pad` at the top) into
    /// a view `view_h` tall.
    pub(super) fn offset_for(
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

    pub(super) fn apply_pad_scroll(&self, ui: &mut egui::Ui) {
        if self.nav.pad_scroll_y.abs() > 1.0
            && self.modals.input_stage.is_none()
            && self.should_scroll_library(ui.ctx())
        {
            let dy = self.nav.pad_scroll_y * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
            ui.scroll_with_delta_animation(vec2(0.0, dy), egui::style::ScrollAnimation::none());
        }
    }

    pub(super) fn scroll_offset_for_selected(
        &self,
        ui: &egui::Ui,
        visible: &[usize],
        id_salt: &str,
        cols: usize,
        row_h: f32,
        pad: f32,
    ) -> Option<f32> {
        let at = self.lib.selected.as_ref().and_then(|k| {
            visible
                .iter()
                .position(|&i| self.lib.entry_key(i).as_ref() == k.as_str())
        })?;
        self.offset_for(
            ui,
            ui.make_persistent_id(id_salt),
            at / cols,
            row_h,
            pad,
            ui.available_height(),
        )
    }

    pub(super) fn is_widget_focused(&self, ui: &egui::Ui, resp: &egui::Response) -> bool {
        widgets::is_focused(resp)
            && self.modals.welcome.is_none()
            && self.modals.input_stage.is_none()
            && self.modals.pending_switch_game.is_none()
            && !egui::Popup::is_any_open(ui.ctx())
    }

    pub(super) fn can_play_game(&self, key: &str, running: bool) -> bool {
        !running || self.sessions.pending.iter().any(|pend| pend.key == key)
    }

    pub(super) fn empty_state(&mut self, ui: &mut egui::Ui) {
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

    #[test]
    fn pad_pill_layout_places_side_by_side_or_stacks_when_wide() {
        let card = Rect::from_min_size(pos2(10.0, 20.0), vec2(CARD_W, CARD_H));

        // Fits side-by-side: both pills share the same y and stay inside the card with 6px margin.
        let (play_r, opt_r) = pad_pill_layout(card, Some(60.0), 70.0, 0.0);
        let play_r = play_r.expect("play pill present");
        assert_eq!(play_r.top(), opt_r.top());
        assert!(play_r.right() < opt_r.left());
        assert!(play_r.left() >= card.left() + 6.0);
        assert!(opt_r.right() <= card.right() - 6.0);

        // Too wide for one row: stacks Play directly above Options.
        let (play_s, opt_s) = pad_pill_layout(card, Some(90.0), 90.0, 0.0);
        let play_s = play_s.expect("play pill present");
        assert!(play_s.bottom() < opt_s.top());
        assert_eq!(play_s.center().x, opt_s.center().x);

        // No play pill (game already running): centers Options alone.
        let (play_none, opt_only) = pad_pill_layout(card, None, 72.0, 2.0);
        assert!(play_none.is_none());
        assert!((opt_only.center().x - card.center().x).abs() < 0.01);
        assert!((opt_only.top() - (card.bottom() - 78.0 + 2.0)).abs() < 0.01);
    }
}

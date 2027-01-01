use std::sync::Arc;

use egui::{self, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2};

use super::FrameCtx;
use crate::{Action, DIM, LIST_ROOM, Overlay, ROW, ROW_SEL, Row, TEXT, Tone, arrow};
use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::{self, Glyph};
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, GOOD, TEXT2};

struct RowBtnLayout {
    row_idx: usize,
    rx: f32,
    btn_cy: f32,
    selected: bool,
}

enum MeasuredValue {
    None,
    Switch,
    Pill(Arc<egui::Galley>),
    Text(Arc<egui::Galley>),
}

struct MeasuredBtn {
    action: Action,
    glyph: Glyph,
    width: f32,
    galley: Arc<egui::Galley>,
}

impl Overlay {
    pub(super) fn draw_rows_list(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &FrameCtx<'_>,
        rows: &[Row],
        top: f32,
    ) -> Action {
        // Rows. The scroll area reaches into the panel's margin, with that room inside
        // it, so the selected row's glow isn't cut off at its edges.
        let inner = ctx.inner;
        let list = Rect::from_min_max(
            Pos2::new(inner.left() - LIST_ROOM, top),
            Pos2::new(inner.right() + LIST_ROOM, inner.bottom() - 36.0),
        );
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(list));
        let scroll_to = std::mem::take(&mut self.scroll_to_sel);
        let mut pending_action = Action::None;
        peerparty_ui_kit::widgets::vscroll()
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
                            self.draw_row(ui, ctx, i, row, scroll_to, &mut pending_action);
                        }
                    });
            });
        pending_action
    }

    fn draw_row(
        &mut self,
        ui: &mut egui::Ui,
        ctx: &FrameCtx<'_>,
        i: usize,
        row: &Row,
        scroll_to: bool,
        pending_action: &mut Action,
    ) {
        if row.header {
            let hw = (ui.available_width() - 8.0).max(80.0);
            let hg = cached_header_galley(ui.painter(), &row.title, hw);
            let (rect, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), (hg.size().y + 14.0).max(28.0)),
                egui::Sense::hover(),
            );
            ui.painter().galley(
                Pos2::new(rect.left() + 4.0, rect.bottom() - hg.size().y - 6.0),
                hg,
                theme::TEXT3,
            );
            return;
        }
        if row.note {
            let nw = (ui.available_width() - 8.0).max(80.0);
            let ng = cached_note_galley(ui.painter(), &row.title, nw);
            let (rect, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), (ng.size().y + 14.0).max(30.0)),
                egui::Sense::hover(),
            );
            ui.painter().galley(
                Pos2::new(rect.left() + 4.0, rect.center().y - ng.size().y / 2.0),
                ng,
                theme::TEXT3,
            );
            return;
        }
        // Pre-measure the actual right-side controls (buttons, switch, or value)
        // so 1-button IP rows never get clipped early and 3-button rows never paint
        // over text (stacking buttons below the text on narrow split-screen panes).
        let width = ui.available_width();
        let text_x = if row.icon.is_some() { 57.0 } else { 16.0 };
        let selected = row.selectable && i == self.sel;
        let (right_w, measured_val, btns) =
            measure_row_right_controls(ui, row, selected, self.audio_muted);
        let stack_btns =
            btns.iter().any(Option::is_some) && (width - text_x - right_w - 8.0) < 130.0;
        let tw = if stack_btns {
            (width - text_x - 16.0).max(80.0)
        } else {
            (width - text_x - right_w - 8.0).max(80.0)
        };
        let detail =
            (!row.detail.is_empty()).then(|| cached_detail_galley(ui.painter(), &row.detail, tw));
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
            && !ctx.replay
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
        paint_row_background(p, body, row, selected, resp.hovered());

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
                Stroke::new(1.0, c.gamma_multiply(if selected { 0.55 } else { 0.28 })),
                egui::StrokeKind::Inside,
            );
            icon.paint(p, tile.center(), 15.0, theme::mix(c, Color32::WHITE, 0.3));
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
        let tg = cached_title_galley(p, &row.title, tw);
        p.with_clip_rect(Rect::from_min_size(
            Pos2::new(tx, rect.top()),
            Vec2::new(tw, base_h),
        ))
        .galley(Pos2::new(tx, title_y - tg.size().y / 2.0), tg, tcol);
        if let Some(dg) = detail {
            p.galley(Pos2::new(tx, rect.top() + 33.0), dg, DIM);
        }
        let rx = rect.right() - 14.0;
        if !row.value.is_empty() {
            self.paint_row_value(p, rect, rx, row, selected, measured_val);
        } else if row.selectable {
            // Buttons on the right (or on a second row when narrow), A's leftmost:
            // clickable, with their controller glyph on the selected row only.
            let btn_cy = if stack_btns {
                rect.bottom() - 21.0
            } else {
                rect.center().y
            };
            let layout = RowBtnLayout {
                row_idx: i,
                rx,
                btn_cy,
                selected,
            };
            let clicked = draw_row_buttons(ui, ctx, &layout, btns);
            if clicked != Action::None {
                *pending_action = clicked;
            }
        }
        if resp.clicked() && !ctx.replay && row.selectable && *pending_action == Action::None {
            self.sel = i;
            *pending_action = row.main;
        }
        if selected && scroll_to {
            ui.scroll_to_rect(rect, None);
        }
    }

    fn paint_row_value(
        &self,
        p: &egui::Painter,
        rect: Rect,
        mut rx: f32,
        row: &Row,
        selected: bool,
        measured: MeasuredValue,
    ) {
        if row.change.is_some() {
            // Room for the right arrow.
            rx -= 10.0;
        }
        match measured {
            MeasuredValue::Pill(vg) => {
                // Sleek accent / muted status pill for per-pane game audio.
                let pill_col = if self.audio_muted { theme::WARN } else { GOOD };
                let text_col = if selected {
                    TEXT
                } else {
                    theme::mix(pill_col, TEXT, 0.45)
                };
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
                        pill_col.gamma_multiply(if selected { 0.85 } else { 0.48 }),
                    ),
                    egui::StrokeKind::Inside,
                );
                p.circle_filled(Pos2::new(pr.left() + 11.0, pr.center().y), 3.2, pill_col);
                p.galley(
                    Pos2::new(pr.left() + 19.0, pr.center().y - vh / 2.0),
                    vg,
                    text_col,
                );
            }
            MeasuredValue::Switch => {
                // A switch, drawn as one (shared with `crates/app/ui_kit/src/shared.rs`).
                let on = row.is_on();
                let sw = Rect::from_min_size(
                    Pos2::new(rx - 40.0, rect.center().y - 11.0),
                    Vec2::new(40.0, 22.0),
                );
                peerparty_ui_kit::shared::paint_switch(
                    p,
                    sw,
                    if on { 1.0 } else { 0.0 },
                    selected,
                    true,
                );
            }
            MeasuredValue::Text(vg) => {
                let size = vg.size();
                let pos = Pos2::new(rx - size.x, rect.center().y - size.y / 2.0);
                let g = Rect::from_min_size(pos, size);
                p.galley(pos, vg, TEXT);
                if selected && row.change.is_some() {
                    arrow(p, Pos2::new(g.left() - 10.0, rect.center().y), -1.0);
                    arrow(p, Pos2::new(g.right() + 10.0, rect.center().y), 1.0);
                }
            }
            MeasuredValue::None => {}
        }
    }
}

fn measure_row_right_controls(
    ui: &egui::Ui,
    row: &Row,
    selected: bool,
    _audio_muted: bool,
) -> (f32, MeasuredValue, [Option<MeasuredBtn>; 3]) {
    let mut btns: [Option<MeasuredBtn>; 3] = [const { None }; 3];
    let mut measured = MeasuredValue::None;
    let right_w = if !row.value.is_empty() {
        if row.main == Action::ToggleGameAudioMute {
            let vg = cached_pill_galley(ui.painter(), &row.value);
            let vw = vg.size().x;
            measured = MeasuredValue::Pill(vg);
            vw + 42.0
        } else if row.change.is_none() && (row.is_on() || row.value == t!("common.off")) {
            measured = MeasuredValue::Switch;
            58.0
        } else {
            let vg = cached_value_galley(ui.painter(), &row.value);
            let vw = vg.size().x;
            measured = MeasuredValue::Text(vg);
            vw + 22.0 + if row.change.is_some() { 26.0 } else { 0.0 }
        }
    } else if row.selectable {
        let mut total = 0.0f32;
        for (slot, (action, label, glyph)) in btns.iter_mut().zip([
            (row.third, row.third_label, Glyph::North),
            (row.second, row.second_label, Glyph::West),
            (row.main, row.main_label, Glyph::South),
        ]) {
            if action == Action::None || label.is_empty() {
                continue;
            }
            let galley = cached_btn_galley(ui.painter(), label);
            let width = galley.size().x + if selected { 42.0 } else { 26.0 };
            if total > 0.0 {
                total += 8.0;
            }
            total += width;
            *slot = Some(MeasuredBtn {
                action,
                glyph,
                width,
                galley,
            });
        }
        if total > 0.0 { total + 18.0 } else { 0.0 }
    } else {
        0.0
    };
    (right_w, measured, btns)
}

fn paint_row_background(p: &egui::Painter, body: Rect, row: &Row, selected: bool, hovered: bool) {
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
        p.rect_filled(body, 11.0, if hovered { theme::CARD_HI } else { ROW });
        if row.tone != Tone::Warn {
            p.rect_stroke(
                body,
                11.0,
                Stroke::new(
                    1.0,
                    if hovered {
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
}

fn draw_row_buttons(
    ui: &mut egui::Ui,
    ctx: &FrameCtx<'_>,
    layout: &RowBtnLayout,
    btns: [Option<MeasuredBtn>; 3],
) -> Action {
    let mut rx = layout.rx;
    let mut clicked_action = Action::None;
    for (btn_idx, btn) in btns.into_iter().flatten().enumerate() {
        let br = Rect::from_min_size(
            Pos2::new(rx - btn.width, layout.btn_cy - 15.0),
            Vec2::new(btn.width, 30.0),
        );
        let bresp = ui
            .interact(
                br,
                ui.scope_id().with(("btn", layout.row_idx, btn_idx)),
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
        } else if layout.selected {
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
            } else if layout.selected {
                30
            } else {
                14
            }),
        );
        let b_stroke = if bresp.hovered() {
            ACCENT_HI.gamma_multiply(0.75)
        } else if layout.selected {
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
        if layout.selected {
            icons::glyph(
                p,
                Pos2::new(br.left() + 16.0, br.center().y),
                btn.glyph,
                ctx.style,
            );
            let gh = btn.galley.size().y;
            p.galley(
                Pos2::new(br.left() + 30.0, br.center().y - gh / 2.0),
                btn.galley,
                TEXT,
            );
        } else {
            let gsz = btn.galley.size();
            p.galley(
                br.center() - gsz / 2.0,
                btn.galley,
                if bresp.hovered() { TEXT } else { TEXT2 },
            );
        }
        if bresp.clicked() && !ctx.replay {
            clicked_action = btn.action;
        }
        rx = br.left() - 8.0;
    }
    clicked_action
}

const MAX_OVERLAY_GALLEY_CACHE: usize = 128;

#[derive(Clone)]
struct OverlayGalleyCache {
    ppp: u32,
    lang: &'static str,
    font_gen: u64,
    headers: std::collections::HashMap<String, (u32, Arc<egui::Galley>)>,
    notes: std::collections::HashMap<String, (u32, Arc<egui::Galley>)>,
    details: std::collections::HashMap<String, (u32, Arc<egui::Galley>)>,
    titles: std::collections::HashMap<String, (u32, Arc<egui::Galley>)>,
    values: std::collections::HashMap<String, Arc<egui::Galley>>,
    pills: std::collections::HashMap<String, Arc<egui::Galley>>,
    btns: std::collections::HashMap<String, Arc<egui::Galley>>,
}

impl OverlayGalleyCache {
    fn new(ppp: u32, lang: &'static str, font_gen: u64) -> Self {
        Self {
            ppp,
            lang,
            font_gen,
            headers: std::collections::HashMap::new(),
            notes: std::collections::HashMap::new(),
            details: std::collections::HashMap::new(),
            titles: std::collections::HashMap::new(),
            values: std::collections::HashMap::new(),
            pills: std::collections::HashMap::new(),
            btns: std::collections::HashMap::new(),
        }
    }

    fn is_fresh(&self, ppp: u32, lang: &'static str, font_gen: u64) -> bool {
        self.ppp == ppp && self.lang == lang && self.font_gen == font_gen
    }

    fn reset_if_stale(&mut self, ppp: u32, lang: &'static str, font_gen: u64) {
        if !self.is_fresh(ppp, lang, font_gen) {
            self.ppp = ppp;
            self.lang = lang;
            self.font_gen = font_gen;
            self.headers.clear();
            self.notes.clear();
            self.details.clear();
            self.titles.clear();
            self.values.clear();
            self.pills.clear();
            self.btns.clear();
        }
    }
}

fn overlay_cache_id() -> egui::Id {
    egui::Id::unique("overlay-row-galley-cache")
}

fn cached_header_galley(p: &egui::Painter, title: &str, max_w: f32) -> Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let w_bits = max_w.to_bits();
    let id = overlay_cache_id();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<OverlayGalleyCache>(id)
            .filter(|c| c.is_fresh(ppp, lang, font_gen))
            .and_then(|c| {
                c.headers
                    .get(title)
                    .filter(|(w, _)| *w == w_bits)
                    .map(|(_, g)| Arc::clone(g))
            })
    }) {
        return hit;
    }
    let upper = if title.chars().any(char::is_lowercase) {
        title.to_uppercase()
    } else {
        title.to_owned()
    };
    let gal = p.layout(upper, theme::strong(11.5), Color32::PLACEHOLDER, max_w);
    p.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || OverlayGalleyCache::new(ppp, lang, font_gen));
        c.reset_if_stale(ppp, lang, font_gen);
        if c.headers.len() >= MAX_OVERLAY_GALLEY_CACHE {
            c.headers.clear();
        }
        c.headers
            .insert(title.to_owned(), (w_bits, Arc::clone(&gal)));
    });
    gal
}

fn cached_note_galley(p: &egui::Painter, text: &str, max_w: f32) -> Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let w_bits = max_w.to_bits();
    let id = overlay_cache_id();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<OverlayGalleyCache>(id)
            .filter(|c| c.is_fresh(ppp, lang, font_gen))
            .and_then(|c| {
                c.notes
                    .get(text)
                    .filter(|(w, _)| *w == w_bits)
                    .map(|(_, g)| Arc::clone(g))
            })
    }) {
        return hit;
    }
    let gal = p.layout(
        text.to_owned(),
        theme::font(12.0),
        Color32::PLACEHOLDER,
        max_w,
    );
    p.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || OverlayGalleyCache::new(ppp, lang, font_gen));
        c.reset_if_stale(ppp, lang, font_gen);
        if c.notes.len() >= MAX_OVERLAY_GALLEY_CACHE {
            c.notes.clear();
        }
        c.notes.insert(text.to_owned(), (w_bits, Arc::clone(&gal)));
    });
    gal
}

fn cached_detail_galley(p: &egui::Painter, detail: &str, max_w: f32) -> Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let w_bits = max_w.to_bits();
    let id = overlay_cache_id();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<OverlayGalleyCache>(id)
            .filter(|c| c.is_fresh(ppp, lang, font_gen))
            .and_then(|c| {
                c.details
                    .get(detail)
                    .filter(|(w, _)| *w == w_bits)
                    .map(|(_, g)| Arc::clone(g))
            })
    }) {
        return hit;
    }
    let mut job = egui::text::LayoutJob::simple(
        detail.to_owned(),
        theme::font(12.5),
        Color32::PLACEHOLDER,
        max_w,
    );
    job.wrap.max_rows = 5;
    job.wrap.overflow_character = Some('…');
    let gal = p.layout_job(job);
    p.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || OverlayGalleyCache::new(ppp, lang, font_gen));
        c.reset_if_stale(ppp, lang, font_gen);
        if c.details.len() >= MAX_OVERLAY_GALLEY_CACHE {
            c.details.clear();
        }
        c.details
            .insert(detail.to_owned(), (w_bits, Arc::clone(&gal)));
    });
    gal
}

fn cached_title_galley(p: &egui::Painter, title: &str, max_w: f32) -> Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let w_bits = max_w.to_bits();
    let id = overlay_cache_id();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<OverlayGalleyCache>(id)
            .filter(|c| c.is_fresh(ppp, lang, font_gen))
            .and_then(|c| {
                c.titles
                    .get(title)
                    .filter(|(w, _)| *w == w_bits)
                    .map(|(_, g)| Arc::clone(g))
            })
    }) {
        return hit;
    }
    let mut tjob = egui::text::LayoutJob::simple_singleline(
        title.to_owned(),
        theme::strong(15.5),
        Color32::PLACEHOLDER,
    );
    tjob.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
    let gal = p.layout_job(tjob);
    p.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || OverlayGalleyCache::new(ppp, lang, font_gen));
        c.reset_if_stale(ppp, lang, font_gen);
        if c.titles.len() >= MAX_OVERLAY_GALLEY_CACHE {
            c.titles.clear();
        }
        c.titles
            .insert(title.to_owned(), (w_bits, Arc::clone(&gal)));
    });
    gal
}

fn cached_value_galley(p: &egui::Painter, value: &str) -> Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let id = overlay_cache_id();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<OverlayGalleyCache>(id)
            .filter(|c| c.is_fresh(ppp, lang, font_gen))
            .and_then(|c| c.values.get(value).map(Arc::clone))
    }) {
        return hit;
    }
    let gal = p.layout_no_wrap(value.to_owned(), theme::strong(14.5), Color32::PLACEHOLDER);
    p.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || OverlayGalleyCache::new(ppp, lang, font_gen));
        c.reset_if_stale(ppp, lang, font_gen);
        if c.values.len() >= MAX_OVERLAY_GALLEY_CACHE {
            c.values.clear();
        }
        c.values.insert(value.to_owned(), Arc::clone(&gal));
    });
    gal
}

fn cached_pill_galley(p: &egui::Painter, value: &str) -> Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let id = overlay_cache_id();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<OverlayGalleyCache>(id)
            .filter(|c| c.is_fresh(ppp, lang, font_gen))
            .and_then(|c| c.pills.get(value).map(Arc::clone))
    }) {
        return hit;
    }
    let gal = p.layout_no_wrap(value.to_owned(), theme::strong(12.5), Color32::PLACEHOLDER);
    p.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || OverlayGalleyCache::new(ppp, lang, font_gen));
        c.reset_if_stale(ppp, lang, font_gen);
        if c.pills.len() >= MAX_OVERLAY_GALLEY_CACHE {
            c.pills.clear();
        }
        c.pills.insert(value.to_owned(), Arc::clone(&gal));
    });
    gal
}

fn cached_btn_galley(p: &egui::Painter, label: &str) -> Arc<egui::Galley> {
    let ppp = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let id = overlay_cache_id();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<OverlayGalleyCache>(id)
            .filter(|c| c.is_fresh(ppp, lang, font_gen))
            .and_then(|c| c.btns.get(label).map(Arc::clone))
    }) {
        return hit;
    }
    let gal = p.layout_no_wrap(label.to_owned(), theme::strong(13.0), Color32::PLACEHOLDER);
    p.ctx().data_mut(|d| {
        let c = d.get_temp_mut_or_insert_with(id, || OverlayGalleyCache::new(ppp, lang, font_gen));
        c.reset_if_stale(ppp, lang, font_gen);
        if c.btns.len() >= MAX_OVERLAY_GALLEY_CACHE {
            c.btns.clear();
        }
        c.btns.insert(label.to_owned(), Arc::clone(&gal));
    });
    gal
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn row_galley_cache_hits_in_place_and_invalidates_on_width_and_ppp() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let mut h_narrow = None;
        let mut n1 = None;
        let mut d1 = None;
        let mut t1 = None;
        let mut v1 = None;
        let mut p1 = None;
        let mut b1 = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let h1 = cached_header_galley(painter, "Section", 240.0);
            let h2 = cached_header_galley(painter, "Section", 240.0);
            assert!(Arc::ptr_eq(&h1, &h2));

            let hn = cached_header_galley(painter, "Section", 120.0);
            assert!(!Arc::ptr_eq(&h1, &hn));
            h_narrow = Some(hn);

            let na = cached_note_galley(painter, "Note", 200.0);
            let nb = cached_note_galley(painter, "Note", 200.0);
            assert!(Arc::ptr_eq(&na, &nb));
            let nw = cached_note_galley(painter, "Note", 100.0);
            assert!(!Arc::ptr_eq(&na, &nw));
            n1 = Some(nw);

            let da = cached_detail_galley(painter, "Detail", 200.0);
            let db = cached_detail_galley(painter, "Detail", 200.0);
            assert!(Arc::ptr_eq(&da, &db));
            let dw = cached_detail_galley(painter, "Detail", 100.0);
            assert!(!Arc::ptr_eq(&da, &dw));
            d1 = Some(dw);

            let ta = cached_title_galley(painter, "Title", 200.0);
            let tb = cached_title_galley(painter, "Title", 200.0);
            assert!(Arc::ptr_eq(&ta, &tb));
            let tw = cached_title_galley(painter, "Title", 100.0);
            assert!(!Arc::ptr_eq(&ta, &tw));
            t1 = Some(tw);

            let va = cached_value_galley(painter, "60 FPS");
            let vb = cached_value_galley(painter, "60 FPS");
            assert!(Arc::ptr_eq(&va, &vb));
            v1 = Some(va);

            let pa = cached_pill_galley(painter, "Muted");
            let pb = cached_pill_galley(painter, "Muted");
            assert!(Arc::ptr_eq(&pa, &pb));
            p1 = Some(pa);

            let ba = cached_btn_galley(painter, "Kick");
            let bb = cached_btn_galley(painter, "Kick");
            assert!(Arc::ptr_eq(&ba, &bb));
            b1 = Some(ba);
        })
        .textures_delta
        .clear();
        ctx.set_pixels_per_point(1.5);
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let h_dpi = cached_header_galley(painter, "Section", 120.0);
            let n_dpi = cached_note_galley(painter, "Note", 100.0);
            let d_dpi = cached_detail_galley(painter, "Detail", 100.0);
            let t_dpi = cached_title_galley(painter, "Title", 100.0);
            let v_dpi = cached_value_galley(painter, "60 FPS");
            let p_dpi = cached_pill_galley(painter, "Muted");
            let b_dpi = cached_btn_galley(painter, "Kick");
            assert!(h_narrow.as_ref().is_some_and(|h| !Arc::ptr_eq(h, &h_dpi)));
            assert!(n1.as_ref().is_some_and(|n| !Arc::ptr_eq(n, &n_dpi)));
            assert!(d1.as_ref().is_some_and(|d| !Arc::ptr_eq(d, &d_dpi)));
            assert!(t1.as_ref().is_some_and(|t| !Arc::ptr_eq(t, &t_dpi)));
            assert!(v1.as_ref().is_some_and(|v| !Arc::ptr_eq(v, &v_dpi)));
            assert!(p1.as_ref().is_some_and(|p| !Arc::ptr_eq(p, &p_dpi)));
            assert!(b1.as_ref().is_some_and(|b| !Arc::ptr_eq(b, &b_dpi)));
        })
        .textures_delta
        .clear();
    }

    #[test]
    fn reset_if_stale_clears_all_maps_on_lang_ppp_or_font_gen_change() {
        let ctx = egui::Context::default();
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let painter = ui.painter();
            let mut cache = OverlayGalleyCache::new(1.0f32.to_bits(), "en", 1);
            let g = painter.layout_no_wrap("x".to_owned(), theme::strong(12.0), Color32::WHITE);
            cache.headers.insert("H".to_owned(), (100, Arc::clone(&g)));
            cache.notes.insert("N".to_owned(), (100, Arc::clone(&g)));
            cache.details.insert("D".to_owned(), (100, Arc::clone(&g)));
            cache.titles.insert("T".to_owned(), (100, Arc::clone(&g)));
            cache.values.insert("V".to_owned(), Arc::clone(&g));
            cache.pills.insert("P".to_owned(), Arc::clone(&g));
            cache.btns.insert("B".to_owned(), Arc::clone(&g));

            cache.reset_if_stale(1.0f32.to_bits(), "en", 1);
            assert_eq!(cache.headers.len(), 1);
            assert_eq!(cache.notes.len(), 1);
            assert_eq!(cache.details.len(), 1);
            assert_eq!(cache.titles.len(), 1);
            assert_eq!(cache.values.len(), 1);
            assert_eq!(cache.pills.len(), 1);
            assert_eq!(cache.btns.len(), 1);

            cache.reset_if_stale(1.0f32.to_bits(), "en", 2);
            assert!(cache.headers.is_empty());
            assert!(cache.notes.is_empty());
            assert!(cache.details.is_empty());
            assert!(cache.titles.is_empty());
            assert!(cache.values.is_empty());
            assert!(cache.pills.is_empty());
            assert!(cache.btns.is_empty());

            cache.notes.insert("N".to_owned(), (100, g));
            cache.reset_if_stale(1.0f32.to_bits(), "es", 2);
            assert!(cache.notes.is_empty());
        })
        .textures_delta
        .clear();
    }
}

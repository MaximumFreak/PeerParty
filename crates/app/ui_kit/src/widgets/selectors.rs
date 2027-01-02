use egui::{
    self, Color32, EventFilter, Key, Margin, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};

use super::super::fx;
use super::super::icons::Icon;
use super::super::nav::{self, NavFlags};
use super::super::theme::{self, ACCENT, ACCENT_HI, CARD_HI, FIELD, TEXT, TEXT2, TEXT3, VIOLET};
use super::{mark_value_changed, nav_mode, pad_mode, ring, scroll_focused_into_view};

/// Options side by side, one chosen. Each is its own focus stop. Returns whether the
/// choice changed.
pub fn segmented<T: PartialEq + Clone>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let mut changed = false;
    let enabled = ui.is_enabled();
    let galleys: Vec<std::sync::Arc<egui::Galley>> = options
        .iter()
        .map(|(_, l)| super::fit_label_galley(ui, l, f32::INFINITY, 13.0))
        .collect();
    let total: f32 = galleys.iter().map(|g| g.size().x + 26.0).sum::<f32>() + 6.0;
    let (track, track_resp) = ui.allocate_exact_size(vec2(total, 32.0), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(track, 9.0, FIELD);
    p.rect_stroke(
        track,
        9.0,
        Stroke::new(1.0, theme::line()),
        StrokeKind::Inside,
    );

    // Compute segment rects first so the active illuminated pill can slide smoothly.
    let mut rects = Vec::with_capacity(options.len());
    let mut x = track.left() + 3.0;
    for g in &galleys {
        let w = g.size().x + 26.0;
        rects.push(Rect::from_min_size(
            pos2(x, track.top() + 3.0),
            vec2(w, track.height() - 6.0),
        ));
        x += w;
    }
    if let Some(picked) = options.iter().position(|(v, _)| *v == *value)
        && let Some(&target) = rects.get(picked)
    {
        let seg_id = track_resp.id.with("seg-pill");
        let dt = if theme::effects() { 0.18 } else { 0.0 };
        let rel_x =
            ui.ctx()
                .animate_value_with_time(seg_id.with("x"), target.min.x - track.left(), dt);
        let pw = ui
            .ctx()
            .animate_value_with_time(seg_id.with("w"), target.width(), dt);
        let pill = Rect::from_min_size(
            pos2(track.left() + rel_x, target.min.y),
            vec2(pw, target.height()),
        );
        if enabled {
            fx::glow(&p, pill, 7.0, ACCENT.gamma_multiply(0.22), 7.0);
            fx::gradient(
                &p,
                pill,
                7.0,
                true,
                &[
                    (0.0, theme::mix(CARD_HI, ACCENT, 0.58)),
                    (1.0, theme::mix(CARD_HI, ACCENT, 0.36)),
                ],
            );
            let hi = Rect::from_min_size(
                pill.min + vec2(6.0, 1.0),
                vec2((pill.width() - 12.0).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha(48));
        } else {
            p.rect_filled(pill, 7.0, CARD_HI);
        }
    }

    for (idx, (((v, _), r), gal)) in options.iter().zip(rects).zip(galleys).enumerate() {
        let id = ui.scope_id().with(("seg", idx));
        let mut resp = ui.interact(r, id, Sense::click());
        if enabled {
            resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && *value != *v {
            *value = v.clone();
            changed = true;
        }
        let sel = *value == *v;
        let t = theme::anim(ui.ctx(), id.with("sel"), sel);
        if !sel && enabled && resp.hovered() {
            p.rect_filled(r, 7.0, Color32::from_white_alpha(12));
        }
        let fg = if enabled {
            theme::mix(TEXT2, Color32::WHITE, t)
        } else {
            TEXT3
        };
        p.galley(r.center() - gal.size() * 0.5, gal, fg);
        ring(ui, &resp, 7.0);
    }
    changed
}

/// A choice between a few options across the whole width, each with an icon and a tip:
/// a lit pill slides to the one picked. Bigger than `segmented`, for a choice that
/// changes what Play does (the game page's network). True when it changed.
pub fn segmented_wide<T: PartialEq + Clone>(
    ui: &mut Ui,
    id_salt: &str,
    value: &mut T,
    options: &[(T, Icon, &str, &str)],
) -> bool {
    const HEIGHT: f32 = 40.0;
    const PAD: f32 = 3.0;
    const R: f32 = 12.0;
    let enabled = ui.is_enabled();
    let n = options.len().max(1);
    let id = ui.make_persistent_id(id_salt);
    let (track, _) = ui.allocate_exact_size(vec2(ui.available_width(), HEIGHT), Sense::hover());
    let p = ui.painter().clone();
    p.rect_filled(track, R, FIELD);
    p.rect_stroke(
        track,
        R,
        Stroke::new(1.0, theme::line()),
        StrokeKind::Inside,
    );
    let w = ((track.width() - 2.0 * PAD) / n as f32).max(0.0);
    let slot = |i: f32| {
        Rect::from_min_size(
            pos2(track.left() + PAD + i * w, track.top() + PAD),
            vec2(w, HEIGHT - 2.0 * PAD),
        )
    };
    // The pill, easing from the last pick to this one.
    let picked = options.iter().position(|(v, ..)| *v == *value).unwrap_or(0);
    let at = ui.ctx().animate_value_with_time(
        id.with("pill"),
        picked as f32,
        if theme::effects() { 0.2 } else { 0.0 },
    );
    let pill = slot(at);
    if enabled {
        fx::glow(&p, pill, R - PAD, ACCENT.gamma_multiply(0.22), 9.0);
        fx::gradient(
            &p,
            pill,
            R - PAD,
            false,
            &[
                (0.0, theme::mix(CARD_HI, ACCENT, 0.6)),
                (1.0, theme::mix(CARD_HI, VIOLET, 0.55)),
            ],
        );
        fx::gradient(
            &p,
            pill.shrink(1.0),
            R - PAD - 1.0,
            true,
            &[
                (0.0, Color32::from_white_alpha(34)),
                (0.6, Color32::TRANSPARENT),
            ],
        );
        let hi = Rect::from_min_size(
            pill.min + vec2(R - PAD, 1.0),
            vec2((pill.width() - 2.0 * (R - PAD)).max(0.0), 1.0),
        );
        p.rect_filled(hi, 0.5, Color32::from_white_alpha(48));
    } else {
        p.rect_filled(pill, R - PAD, CARD_HI);
    }
    let mut changed = false;
    for (i, (v, icon, label, tip)) in options.iter().enumerate() {
        let r = slot(i as f32);
        let mut resp = ui.interact(r, id.with(i), Sense::click());
        if enabled {
            resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        }
        if resp.clicked() && *value != *v {
            *value = v.clone();
            changed = true;
        }
        let lit = theme::anim(ui.ctx(), id.with(("lit", i)), *value == *v);
        let hot = theme::anim(
            ui.ctx(),
            id.with(("hot", i)),
            enabled && (resp.hovered() || super::is_focused(&resp)),
        );
        if enabled && hot > 0.0 && lit < 1.0 {
            p.rect_filled(
                r,
                R - PAD,
                Color32::from_white_alpha((12.0 * hot * (1.0 - lit)) as u8),
            );
        }
        let color = if enabled {
            theme::mix(theme::mix(TEXT2, TEXT, hot), Color32::WHITE, lit)
        } else {
            TEXT3
        };
        // A long label (a longer language) is set smaller, down to 11 points.
        let room = w - 22.0 - 16.0;
        let galley = super::fit_label_galley(ui, label, room, 13.5);
        let x = r.center().x - (22.0 + galley.size().x.min(room)) / 2.0;
        icon.paint(&p, pos2(x + 7.0, r.center().y), 14.0, color);
        p.with_clip_rect(r).galley(
            pos2(x + 22.0, r.center().y - galley.size().y / 2.0),
            galley,
            color,
        );
        ring(ui, &resp, R - PAD);
        if !tip.is_empty() {
            resp.on_hover_text(*tip);
        }
    }
    changed
}

/// A value picked from a list: left / right (or the arrows) step through it, a click
/// opens the whole list. The response says whether it changed.
pub fn stepper(
    ui: &mut Ui,
    id_salt: impl std::hash::Hash + std::fmt::Debug,
    labels: &[impl AsRef<str>],
    index: &mut usize,
    width: f32,
) -> Response {
    let n = labels.len().max(1);
    let before = *index;
    let enabled = ui.is_enabled();
    let id = ui.make_persistent_id(("stepper", &id_salt));
    let (rect, _) = ui.allocate_exact_size(vec2(width, 32.0), Sense::hover());
    let mut resp = ui.interact(rect, id, Sense::click());
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    nav::register_with(
        ui,
        &resp,
        NavFlags {
            locks_horizontal: true,
            locks_vertical: false,
        },
    );
    if resp.has_focus() {
        // Left / right change the value here instead of moving the focus.
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let (l, r) = ui.input(|i| {
            (
                i.key_pressed(Key::ArrowLeft),
                i.key_pressed(Key::ArrowRight),
            )
        });
        if l {
            *index = (*index + n - 1) % n;
        }
        if r {
            *index = (*index + 1) % n;
        }
    }
    let left = Rect::from_min_size(rect.min, vec2(30.0, rect.height()));
    let right = Rect::from_min_size(
        pos2(rect.right() - 30.0, rect.top()),
        vec2(30.0, rect.height()),
    );
    let ptr = resp.interact_pointer_pos();
    let mut open_list = false;
    if resp.clicked() {
        match ptr {
            Some(p) if left.contains(p) => *index = (*index + n - 1) % n,
            Some(p) if right.contains(p) => *index = (*index + 1) % n,
            Some(_) => open_list = true,
            None => *index = (*index + 1) % n,
        }
    }
    let hot = theme::anim(
        ui.ctx(),
        id.with("hot"),
        enabled && (resp.hovered() || super::is_focused(&resp)),
    );
    let press = theme::anim(
        ui.ctx(),
        id.with("down"),
        enabled && resp.is_pointer_button_down_on(),
    );
    let ph = resp.hover_pos();
    let l_hot = theme::anim(
        ui.ctx(),
        id.with("lh"),
        enabled && ph.is_some_and(|q| left.contains(q)),
    );
    let r_hot = theme::anim(
        ui.ctx(),
        id.with("rh"),
        enabled && ph.is_some_and(|q| right.contains(q)),
    );
    let p = ui.painter();
    p.rect_filled(
        rect,
        9.0,
        if enabled {
            theme::mix(FIELD, CARD_HI, hot)
        } else {
            FIELD
        },
    );
    if enabled {
        if l_hot > 0.01 {
            p.rect_filled(
                left.shrink(2.0),
                7.0,
                Color32::from_white_alpha((16.0 * l_hot) as u8),
            );
        }
        if r_hot > 0.01 {
            p.rect_filled(
                right.shrink(2.0),
                7.0,
                Color32::from_white_alpha((16.0 * r_hot) as u8),
            );
        }
        fx::paint_top_hairline(p, rect, 9.0, (10.0 + 12.0 * hot) as u8);
    }
    p.rect_stroke(
        rect,
        9.0,
        Stroke::new(
            1.0,
            if enabled {
                theme::mix(theme::line(), theme::line_strong(), hot)
            } else {
                theme::line()
            },
        ),
        StrokeKind::Inside,
    );
    let arrow = |c: Pos2, dir: f32, lit: f32, accent: bool| {
        let s = 4.0;
        let col = if !enabled {
            TEXT3
        } else if accent {
            ACCENT_HI
        } else {
            theme::mix(TEXT3, TEXT, lit)
        };
        p.line_segment(
            [c + vec2(dir * -s * 0.5, -s), c + vec2(dir * s * 0.5, 0.0)],
            Stroke::new(1.6, col),
        );
        p.line_segment(
            [c + vec2(dir * s * 0.5, 0.0), c + vec2(dir * -s * 0.5, s)],
            Stroke::new(1.6, col),
        );
    };
    let y_off = 0.6 * press;
    let nav_focused = super::is_focused(&resp);
    let l_lit = if nav_focused { 1.0 } else { l_hot };
    let r_lit = if nav_focused { 1.0 } else { r_hot };
    arrow(
        left.center() + vec2(0.0, if l_hot > 0.5 { y_off } else { 0.0 }),
        -1.0,
        l_lit,
        nav_focused,
    );
    arrow(
        right.center() + vec2(0.0, if r_hot > 0.5 { y_off } else { 0.0 }),
        1.0,
        r_lit,
        nav_focused,
    );
    let label = labels.get(*index).map(AsRef::as_ref).unwrap_or("");
    let text_col = if enabled { TEXT } else { TEXT3 };
    let text_rect = rect.shrink2(vec2(32.0, 0.0));
    let galley = cached_selector_galley(ui.ctx(), p, label, false, false, 13.5, text_rect.width());
    let at = pos2(
        text_rect.center().x - galley.size().x / 2.0,
        rect.center().y - galley.size().y / 2.0
            + if l_hot < 0.5 && r_hot < 0.5 {
                y_off
            } else {
                0.0
            },
    );
    p.with_clip_rect(text_rect).galley(at, galley, text_col);
    ring(ui, &resp, 9.0);
    let popup_id = id.with("list");
    let focus_selected_on_open = open_list && nav_mode(ui.ctx());
    if open_list {
        egui::Popup::open_id(ui.ctx(), popup_id);
    }
    egui::Popup::from_response(&resp)
        .id(popup_id)
        .open_memory(None)
        .close_behavior(egui::PopupCloseBehavior::CloseOnClick)
        .width(width)
        .show(|ui| {
            vscroll().max_height(320.0).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                for (i, l) in labels.iter().enumerate() {
                    let item = menu_item(ui, None, l.as_ref(), i == *index);
                    if focus_selected_on_open && i == *index {
                        item.request_focus();
                        item.scroll_to_me(Some(egui::Align::Center));
                    }
                    if item.clicked() {
                        *index = i;
                        ui.close();
                    }
                }
            });
        });
    if *index != before {
        mark_value_changed(ui.ctx());
        resp.mark_changed();
    }
    resp
}

/// Vertical `ScrollArea` with drag-to-scroll always enabled so touchscreens (including
/// Steam Deck / Gamescope, where touch can arrive as pointer drag without `Event::Touch`)
/// can scroll smoothly with momentum.
pub fn vscroll() -> egui::ScrollArea {
    egui::ScrollArea::vertical().scroll_source(egui::scroll_area::ScrollSource {
        scroll_bar: true,
        drag: egui::scroll_area::DragScroll::Always,
        mouse_wheel: true,
    })
}

/// A bespoke glassmorphic popup/dropdown menu item with optional leading icon, active
/// checkmark, smooth hover/selection transitions, focus ring, and clean truncation.
pub fn menu_item(ui: &mut Ui, icon: Option<Icon>, label: &str, selected: bool) -> Response {
    let enabled = ui.is_enabled();
    let w = ui.available_width().max(80.0);
    let (rect, mut resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    if enabled {
        resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    let mut elided = false;
    scroll_focused_into_view(ui, &resp);
    if ui.is_rect_visible(rect) {
        let hot = theme::anim(
            ui.ctx(),
            resp.id.with("hot"),
            enabled && (resp.hovered() || super::is_focused(&resp)),
        );
        let sel = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
        let press = theme::anim(
            ui.ctx(),
            resp.id.with("down"),
            enabled && resp.is_pointer_button_down_on(),
        );
        let p = ui.painter();
        let r = 7.0;
        if sel > 0.01 {
            p.rect_filled(rect, r, ACCENT.gamma_multiply((0.18 + 0.08 * hot) * sel));
            fx::paint_top_hairline(p, rect, r, (26.0 * sel) as u8);
            p.rect_stroke(
                rect,
                r,
                Stroke::new(1.0, ACCENT_HI.gamma_multiply((0.36 + 0.20 * hot) * sel)),
                StrokeKind::Inside,
            );
        } else if hot > 0.01 || press > 0.01 {
            p.rect_filled(
                rect,
                r,
                Color32::from_white_alpha((14.0 * hot + 10.0 * press) as u8),
            );
        }
        let y = rect.center().y + 0.6 * press;
        let mut x = rect.left() + 10.0;
        let fg = if !enabled {
            TEXT3
        } else {
            theme::mix(theme::mix(TEXT2, TEXT, hot), Color32::WHITE, sel)
        };
        if let Some(ic) = icon {
            let ic_col = if !enabled {
                TEXT3
            } else if selected {
                ACCENT_HI
            } else {
                fg
            };
            ic.paint(p, pos2(x + 7.0, y), 14.0, ic_col);
            x += 22.0;
        }
        let right_pad = if selected { 26.0 } else { 10.0 };
        let text_w = (rect.right() - right_pad - x).max(12.0);
        let g = cached_selector_galley(ui.ctx(), p, label, selected, true, 13.5, text_w);
        elided = g.elided;
        let text_clip = Rect::from_min_max(
            pos2(x, rect.top()),
            pos2((rect.right() - right_pad).max(x), rect.bottom()),
        );
        p.with_clip_rect(text_clip)
            .galley(pos2(x, y - g.size().y / 2.0), g, fg);
        if selected {
            Icon::Check.paint(
                p,
                pos2(rect.right() - 14.0, y),
                13.0,
                if enabled { ACCENT_HI } else { TEXT3 },
            );
        }
        ring(ui, &resp, r);
    }
    if elided {
        resp.on_hover_text(label)
    } else {
        resp
    }
}

/// A one-line text field in the window's look.
pub fn text_field(
    ui: &mut Ui,
    value: &mut String,
    hint: &str,
    width: f32,
    limit: usize,
) -> Response {
    let r = ui.add(
        egui::TextEdit::singleline(value)
            .hint_text(egui::RichText::new(hint).color(TEXT3))
            .char_limit(limit)
            .desired_width(width)
            .margin(Margin::symmetric(10, 7))
            .background_color(FIELD),
    );
    let enabled = ui.is_enabled();
    let foc = theme::anim(ui.ctx(), r.id.with("foc"), enabled && r.has_focus());
    let hot = theme::anim(ui.ctx(), r.id.with("hot"), enabled && r.hovered());
    if hot > 0.01 {
        ui.painter().rect_stroke(
            r.rect,
            6.0,
            Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
            StrokeKind::Inside,
        );
    }
    if foc > 0.01 {
        fx::glow(
            ui.painter(),
            r.rect,
            6.0,
            ACCENT.gamma_multiply(0.26 * foc),
            8.0,
        );
        ui.painter().rect_stroke(
            r.rect,
            6.0,
            Stroke::new(1.0, ACCENT_HI.gamma_multiply(0.62 * foc)),
            StrokeKind::Inside,
        );
    }
    if r.has_focus() && pad_mode(ui.ctx()) {
        // Release egui's horizontal-arrow lock while navigating by controller so D-pad
        // Left/Right moves between adjacent fields instead of trapping focus in the caret.
        ui.memory_mut(|m| m.set_focus_lock_filter(r.id, EventFilter::default()));
    }
    nav::register_with(
        ui,
        &r,
        NavFlags {
            locks_horizontal: !pad_mode(ui.ctx()),
            locks_vertical: false,
        },
    );
    scroll_focused_into_view(ui, &r);
    r
}

#[derive(Clone)]
struct SelectorGalleyKey {
    text: String,
    strong: bool,
    truncate: bool,
    font_size_bits: u32,
    max_w_bits: u32,
}

trait SelectorKeyRef {
    fn key(&self) -> (&str, bool, bool, u32, u32);
}

impl SelectorKeyRef for SelectorGalleyKey {
    fn key(&self) -> (&str, bool, bool, u32, u32) {
        (
            &self.text,
            self.strong,
            self.truncate,
            self.font_size_bits,
            self.max_w_bits,
        )
    }
}

impl SelectorKeyRef for (&str, bool, bool, u32, u32) {
    fn key(&self) -> (&str, bool, bool, u32, u32) {
        *self
    }
}

impl PartialEq for dyn SelectorKeyRef + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for dyn SelectorKeyRef + '_ {}

impl std::hash::Hash for dyn SelectorKeyRef + '_ {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl PartialEq for SelectorGalleyKey {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}

impl Eq for SelectorGalleyKey {}

impl std::hash::Hash for SelectorGalleyKey {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl<'a> std::borrow::Borrow<dyn SelectorKeyRef + 'a> for SelectorGalleyKey {
    fn borrow(&self) -> &(dyn SelectorKeyRef + 'a) {
        self
    }
}

fn cached_selector_galley(
    ctx: &egui::Context,
    p: &egui::Painter,
    text: &str,
    strong: bool,
    truncate: bool,
    font_size: f32,
    max_w: f32,
) -> std::sync::Arc<egui::Galley> {
    const MAX_ENTRIES: usize = 128;
    let cache_id = egui::Id::unique("ui-kit-selectors-galley-cache");
    let font_size_bits = font_size.to_bits();
    let max_w_bits = max_w.to_bits();
    let probe: (&str, bool, bool, u32, u32) = (text, strong, truncate, font_size_bits, max_w_bits);
    crate::galley_cache::cached_map_entry_borrowed(
        ctx,
        cache_id,
        MAX_ENTRIES,
        &probe as &dyn SelectorKeyRef,
        || SelectorGalleyKey {
            text: text.to_owned(),
            strong,
            truncate,
            font_size_bits,
            max_w_bits,
        },
        || {
            let font = if strong {
                theme::strong(font_size)
            } else {
                theme::font(font_size)
            };
            if truncate {
                let mut job = egui::text::LayoutJob::simple_singleline(
                    text.to_owned(),
                    font,
                    Color32::PLACEHOLDER,
                );
                job.wrap = egui::text::TextWrapping::truncate_at_width(max_w);
                p.layout_job(job)
            } else {
                p.layout(text.to_owned(), font, Color32::PLACEHOLDER, max_w)
            }
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selector_galley_cache_hits_and_preserves_elided() {
        let ctx = egui::Context::default();
        let mut g1 = None;
        let mut g2 = None;
        let mut g_trunc = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            g1 = Some(cached_selector_galley(
                ui.ctx(),
                p,
                "Option",
                false,
                false,
                13.5,
                120.0,
            ));
            g2 = Some(cached_selector_galley(
                ui.ctx(),
                p,
                "Option",
                false,
                false,
                13.5,
                120.0,
            ));
            g_trunc = Some(cached_selector_galley(
                ui.ctx(),
                p,
                "A very long menu item label that must truncate",
                true,
                true,
                13.5,
                40.0,
            ));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(b), Some(t)) = (g1.as_ref(), g2.as_ref(), g_trunc.as_ref()) {
            assert!(std::sync::Arc::ptr_eq(a, b));
            assert!(t.elided);
        } else {
            panic!("expected cached selector galleys");
        }
    }
}

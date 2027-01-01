//! Shared visual chrome helpers for Library cards and list rows.

use eframe::egui::{self, Color32, Rect, Sense, Stroke, StrokeKind, pos2, vec2};

use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI};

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

pub(super) fn paint_live_badge(
    p: &egui::Painter,
    pos: egui::Pos2,
    width: f32,
    gal: std::sync::Arc<egui::Galley>,
) {
    let lr = Rect::from_min_size(pos, vec2(width, 20.0));
    p.rect_filled(lr, 10.0, Color32::from_black_alpha(185));
    p.rect_stroke(
        lr,
        10.0,
        Stroke::new(1.0, theme::GOOD.gamma_multiply(0.6)),
        StrokeKind::Inside,
    );
    fx::dot(p, pos2(lr.left() + 9.5, lr.center().y), 3.2, theme::GOOD);
    p.galley(
        pos2(lr.left() + 16.5, lr.center().y - gal.size().y * 0.5),
        gal,
        theme::GOOD,
    );
}

pub(super) fn paint_badge_galley(
    p: &egui::Painter,
    at: egui::Pos2,
    gal: std::sync::Arc<egui::Galley>,
    color: Color32,
    max_w: f32,
) {
    let r = Rect::from_min_size(at, vec2((gal.size().x + 14.0).min(max_w), 20.0));
    p.rect_filled(r, 10.0, color.gamma_multiply(0.18));
    p.rect_stroke(
        r,
        10.0,
        Stroke::new(1.0, color.gamma_multiply(0.45)),
        StrokeKind::Inside,
    );
    p.with_clip_rect(r.shrink2(vec2(6.0, 0.0))).galley(
        pos2(r.left() + 7.0, r.center().y - gal.size().y * 0.5),
        gal,
        theme::mix(color, Color32::WHITE, 0.35),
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

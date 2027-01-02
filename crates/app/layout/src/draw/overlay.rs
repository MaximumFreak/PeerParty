use egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use peerparty_protocol::session::{NORM_SCALE, NormRect};

use crate::controls::{
    pad_hint_item, pad_hint_pair, paint_corner_handles, paint_snap_guides, paint_specular_top,
};
use crate::geometry::{divider_egui_rect, norm_to_egui, paint_bars};
use crate::studio::FixedResEntry;
use crate::{
    Axis, BAR_BG, BORDER, DragMode, LayoutStudio, PLAYER_COLORS, PadMode, SharedDivider,
    StudioInfo, pad, theme,
};
use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::Glyph;
use peerparty_ui_kit::theme::{ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2, WARN};

pub(super) struct CanvasOverlayArgs<'a> {
    pub(super) screen: Vec2,
    pub(super) canvas: Rect,
    pub(super) canvas_size: Vec2,
    pub(super) origin: Vec2,
    pub(super) info: &'a StudioInfo,
    pub(super) order: &'a [usize],
    pub(super) shown: &'a [NormRect],
    pub(super) pictures: &'a [Option<NormRect>],
    pub(super) dividers: &'a [SharedDivider],
    pub(super) hovered_divider: Option<usize>,
    pub(super) active_mon: usize,
    pub(super) mon_count: usize,
    pub(super) snap_on: bool,
    pub(super) style: pad::Style,
    pub(super) pad_adjust: bool,
}

struct PaneFramesArgs<'a> {
    screen: Vec2,
    canvas_size: Vec2,
    origin: Vec2,
    order: &'a [usize],
    shown: &'a [NormRect],
    pictures: &'a [Option<NormRect>],
    pad_adjust: bool,
}

struct AdjustCardArgs<'a> {
    screen: Vec2,
    canvas_size: Vec2,
    origin: Vec2,
    info: &'a StudioInfo,
    mon_count: usize,
    style: pad::Style,
}

impl LayoutStudio {
    pub(super) fn paint_canvas_overlay(&self, ui: &mut egui::Ui, args: CanvasOverlayArgs<'_>) {
        let CanvasOverlayArgs {
            screen,
            canvas,
            canvas_size,
            origin,
            info,
            order,
            shown,
            pictures,
            dividers,
            hovered_divider,
            active_mon,
            mon_count,
            snap_on,
            style,
            pad_adjust,
        } = args;
        self.paint_pane_frames(
            ui.painter(),
            PaneFramesArgs {
                screen,
                canvas_size,
                origin,
                order,
                shown,
                pictures,
                pad_adjust,
            },
        );

        // Magnetic snap alignment guides during active drag (when snap is engaged).
        if snap_on {
            paint_snap_guides(
                ui.painter(),
                &self.slots,
                &self.drag,
                canvas,
                active_mon,
                mon_count,
            );
        }

        // Controller Adjust Mode card centered on the selected pane.
        if pad_adjust && self.selected < self.slots.len() {
            self.paint_adjust_card(
                ui,
                AdjustCardArgs {
                    screen,
                    canvas_size,
                    origin,
                    info,
                    mon_count,
                    style,
                },
            );
        }

        // Shared divider bars + centered grip capsule + live percentage split readout.
        self.paint_dividers(
            ui.painter(),
            screen,
            canvas_size,
            origin,
            dividers,
            hovered_divider,
        );
    }

    fn paint_pane_frames(&self, p: &egui::Painter, args: PaneFramesArgs<'_>) {
        let PaneFramesArgs {
            screen,
            canvas_size,
            origin,
            order,
            shown,
            pictures,
            pad_adjust,
        } = args;
        let to_canvas = |n: NormRect| norm_to_egui(n, canvas_size).translate(origin);
        let swap_target = match &self.drag {
            Some(DragMode::Move {
                pane,
                swap_target: Some(target),
                ..
            }) => Some((*pane, *target)),
            _ => None,
        };

        for &i in order {
            let Some(&shown_rect) = shown.get(i) else {
                continue;
            };
            let pr = to_canvas(shown_rect);
            let color = PLAYER_COLORS
                .get(i % PLAYER_COLORS.len())
                .copied()
                .unwrap_or(Color32::WHITE);
            let is_sel = i == self.selected;
            let is_swap = swap_target.is_some_and(|(_, t)| t == i);
            if pictures.get(i).and_then(|x| *x).is_some()
                && let Some(slot) = self.slots.get(i)
            {
                paint_bars(p, to_canvas(slot.rect), pr, color);
            }

            if pad_adjust && !is_sel {
                p.rect_filled(pr, 2.0, Color32::from_rgba_premultiplied(0, 0, 0, 85));
            } else if is_swap {
                p.rect_filled(pr, 4.0, color.gamma_multiply(0.24));
            } else if is_sel {
                p.rect_filled(
                    pr,
                    2.0,
                    color.gamma_multiply(if pad_adjust { 0.10 } else { 0.05 }),
                );
            }

            let border_w = if is_swap || (pad_adjust && is_sel) {
                3.5
            } else if is_sel {
                2.5
            } else {
                1.5
            };
            let border_col = if is_swap {
                GOOD
            } else if pad_adjust && is_sel {
                ACCENT_HI
            } else if is_sel {
                color
            } else {
                color.gamma_multiply(0.75)
            };
            p.rect_stroke(
                pr.shrink(1.0),
                3.0,
                Stroke::new(border_w, border_col),
                egui::StrokeKind::Inside,
            );

            // Crisp corner L-handles so resize affordability is obvious immediately.
            paint_corner_handles(p, pr, border_col, if is_sel { 18.0 } else { 12.0 });

            if is_swap && let Some((src, dst)) = swap_target {
                let gal = peerparty_ui_kit::galley_cache::cached_map_entry(
                    p.ctx(),
                    egui::Id::unique("studio-swap-hint"),
                    peerparty_ui_kit::galley_cache::DEFAULT_CACHE_CAP,
                    (src, dst),
                    || {
                        let msg = t!("studio.swap_hint", a = src + 1, b = dst + 1);
                        p.layout_no_wrap(msg, theme::strong(14.0), TEXT)
                    },
                );
                let size = vec2((gal.size().x + 28.0).min(screen.x - 12.0), 38.0);
                let bounds = Rect::from_min_size(Pos2::ZERO, screen).shrink(6.0);
                let cx = pr.center().x.clamp(
                    bounds.left() + size.x / 2.0,
                    (bounds.right() - size.x / 2.0).max(bounds.left() + size.x / 2.0),
                );
                let cy = pr.center().y.clamp(
                    bounds.top() + size.y / 2.0,
                    (bounds.bottom() - size.y / 2.0).max(bounds.top() + size.y / 2.0),
                );
                let pill = Rect::from_center_size(pos2(cx, cy), size);
                fx::shadow(p, pill, 10.0, 18, 6, 120);
                fx::glow(p, pill, 10.0, GOOD.gamma_multiply(0.32), 12.0);
                p.rect_filled(pill, 10.0, BAR_BG);
                p.rect_stroke(pill, 10.0, Stroke::new(1.5, GOOD), egui::StrokeKind::Inside);
                paint_specular_top(p, pill, 10.0, 34);
                p.with_clip_rect(pill.shrink(4.0)).galley(
                    pos2(
                        pill.center().x - gal.size().x / 2.0,
                        pill.center().y - gal.size().y / 2.0,
                    ),
                    gal,
                    TEXT,
                );
            }
        }
    }

    fn paint_adjust_card(&self, ui: &mut egui::Ui, args: AdjustCardArgs<'_>) {
        let AdjustCardArgs {
            screen,
            canvas_size,
            origin,
            info,
            mon_count,
            style,
        } = args;
        let i = self.selected;
        let Some(slot) = self.slots.get(i) else {
            return;
        };
        let pr = norm_to_egui(slot.rect, canvas_size).translate(origin);
        let phys = slot.rect.to_pane_rect(info.screen.0, info.screen.1);
        let (vw, vh) = slot.virtual_size_for(phys.width, phys.height, info.screen.0, info.screen.1);
        let pw = (f32::from(slot.rect.w) / f32::from(NORM_SCALE) * 100.0).round() as u32;
        let ph = (f32::from(slot.rect.h) / f32::from(NORM_SCALE) * 100.0).round() as u32;
        let center = pr.center();
        egui::Area::new(egui::Id::unique("studio-adjust-card"))
            .order(egui::Order::Foreground)
            .constrain(true)
            .pivot(Align2::CENTER_CENTER)
            .fixed_pos(center)
            .show(ui.ctx(), |ui| {
                ui.set_max_width((screen.x - 24.0).max(260.0));
                let bg_slot = ui.painter().add(egui::Shape::Noop);
                let out = egui::Frame::new()
                    .fill(BAR_BG)
                    .stroke(Stroke::new(1.5, ACCENT_HI))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(16, 10))
                    .show(ui, |ui| {
                        ui.vertical_centered(|ui| {
                            ui.spacing_mut().item_spacing.y = 6.0;
                            let head = format!(
                                "{}  ·  {vw}×{vh} ({pw}% × {ph}%)",
                                t!("studio.editing_pane", n = i + 1)
                            );
                            ui.label(
                                egui::RichText::new(head)
                                    .font(theme::strong(13.5))
                                    .color(TEXT),
                            );
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                pad_hint_item(ui, Glyph::Dpad, t!("studio.pad_resize"), style);
                                pad_hint_item(ui, Glyph::RStick, t!("studio.pad_move"), style);
                                pad_hint_item(ui, Glyph::West, t!("studio.pad_swap"), style);
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing.x = 12.0;
                                pad_hint_item(ui, Glyph::Lt, t!("studio.pad_fine"), style);
                                pad_hint_item(
                                    ui,
                                    Glyph::North,
                                    if self.snap {
                                        t!("studio.snap")
                                    } else {
                                        t!("studio.snap_off")
                                    },
                                    style,
                                );
                                if mon_count > 1 {
                                    pad_hint_pair(
                                        ui,
                                        Glyph::Lb,
                                        Glyph::Rb,
                                        t!("shell.hint_monitor"),
                                        style,
                                    );
                                }
                                pad_hint_item(ui, Glyph::South, t!("studio.pad_back"), style);
                            });
                        });
                    });
                let ar = out.response.rect;
                ui.painter().set(
                    bg_slot,
                    egui::Shape::Vec(vec![
                        fx::glow_shape(ar, 12.0, ACCENT.gamma_multiply(0.28), 18.0),
                        egui::Shadow {
                            offset: [0, 10],
                            blur: 28,
                            spread: 0,
                            color: Color32::from_black_alpha(135),
                        }
                        .as_shape(ar, 12.0)
                        .into(),
                    ]),
                );
                paint_specular_top(ui.painter(), ar, 12.0, 34);
            });
    }

    fn paint_dividers(
        &self,
        p: &egui::Painter,
        screen: Vec2,
        canvas_size: Vec2,
        origin: Vec2,
        dividers: &[SharedDivider],
        hovered_divider: Option<usize>,
    ) {
        let active_div = match &self.drag {
            Some(DragMode::Divider { divider, .. }) => Some(divider),
            _ => None,
        };
        for (di, d) in dividers.iter().enumerate() {
            let is_hot = hovered_divider == Some(di)
                || active_div.is_some_and(|divider| {
                    divider.axis == d.axis
                        && divider.neg == d.neg
                        && divider.pos_panes == d.pos_panes
                });
            let rect =
                divider_egui_rect(d, canvas_size, if is_hot { 5.0 } else { 2.0 }).translate(origin);
            let col = if is_hot {
                ACCENT_HI
            } else {
                Color32::from_rgba_premultiplied(255, 255, 255, 76)
            };
            if is_hot {
                fx::glow(p, rect, 2.5, ACCENT.gamma_multiply(0.45), 10.0);
            }
            p.rect_filled(rect, 2.5, col);
            let grip_size = match d.axis {
                Axis::Vertical => vec2(
                    if is_hot { 10.0 } else { 6.0 },
                    (rect.height() * 0.16).clamp(24.0, 44.0),
                ),
                Axis::Horizontal => vec2(
                    (rect.width() * 0.16).clamp(24.0, 44.0),
                    if is_hot { 10.0 } else { 6.0 },
                ),
            };
            let grip = Rect::from_center_size(rect.center(), grip_size);
            if is_hot {
                fx::glow(p, grip, 5.0, ACCENT.gamma_multiply(0.55), 8.0);
            }
            p.rect_filled(grip, 5.0, if is_hot { ACCENT_HI } else { BAR_BG });
            p.rect_stroke(
                grip,
                5.0,
                Stroke::new(
                    1.0,
                    if is_hot {
                        Color32::WHITE
                    } else {
                        Color32::from_white_alpha(110)
                    },
                ),
                egui::StrokeKind::Inside,
            );
        }
        if let Some(d) = active_div {
            let pos = d
                .neg
                .first()
                .and_then(|&i| self.slots.get(i))
                .map(|slot| match d.axis {
                    Axis::Vertical => slot.rect.right(),
                    Axis::Horizontal => slot.rect.bottom(),
                })
                .unwrap_or(d.pos);
            let pct_a = (f32::from(pos) / f32::from(NORM_SCALE) * 100.0).round() as u32;
            let pct_b = 100u32.saturating_sub(pct_a);
            let free_tag = self.kbm.alt_down && self.snap;
            let gal = peerparty_ui_kit::galley_cache::cached_map_entry(
                p.ctx(),
                egui::Id::unique("studio-divider-badge"),
                peerparty_ui_kit::galley_cache::DEFAULT_CACHE_CAP,
                (pct_a, free_tag),
                || {
                    let txt = if free_tag {
                        format!("{pct_a}%  |  {pct_b}%  ·  {}", t!("studio.free_tag"))
                    } else {
                        format!("{pct_a}%  |  {pct_b}%")
                    };
                    p.layout_no_wrap(txt, theme::strong(12.5), TEXT)
                },
            );
            let size = vec2((gal.size().x + 22.0).min(screen.x - 12.0), 26.0);
            let bounds = Rect::from_min_size(Pos2::ZERO, screen).shrink(6.0);
            let target = self.cursor + vec2(0.0, -26.0);
            let cx = target.x.clamp(
                bounds.left() + size.x / 2.0,
                (bounds.right() - size.x / 2.0).max(bounds.left() + size.x / 2.0),
            );
            let cy = target.y.clamp(
                bounds.top() + size.y / 2.0,
                (bounds.bottom() - size.y / 2.0).max(bounds.top() + size.y / 2.0),
            );
            let badge = Rect::from_center_size(pos2(cx, cy), size);
            let accent = if free_tag { WARN } else { ACCENT_HI };
            fx::shadow(p, badge, 8.0, 14, 4, 110);
            p.rect_filled(badge, 8.0, BAR_BG);
            p.rect_stroke(
                badge,
                8.0,
                Stroke::new(1.0, accent),
                egui::StrokeKind::Inside,
            );
            paint_specular_top(p, badge, 8.0, 30);
            p.with_clip_rect(badge.shrink(4.0)).galley(
                pos2(
                    badge.center().x - gal.size().x / 2.0,
                    badge.center().y - gal.size().y / 2.0,
                ),
                gal,
                TEXT,
            );
        }
    }

    pub(super) fn draw_bottom_hints_and_notice(
        &self,
        ui: &mut egui::Ui,
        screen: Vec2,
        mon_count: usize,
        style: pad::Style,
        embedded: bool,
        fixed_res: &[FixedResEntry],
    ) {
        let hints_h = if !embedded {
            let hints_resp = egui::Area::new(egui::Id::unique("studio-hints"))
                .order(egui::Order::Foreground)
                .constrain(true)
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -14.0))
                .show(ui.ctx(), |ui| {
                    ui.set_max_width((screen.x - 24.0).max(280.0));
                    let shadow_slot = ui.painter().add(egui::Shape::Noop);
                    let out = egui::Frame::new()
                        .fill(BAR_BG)
                        .stroke(Stroke::new(1.0, BORDER))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(14, 7))
                        .show(ui, |ui| {
                            if self.pad.using_pad {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(12.0, 4.0);
                                    match self.pad.mode {
                                        PadMode::Browse => {
                                            pad_hint_item(
                                                ui,
                                                Glyph::Dpad,
                                                t!("studio.pad_select"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::South,
                                                t!("studio.pad_edit"),
                                                style,
                                            );
                                            pad_hint_pair(
                                                ui,
                                                Glyph::Lb,
                                                Glyph::Rb,
                                                t!("studio.pad_preset"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::North,
                                                t!("studio.scale_prefix"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::West,
                                                t!("studio.ratio_prefix"),
                                                style,
                                            );
                                            pad_hint_item(ui, Glyph::Lt, t!("studio.sound"), style);
                                            pad_hint_item(ui, Glyph::Rt, t!("studio.zoom"), style);
                                            pad_hint_item(
                                                ui,
                                                Glyph::Back,
                                                t!("shell.hint_rotate"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::East,
                                                t!("studio.done"),
                                                style,
                                            );
                                        }
                                        PadMode::Toolbar { .. } => {
                                            pad_hint_item(
                                                ui,
                                                Glyph::Dpad,
                                                t!("shell.hint_navigate"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::South,
                                                t!("hint.select"),
                                                style,
                                            );
                                            pad_hint_item(ui, Glyph::East, t!("hint.back"), style);
                                        }
                                        PadMode::Adjust => {
                                            pad_hint_item(
                                                ui,
                                                Glyph::Dpad,
                                                t!("studio.pad_resize"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::Lt,
                                                t!("studio.pad_fine"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::RStick,
                                                t!("studio.pad_move"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::West,
                                                t!("studio.pad_swap"),
                                                style,
                                            );
                                            if mon_count > 1 {
                                                pad_hint_pair(
                                                    ui,
                                                    Glyph::Lb,
                                                    Glyph::Rb,
                                                    t!("shell.hint_monitor"),
                                                    style,
                                                );
                                            }
                                            pad_hint_item(
                                                ui,
                                                Glyph::North,
                                                t!("studio.snap"),
                                                style,
                                            );
                                            pad_hint_item(
                                                ui,
                                                Glyph::South,
                                                t!("studio.pad_back"),
                                                style,
                                            );
                                        }
                                    }
                                });
                            } else {
                                ui.horizontal_wrapped(|ui| {
                                    ui.spacing_mut().item_spacing = vec2(10.0, 4.0);
                                    ui.label(
                                        egui::RichText::new(t!("studio.hints"))
                                            .font(theme::font(12.0))
                                            .color(TEXT2),
                                    );
                                    if self.kbm.alt_down && self.snap {
                                        ui.label(
                                            egui::RichText::new(t!("studio.snap_alt_off"))
                                                .font(theme::strong(12.0))
                                                .color(WARN),
                                        );
                                    }
                                    if self.pad.connected {
                                        peerparty_ui_kit::shared::top_bar_divider_h(ui, 14.0);
                                        pad_hint_item(
                                            ui,
                                            Glyph::Dpad,
                                            t!("studio.pad_available"),
                                            style,
                                        );
                                    }
                                });
                            }
                        });
                    let hr = out.response.rect;
                    ui.painter().set(
                        shadow_slot,
                        egui::Shadow {
                            offset: [0, 8],
                            blur: 24,
                            spread: 0,
                            color: Color32::from_black_alpha(115),
                        }
                        .as_shape(hr, 10.0),
                    );
                    paint_specular_top(ui.painter(), hr, 10.0, 26);
                });
            14.0 + hints_resp.response.rect.height() + 8.0
        } else {
            peerparty_ui_kit::shared::BOTTOM_BAR_H + 10.0
        };

        // Notice when any game kept its previous resolution after a pane resize settled
        // (anchored above the hint bar using its actual wrapped height so they never overlap).
        if !fixed_res.is_empty() {
            let notice_offset = -hints_h;
            egui::Area::new(egui::Id::unique("studio-fixed-res"))
                .interactable(false)
                .order(egui::Order::Foreground)
                .constrain(true)
                .anchor(Align2::CENTER_BOTTOM, vec2(0.0, notice_offset))
                .show(ui.ctx(), |ui| {
                    ui.set_max_width((screen.x - 24.0).max(280.0));
                    let shadow_slot = ui.painter().add(egui::Shape::Noop);
                    let out = egui::Frame::new()
                        .fill(BAR_BG)
                        .stroke(Stroke::new(1.0, WARN.gamma_multiply(0.85)))
                        .corner_radius(CornerRadius::same(10))
                        .inner_margin(egui::Margin::symmetric(14, 6))
                        .show(ui, |ui| {
                            ui.add(
                                egui::Label::new(
                                    egui::RichText::new(t!("studio.fixed_res_notice"))
                                        .font(theme::font(12.0))
                                        .color(WARN),
                                )
                                .wrap(),
                            );
                        });
                    let nr = out.response.rect;
                    ui.painter().set(
                        shadow_slot,
                        egui::Shadow {
                            offset: [0, 6],
                            blur: 18,
                            spread: 0,
                            color: Color32::from_black_alpha(115),
                        }
                        .as_shape(nr, 10.0),
                    );
                    paint_specular_top(ui.painter(), nr, 10.0, 26);
                });
        }
    }
}

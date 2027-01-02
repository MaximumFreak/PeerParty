use egui::{self, Color32, CornerRadius, Rect, Stroke, Vec2, pos2, vec2};
use peerparty_protocol::session::{NormRect, PaneFit, VirtualAspect};

use crate::controls::{PillButton, paint_specular_top, pill_button, pill_button_ex};
use crate::geometry::{move_pane_to_monitor, norm_to_egui, slot_monitor};
use crate::studio::FixedResEntry;
use crate::{
    LayoutStudio, PILL_BG, PLAYER_COLORS, PadMode, PlayerInfo, StudioAction, StudioInfo, pad, theme,
};
use peerparty_rt::t;
use peerparty_ui_kit::fx;
use peerparty_ui_kit::icons::{Glyph, Icon};
use peerparty_ui_kit::theme::{TEXT2, WARN};

pub(super) struct PanePillsArgs<'a> {
    pub(super) screen: Vec2,
    pub(super) canvas_size: Vec2,
    pub(super) origin: Vec2,
    pub(super) bar_rect: Rect,
    pub(super) info: &'a StudioInfo,
    pub(super) order: &'a [usize],
    pub(super) shown: &'a [NormRect],
    pub(super) pictures: &'a [Option<NormRect>],
    pub(super) fixed_res: &'a [FixedResEntry],
    pub(super) mon_count: usize,
    pub(super) style: pad::Style,
    pub(super) pad_browse: bool,
    pub(super) embedded: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum PillResKey {
    Gone,
    Starting,
    Fixed(u32, u32, u32, u32),
    Virtual(u32, u32),
}

struct PillHeaderArgs<'a> {
    i: usize,
    p_info: Option<&'a PlayerInfo>,
    info: &'a StudioInfo,
    fixed_res: &'a [FixedResEntry],
    color: Color32,
    compact: bool,
    max_pill_w: f32,
}

struct PillActionsArgs {
    i: usize,
    pr: Rect,
    picture: Option<NormRect>,
    zoomed: Option<usize>,
    muted: bool,
    mon_count: usize,
    style: pad::Style,
    show_pad: bool,
    compact: bool,
    embedded: bool,
}

impl LayoutStudio {
    pub(super) fn draw_pane_pills(
        &mut self,
        ui: &mut egui::Ui,
        args: PanePillsArgs<'_>,
        ui_blocked: &mut Vec<Rect>,
        actions: &mut Vec<StudioAction>,
    ) {
        let PanePillsArgs {
            screen,
            canvas_size,
            origin,
            bar_rect,
            info,
            order,
            shown,
            pictures,
            fixed_res,
            mon_count,
            style,
            pad_browse,
            embedded,
        } = args;
        let to_canvas = |n: NormRect| norm_to_egui(n, canvas_size).translate(origin);
        for &i in order {
            let Some(&shown_rect) = shown.get(i) else {
                continue;
            };
            let pr = to_canvas(shown_rect);
            let p_info = info.players.get(i);
            let muted = p_info.is_some_and(|p| p.muted);
            let gone = p_info.is_some_and(|p| p.gone);
            let color = if gone {
                TEXT2
            } else {
                PLAYER_COLORS
                    .get(i % PLAYER_COLORS.len())
                    .copied()
                    .unwrap_or(Color32::WHITE)
            };
            let mut pill_y = pr.top() + 10.0;
            if pr.intersects(bar_rect.expand(6.0)) && pill_y < bar_rect.bottom() + 8.0 {
                pill_y = bar_rect.bottom() + 8.0;
            }
            let pill_x = (pr.left() + 10.0).min((pr.right() - 180.0).max(pr.left() + 6.0));
            let max_pill_w = (pr.width() - 16.0).clamp(160.0, (screen.x - 24.0).max(160.0));
            let is_sel = i == self.selected;
            let show_pad = is_sel && pad_browse;
            let compact = pr.width() < if show_pad { 440.0 } else { 360.0 };
            let resp = egui::Area::new(egui::Id::unique(("studio-pill", i)))
                .order(egui::Order::Middle)
                .constrain(true)
                .fixed_pos(pos2(pill_x, pill_y))
                .show(ui.ctx(), |ui| {
                    ui.set_max_width(max_pill_w);
                    let bg_slot = ui.painter().add(egui::Shape::Noop);
                    let out = egui::Frame::new()
                        .fill(PILL_BG)
                        .stroke(Stroke::new(
                            if is_sel { 1.8 } else { 1.2 },
                            if is_sel {
                                color
                            } else {
                                color.gamma_multiply(0.75)
                            },
                        ))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(egui::Margin::symmetric(8, 4))
                        .show(ui, |ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = vec2(5.0, 4.0);
                                self.draw_pane_pill_header(
                                    ui,
                                    PillHeaderArgs {
                                        i,
                                        p_info,
                                        info,
                                        fixed_res,
                                        color,
                                        compact,
                                        max_pill_w,
                                    },
                                );
                                self.draw_pane_pill_actions(
                                    ui,
                                    PillActionsArgs {
                                        i,
                                        pr,
                                        picture: pictures.get(i).copied().flatten(),
                                        zoomed: info.zoomed,
                                        muted,
                                        mon_count,
                                        style,
                                        show_pad,
                                        compact,
                                        embedded,
                                    },
                                    actions,
                                );
                            });
                        });
                    let pr_card = out.response.rect;
                    let mut bg = Vec::with_capacity(if is_sel { 2 } else { 1 });
                    bg.push(
                        egui::Shadow {
                            offset: [0, 5],
                            blur: 16,
                            spread: 0,
                            color: Color32::from_black_alpha(95),
                        }
                        .as_shape(pr_card, 9.0)
                        .into(),
                    );
                    if is_sel {
                        bg.push(fx::glow_shape(
                            pr_card,
                            9.0,
                            color.gamma_multiply(0.24),
                            12.0,
                        ));
                    }
                    ui.painter().set(bg_slot, egui::Shape::Vec(bg));
                    paint_specular_top(ui.painter(), pr_card, 9.0, if is_sel { 32 } else { 20 });
                });
            ui_blocked.push(resp.response.rect.expand(2.0));
        }
    }

    fn draw_pane_pill_header(&self, ui: &mut egui::Ui, args: PillHeaderArgs<'_>) {
        let PillHeaderArgs {
            i,
            p_info,
            info,
            fixed_res,
            color,
            compact,
            max_pill_w,
        } = args;
        let pname = p_info
            .map(|p| p.name.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("");
        let starting = p_info.is_some_and(|p| p.starting);
        let gone = p_info.is_some_and(|p| p.gone);
        let Some(slot) = self.slots.get(i) else {
            return;
        };
        let phys = slot.rect.to_pane_rect(info.screen.0, info.screen.1);
        let (vw, vh) = slot.virtual_size_for(phys.width, phys.height, info.screen.0, info.screen.1);
        // Player badge dot + name + live resolution readout.
        let title = if compact || pname.is_empty() {
            peerparty_ui_kit::theme::player_label(i)
        } else {
            std::borrow::Cow::Owned(format!("P{} · {pname}", i + 1))
        };
        ui.add(
            egui::Label::new(
                egui::RichText::new(title)
                    .font(theme::strong(12.5))
                    .color(color),
            )
            .truncate(),
        );
        if !compact {
            let fixed = fixed_res.iter().find(|&&(idx, _, _)| idx == i);
            let (res_key, res_col) = if gone {
                (PillResKey::Gone, TEXT2)
            } else if starting {
                (PillResKey::Starting, TEXT2)
            } else if let Some(&(_, (pw, ph), _)) = fixed {
                (PillResKey::Fixed(pw, ph, vw, vh), WARN)
            } else {
                (PillResKey::Virtual(vw, vh), TEXT2)
            };
            let res_gal = peerparty_ui_kit::galley_cache::cached_map_entry(
                ui.ctx(),
                egui::Id::unique("studio-pill-res"),
                peerparty_ui_kit::galley_cache::DEFAULT_CACHE_CAP,
                res_key,
                || {
                    let text = match res_key {
                        PillResKey::Gone => t!("overlay.seat_gone").to_string(),
                        PillResKey::Starting => t!("studio.starting").to_string(),
                        PillResKey::Fixed(pw, ph, vw, vh) => format!("{pw}×{ph} → {vw}×{vh}"),
                        PillResKey::Virtual(vw, vh) => format!("{vw}×{vh}"),
                    };
                    ui.painter()
                        .layout_no_wrap(text, theme::font(11.5), Color32::PLACEHOLDER)
                },
            );
            let (res_rect, _) = ui.allocate_exact_size(res_gal.size(), egui::Sense::hover());
            ui.painter().galley(res_rect.min, res_gal, res_col);
            if let Some(inp) = p_info
                .map(|p| p.input_summary.as_str())
                .filter(|s| !s.is_empty())
            {
                let max_inp_w = (max_pill_w - 28.0).max(60.0);
                let gal = peerparty_ui_kit::galley_cache::cached_truncated(
                    ui.painter(),
                    egui::Id::unique(("studio-pill-inp", i)),
                    inp,
                    theme::strong(10.5),
                    max_inp_w,
                );
                let (ir, iresp) = ui.allocate_exact_size(
                    vec2((gal.size().x + 10.0).min(max_pill_w - 16.0), 17.0),
                    egui::Sense::hover(),
                );
                ui.painter()
                    .rect_filled(ir, 5.0, color.gamma_multiply(0.16));
                ui.painter()
                    .with_clip_rect(ir.shrink2(vec2(3.0, 0.0)))
                    .galley(
                        pos2(ir.left() + 5.0, ir.center().y - gal.size().y / 2.0),
                        gal,
                        color,
                    );
                iresp.on_hover_text(inp);
            }
        }
    }

    fn draw_pane_pill_actions(
        &mut self,
        ui: &mut egui::Ui,
        args: PillActionsArgs,
        actions: &mut Vec<StudioAction>,
    ) {
        let PillActionsArgs {
            i,
            pr,
            picture,
            zoomed,
            muted,
            mon_count,
            style,
            show_pad,
            compact,
            embedded,
        } = args;
        if show_pad
            && pill_button(
                ui,
                t!("studio.edit_pane"),
                false,
                true,
                Some(Glyph::South),
                style,
                None,
            )
        {
            self.pad.mode = PadMode::Adjust;
            self.dirty = true;
        }
        let Some(cur_fit) = self.slots.get(i).map(|s| s.fit) else {
            return;
        };
        let fit_txt = match cur_fit {
            PaneFit::Fit => t!("studio.fit"),
            PaneFit::Fill => t!("studio.fill"),
            PaneFit::Stretch => t!("studio.stretch"),
        };
        let fit_label = if compact {
            fit_txt.to_string()
        } else {
            format!("{}: {fit_txt}", t!("studio.scale_prefix"))
        };
        if pill_button(
            ui,
            &fit_label,
            cur_fit != PaneFit::Fit,
            false,
            show_pad.then_some(Glyph::North),
            style,
            Some(t!("studio.tip_scale")),
        ) && let Some(slot) = self.slots.get_mut(i)
        {
            slot.fit = slot.fit.next();
            self.selected = i;
            actions.push(StudioAction::Commit(self.slots.clone()));
            self.dirty = true;
        }
        let Some(cur_aspect) = self.slots.get(i).map(|s| s.aspect) else {
            return;
        };
        let asp_val = match cur_aspect {
            VirtualAspect::MatchPane => t!("studio.aspect_match").to_string(),
            VirtualAspect::Ratio { num, den } => format!("{num}:{den}"),
        };
        let asp_label = if compact {
            asp_val
        } else {
            format!("{}: {asp_val}", t!("studio.ratio_prefix"))
        };
        if pill_button(
            ui,
            &asp_label,
            cur_aspect != VirtualAspect::MatchPane,
            false,
            show_pad.then_some(Glyph::West),
            style,
            Some(t!("studio.tip_ratio")),
        ) && let Some(slot) = self.slots.get_mut(i)
        {
            slot.aspect = slot.aspect.next();
            self.selected = i;
            actions.push(StudioAction::Commit(self.slots.clone()));
            self.dirty = true;
        }
        if let Some(pic) = picture
            && pill_button(
                ui,
                t!("studio.trim"),
                false,
                false,
                None,
                style,
                Some(t!("studio.tip_trim")),
            )
            && let Some(slot) = self.slots.get_mut(i)
        {
            slot.rect = pic;
            slot.keep_picture = true;
            self.selected = i;
            actions.push(StudioAction::Commit(self.slots.clone()));
            self.dirty = true;
        }
        let Some(rot_deg) = self.slots.get(i).map(|s| s.rotation_degrees()) else {
            return;
        };
        let rot_lbl = format!("{rot_deg}°");
        let rot_glyph = (show_pad && !(embedded && mon_count > 1)).then_some(Glyph::Back);
        if pill_button_ex(
            ui,
            PillButton {
                icon: Some(Icon::Refresh),
                active: rot_deg != 0,
                glyph: rot_glyph,
                tip: Some(t!("studio.tip_rotate")),
                ..PillButton::new(&rot_lbl, style)
            },
        ) && let Some(slot) = self.slots.get_mut(i)
        {
            slot.rotate_cw();
            self.selected = i;
            actions.push(StudioAction::Commit(self.slots.clone()));
            self.dirty = true;
        }
        let mute_txt = if muted {
            t!("studio.muted")
        } else {
            t!("studio.sound")
        };
        if pill_button(
            ui,
            mute_txt,
            muted,
            false,
            show_pad.then_some(Glyph::Lt),
            style,
            Some(t!("studio.tip_mute")),
        ) {
            self.selected = i;
            actions.push(StudioAction::ToggleMute(i));
            self.dirty = true;
        }
        if mon_count > 1
            && let Some(slot) = self.slots.get(i)
        {
            let cur_m = slot_monitor(slot, mon_count);
            let next_m = (cur_m + 1) % mon_count;
            let move_lbl = format!("→ M{}", next_m + 1);
            if pill_button(
                ui,
                &move_lbl,
                false,
                false,
                None,
                style,
                Some(t!("studio.tip_move_monitor")),
            ) {
                move_pane_to_monitor(&mut self.slots, i, next_m, mon_count);
                self.selected = i;
                self.active_monitor = next_m;
                actions.push(StudioAction::Commit(self.slots.clone()));
                self.dirty = true;
            }
        }
        if (!compact || show_pad)
            && pr.width() >= 220.0
            && pill_button(
                ui,
                t!("studio.zoom"),
                zoomed == Some(i),
                false,
                show_pad.then_some(Glyph::Rt),
                style,
                Some(t!("studio.tip_zoom")),
            )
        {
            actions.push(StudioAction::ToggleZoom(i));
            self.dirty = true;
        }
    }
}

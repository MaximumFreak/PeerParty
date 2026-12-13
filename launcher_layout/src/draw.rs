use eframe::egui::{self, Align2, Color32, CornerRadius, Pos2, Rect, Stroke, Vec2, pos2, vec2};
use peerparty_protocol::session::{NORM_SCALE, PaneFit, VirtualAspect};

use super::controls::*;
use super::geometry::*;
use super::pad_nav::ToolbarItem;
use super::*;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::fx;
use peerparty_launcher_ui_kit::icons::{Glyph, Icon};
use peerparty_launcher_ui_kit::theme::{ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2, WARN};

impl LayoutStudio {
    /// Embedded interactive Layout Studio canvas inside the unified zoom-out shell's
    /// `stage_rect` (with floating toolbar docked at `toolbar_y` below the shell tab bar).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_embedded(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        stage_rect: Rect,
        toolbar_y: f32,
        info: &StudioInfo,
        cursor: Pos2,
        pointer_down: bool,
        pressed_now: bool,
        released_now: bool,
        alt_down: bool,
        actions: &mut Vec<StudioAction>,
    ) {
        self.cursor = cursor;
        self.kbm.pointer_down = pointer_down;
        self.kbm.alt_down = alt_down;
        self.draw_ui_in_canvas(
            ui,
            screen,
            stage_rect,
            toolbar_y,
            info,
            pressed_now,
            released_now,
            true,
            actions,
        );
    }

    pub(super) fn draw_ui(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        info: &StudioInfo,
        pressed_now: bool,
        released_now: bool,
        actions: &mut Vec<StudioAction>,
    ) {
        let canvas = Rect::from_min_size(Pos2::ZERO, screen);
        self.draw_ui_in_canvas(
            ui,
            screen,
            canvas,
            14.0,
            info,
            pressed_now,
            released_now,
            false,
            actions,
        );
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_ui_in_canvas(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        canvas: Rect,
        bar_y: f32,
        info: &StudioInfo,
        pressed_now: bool,
        released_now: bool,
        embedded: bool,
        actions: &mut Vec<StudioAction>,
    ) {
        let canvas_size = canvas.size();
        let origin = canvas.min.to_vec2();
        let local_cursor = pos2(self.cursor.x - origin.x, self.cursor.y - origin.y);
        let count = self.slots.len();
        let mon_count = info.monitor_count.max(1);
        self.active_monitor = self.active_monitor.min(mon_count - 1);
        let active_mon = self.active_monitor;
        let snap_on = self.snap && !self.kbm.alt_down;
        let dividers = find_shared_dividers_on(&self.slots, active_mon, mon_count);
        // Where each pane's picture is when it leaves black bars: the box, the handles
        // and the grab are the picture's, and the bars are empty room.
        let picture = |i: usize| info.pictures.get(i).copied().flatten();
        let pictures: Vec<Option<NormRect>> = (0..count)
            .map(|i| picture_rect(&self.slots[i], picture(i), info.screen))
            .collect();
        let shown: Vec<NormRect> = (0..count)
            .map(|i| pictures[i].unwrap_or(self.slots[i].rect))
            .collect();
        let fitted = fit_pictures_on(
            &self.slots,
            &info.pictures,
            info.screen,
            active_mon,
            mon_count,
        )
        .filter(|f| *f != self.slots);
        let fixed_res = fixed_res_panes(
            &self.slots,
            info,
            active_mon,
            self.drag.is_none() && self.notice_due.is_none(),
        );
        let style = self.pad.style;
        let pad_browse = self.pad.using_pad && self.pad.mode == PadMode::Browse;
        let pad_adjust = self.pad.using_pad && self.pad.mode == PadMode::Adjust;
        let toolbar_focus = self.focused_toolbar_item(info);

        // Track interactive button rects so direct pane drags don't steal button clicks.
        let mut ui_blocked: Vec<Rect> = Vec::new();

        // 1. Top floating toolbar (docked below the shell tab bar when embedded).
        let bar_rect = self.draw_top_toolbar(
            ui,
            screen,
            bar_y,
            count,
            mon_count,
            active_mon,
            &fitted,
            style,
            pad_browse,
            pad_adjust,
            toolbar_focus.as_ref(),
            embedded,
            actions,
        );
        ui_blocked.push(bar_rect.expand(4.0));

        // 2. Per-pane control pills on the active monitor (avoiding overlap with top toolbar).
        let active_mon = self.active_monitor.min(mon_count - 1);
        let mut order: Vec<usize> = (0..count)
            .filter(|&i| {
                self.slots
                    .get(i)
                    .is_some_and(|s| slot_monitor(s, mon_count) == active_mon)
            })
            .collect();
        order.sort_by_key(|&i| (self.slots[i].z, i));

        self.draw_pane_pills(
            ui,
            screen,
            canvas_size,
            origin,
            bar_rect,
            info,
            &order,
            &shown,
            &pictures,
            &fixed_res,
            mon_count,
            style,
            pad_browse,
            embedded,
            &mut ui_blocked,
            actions,
        );

        // 3. Direct manipulation (dividers, corners/edges, move/swap) inside `canvas`.
        let hovered_divider = self.handle_canvas_drag(
            ui,
            canvas,
            canvas_size,
            local_cursor,
            info,
            &dividers,
            &shown,
            &pictures,
            active_mon,
            mon_count,
            snap_on,
            pressed_now,
            released_now,
            &ui_blocked,
            actions,
        );

        // 4. Paint pane frames, corner handles, shared dividers, and swap/adjust indicators.
        self.paint_canvas_overlay(
            ui,
            screen,
            canvas,
            canvas_size,
            origin,
            info,
            &order,
            &shown,
            &pictures,
            &dividers,
            hovered_divider,
            active_mon,
            mon_count,
            snap_on,
            style,
            pad_adjust,
        );

        // 5. Bottom prompt / hint bar & fixed-resolution notice.
        self.draw_bottom_hints_and_notice(ui, screen, mon_count, style, embedded, &fixed_res);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_top_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        bar_y: f32,
        count: usize,
        mon_count: usize,
        active_mon: usize,
        fitted: &Option<Vec<PaneSlot>>,
        style: pad::Style,
        pad_browse: bool,
        pad_adjust: bool,
        toolbar_focus: Option<&ToolbarItem>,
        embedded: bool,
        actions: &mut Vec<StudioAction>,
    ) -> Rect {
        let bar_h = 42.0;
        let top_area = egui::Area::new(egui::Id::unique("studio-toolbar"))
            .order(egui::Order::Foreground)
            .constrain(true)
            .anchor(Align2::CENTER_TOP, vec2(0.0, bar_y))
            .show(ui.ctx(), |ui| {
                ui.set_max_width((screen.x - 24.0).max(320.0));
                let shadow_slot = ui.painter().add(egui::Shape::Noop);
                let out = egui::Frame::new()
                    .fill(BAR_BG)
                    .stroke(Stroke::new(1.0, BORDER))
                    .corner_radius(CornerRadius::same(12))
                    .inner_margin(egui::Margin::symmetric(12, 6))
                    .show(ui, |ui| {
                        ui.set_min_height(bar_h - 12.0);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                            if !embedded {
                                ui.label(
                                    egui::RichText::new(t!("studio.title"))
                                        .font(theme::strong(13.5))
                                        .color(TEXT),
                                );
                            }
                            if mon_count > 1 {
                                if !embedded {
                                    peerparty_launcher_ui_kit::shared::top_bar_divider(ui);
                                }
                                if pad_browse && embedded {
                                    inline_glyph(ui, Glyph::Back, style);
                                }
                                for m in 0..mon_count {
                                    let n_here = self
                                        .slots
                                        .iter()
                                        .filter(|s| slot_monitor(s, mon_count) == m)
                                        .count();
                                    let lbl = format!("M{} ({n_here})", m + 1);
                                    let focused = toolbar_focus == Some(&ToolbarItem::Monitor(m));
                                    if pill_button_focused(
                                        ui,
                                        &lbl,
                                        m == active_mon,
                                        false,
                                        focused,
                                        None,
                                        style,
                                        Some(t!("studio.tip_monitor")),
                                    ) {
                                        self.set_active_monitor(m, mon_count);
                                    }
                                }
                            }
                            peerparty_launcher_ui_kit::shared::top_bar_divider(ui);
                            if pad_browse && !embedded {
                                inline_glyph(ui, Glyph::Lb, style);
                            }
                            for (label, preset, tip) in preset_list(count, mon_count) {
                                let is_cur = preset.to_slots_for(count, mon_count) == self.slots;
                                let focused =
                                    toolbar_focus == Some(&ToolbarItem::Preset(preset.clone()));
                                if pill_button_focused(
                                    ui, label, is_cur, false, focused, None, style, tip,
                                ) {
                                    self.slots = preset.to_slots_for(count, mon_count);
                                    self.active_monitor = self
                                        .slots
                                        .get(self.selected)
                                        .map_or(0, |s| slot_monitor(s, mon_count));
                                    self.drag = None;
                                    actions.push(StudioAction::Preset(preset));
                                    self.dirty = true;
                                }
                            }
                            if pad_browse && !embedded {
                                inline_glyph(ui, Glyph::Rb, style);
                            }
                            if let Some(f) = fitted
                                && pill_button_focused(
                                    ui,
                                    t!("studio.fit_pictures"),
                                    false,
                                    false,
                                    toolbar_focus == Some(&ToolbarItem::FitPictures),
                                    pad_browse.then_some(Glyph::LStick),
                                    style,
                                    Some(t!("studio.tip_fit_pictures")),
                                )
                            {
                                self.slots = f.clone();
                                self.drag = None;
                                actions.push(StudioAction::Commit(self.slots.clone()));
                                self.dirty = true;
                            }
                            peerparty_launcher_ui_kit::shared::top_bar_divider(ui);
                            let alt_bypass = self.snap && self.kbm.alt_down;
                            let snap_label = if alt_bypass {
                                t!("studio.snap_alt_off")
                            } else {
                                t!("studio.snap")
                            };
                            let snap_glyph = pad_adjust.then_some(Glyph::North);
                            let snap_focused = toolbar_focus == Some(&ToolbarItem::Snap);
                            if pill_button_warn(
                                ui,
                                snap_label,
                                self.snap && !alt_bypass,
                                alt_bypass,
                                snap_focused,
                                snap_glyph,
                                style,
                                Some(t!("studio.tip_snap")),
                            ) {
                                self.snap = !self.snap;
                                self.dirty = true;
                            }
                            let layout_changed = self.slots != self.initial;
                            if layout_changed {
                                peerparty_launcher_ui_kit::shared::top_bar_divider(ui);
                            }
                            if layout_changed
                                && pill_button_focused(
                                    ui,
                                    t!("studio.reset"),
                                    false,
                                    false,
                                    toolbar_focus == Some(&ToolbarItem::Reset),
                                    pad_browse.then_some(Glyph::RStick),
                                    style,
                                    Some(t!("studio.tip_reset")),
                                )
                            {
                                self.slots = self.initial.clone();
                                self.drag = None;
                                actions.push(StudioAction::Commit(self.slots.clone()));
                                self.dirty = true;
                            }
                            let done_glyph = if pad_browse {
                                Some(Glyph::East)
                            } else if pad_adjust {
                                Some(Glyph::Start)
                            } else {
                                None
                            };
                            if !embedded
                                && pill_button(
                                    ui,
                                    t!("studio.done"),
                                    false,
                                    true,
                                    done_glyph,
                                    style,
                                    Some(t!("studio.tip_done")),
                                )
                            {
                                if layout_changed {
                                    actions.push(StudioAction::Save(self.slots.clone()));
                                }
                                actions.push(StudioAction::Close);
                            }
                        });
                    });
                let tr = out.response.rect;
                ui.painter().set(
                    shadow_slot,
                    egui::Shadow {
                        offset: [0, 8],
                        blur: 24,
                        spread: 0,
                        color: Color32::from_black_alpha(115),
                    }
                    .as_shape(tr, 12.0),
                );
                paint_specular_top(ui.painter(), tr, 12.0, 28);
            });
        top_area.response.rect
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_pane_pills(
        &mut self,
        ui: &mut egui::Ui,
        screen: Vec2,
        canvas_size: Vec2,
        origin: Vec2,
        bar_rect: Rect,
        info: &StudioInfo,
        order: &[usize],
        shown: &[NormRect],
        pictures: &[Option<NormRect>],
        fixed_res: &[(usize, (u32, u32), (u32, u32))],
        mon_count: usize,
        style: pad::Style,
        pad_browse: bool,
        embedded: bool,
        ui_blocked: &mut Vec<Rect>,
        actions: &mut Vec<StudioAction>,
    ) {
        let to_canvas = |n: NormRect| norm_to_egui(n, canvas_size).translate(origin);
        for &i in order {
            let pr = to_canvas(shown[i]);
            let p_info = info.players.get(i);
            let pname = p_info
                .map(|p| p.name.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("");
            let muted = p_info.is_some_and(|p| p.muted);
            let starting = p_info.is_some_and(|p| p.starting);
            let gone = p_info.is_some_and(|p| p.gone);
            let color = if gone {
                TEXT2
            } else {
                PLAYER_COLORS[i % PLAYER_COLORS.len()]
            };
            let phys = self.slots[i]
                .rect
                .to_pane_rect(info.screen.0, info.screen.1);
            let (vw, vh) = self.slots[i].virtual_size_for(
                phys.width,
                phys.height,
                info.screen.0,
                info.screen.1,
            );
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
                                // Player badge dot + name + live resolution readout.
                                let title = if compact || pname.is_empty() {
                                    format!("P{}", i + 1)
                                } else {
                                    format!("P{} · {pname}", i + 1)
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
                                    let (res, res_col) = if gone {
                                        (t!("overlay.seat_gone").to_string(), TEXT2)
                                    } else if starting {
                                        (t!("studio.starting").to_string(), TEXT2)
                                    } else if let Some(&(_, (pw, ph), _)) = fixed {
                                        (format!("{pw}×{ph} → {vw}×{vh}"), WARN)
                                    } else {
                                        (format!("{vw}×{vh}"), TEXT2)
                                    };
                                    ui.label(
                                        egui::RichText::new(res)
                                            .font(theme::font(11.5))
                                            .color(res_col),
                                    );
                                    if let Some(inp) = p_info
                                        .map(|p| p.input_summary.as_str())
                                        .filter(|s| !s.is_empty())
                                    {
                                        let max_inp_w = (max_pill_w - 28.0).max(60.0);
                                        let mut job = egui::text::LayoutJob::simple_singleline(
                                            inp.to_string(),
                                            theme::strong(10.5),
                                            color,
                                        );
                                        job.wrap =
                                            egui::text::TextWrapping::truncate_at_width(max_inp_w);
                                        let gal = ui.painter().layout_job(job);
                                        let (ir, iresp) = ui.allocate_exact_size(
                                            vec2(
                                                (gal.size().x + 10.0).min(max_pill_w - 16.0),
                                                17.0,
                                            ),
                                            egui::Sense::hover(),
                                        );
                                        ui.painter().rect_filled(
                                            ir,
                                            5.0,
                                            color.gamma_multiply(0.16),
                                        );
                                        ui.painter()
                                            .with_clip_rect(ir.shrink2(vec2(3.0, 0.0)))
                                            .galley(
                                                pos2(
                                                    ir.left() + 5.0,
                                                    ir.center().y - gal.size().y / 2.0,
                                                ),
                                                gal,
                                                color,
                                            );
                                        iresp.on_hover_text(inp);
                                    }
                                }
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
                                let fit_txt = match self.slots[i].fit {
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
                                    self.slots[i].fit != PaneFit::Fit,
                                    false,
                                    show_pad.then_some(Glyph::North),
                                    style,
                                    Some(t!("studio.tip_scale")),
                                ) {
                                    self.slots[i].fit = self.slots[i].fit.next();
                                    self.selected = i;
                                    actions.push(StudioAction::Commit(self.slots.clone()));
                                    self.dirty = true;
                                }
                                let asp_val = match self.slots[i].aspect {
                                    VirtualAspect::MatchPane => {
                                        t!("studio.aspect_match").to_string()
                                    }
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
                                    self.slots[i].aspect != VirtualAspect::MatchPane,
                                    false,
                                    show_pad.then_some(Glyph::West),
                                    style,
                                    Some(t!("studio.tip_ratio")),
                                ) {
                                    self.slots[i].aspect = self.slots[i].aspect.next();
                                    self.selected = i;
                                    actions.push(StudioAction::Commit(self.slots.clone()));
                                    self.dirty = true;
                                }
                                if let Some(pic) = pictures[i]
                                    && pill_button(
                                        ui,
                                        t!("studio.trim"),
                                        false,
                                        false,
                                        None,
                                        style,
                                        Some(t!("studio.tip_trim")),
                                    )
                                {
                                    self.slots[i].rect = pic;
                                    self.slots[i].keep_picture = true;
                                    self.selected = i;
                                    actions.push(StudioAction::Commit(self.slots.clone()));
                                    self.dirty = true;
                                }
                                let rot_deg = self.slots[i].rotation_degrees();
                                let rot_lbl = format!("{rot_deg}°");
                                let rot_glyph = (show_pad && !(embedded && mon_count > 1))
                                    .then_some(Glyph::Back);
                                if pill_button_icon(
                                    ui,
                                    Icon::Refresh,
                                    &rot_lbl,
                                    rot_deg != 0,
                                    false,
                                    rot_glyph,
                                    style,
                                    Some(t!("studio.tip_rotate")),
                                ) {
                                    self.slots[i].rotate_cw();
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
                                if mon_count > 1 {
                                    let cur_m = slot_monitor(&self.slots[i], mon_count);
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
                                        info.zoomed == Some(i),
                                        false,
                                        show_pad.then_some(Glyph::Rt),
                                        style,
                                        Some(t!("studio.tip_zoom")),
                                    )
                                {
                                    actions.push(StudioAction::ToggleZoom(i));
                                    self.dirty = true;
                                }
                            });
                        });
                    let pr_card = out.response.rect;
                    let mut bg = vec![
                        egui::Shadow {
                            offset: [0, 5],
                            blur: 16,
                            spread: 0,
                            color: Color32::from_black_alpha(95),
                        }
                        .as_shape(pr_card, 9.0)
                        .into(),
                    ];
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

    #[allow(clippy::too_many_arguments)]
    fn handle_canvas_drag(
        &mut self,
        ui: &mut egui::Ui,
        canvas: Rect,
        canvas_size: Vec2,
        local_cursor: Pos2,
        info: &StudioInfo,
        dividers: &[SharedDivider],
        shown: &[NormRect],
        pictures: &[Option<NormRect>],
        active_mon: usize,
        mon_count: usize,
        snap_on: bool,
        pressed_now: bool,
        released_now: bool,
        ui_blocked: &[Rect],
        actions: &mut Vec<StudioAction>,
    ) -> Option<usize> {
        let picture = |i: usize| info.pictures.get(i).copied().flatten();
        let over_ui = ui_blocked.iter().any(|r| r.contains(self.cursor));
        let in_canvas = canvas.expand(12.0).contains(self.cursor);
        let hovered_divider = if !over_ui && in_canvas && !self.pad.using_pad && self.drag.is_none()
        {
            hit_divider(dividers, local_cursor, canvas_size)
        } else {
            None
        };
        if !self.pad.using_pad {
            let cursor_icon = match &self.drag {
                Some(DragMode::Divider { divider, .. }) => Some(match divider.axis {
                    Axis::Vertical => egui::CursorIcon::ResizeHorizontal,
                    Axis::Horizontal => egui::CursorIcon::ResizeVertical,
                }),
                Some(DragMode::Resize { edges, .. }) => Some(edges_cursor(*edges)),
                Some(DragMode::Move { .. }) => Some(egui::CursorIcon::Grabbing),
                None if !over_ui && canvas.contains(self.cursor) => {
                    if let Some(di) = hovered_divider {
                        Some(match dividers[di].axis {
                            Axis::Vertical => egui::CursorIcon::ResizeHorizontal,
                            Axis::Horizontal => egui::CursorIcon::ResizeVertical,
                        })
                    } else if let Some((_, edges)) = hit_pane_edges_on(
                        &shown_slots(&self.slots, &shown),
                        active_mon,
                        mon_count,
                        local_cursor,
                        canvas_size,
                    ) {
                        Some(edges_cursor(edges))
                    } else {
                        None
                    }
                }
                None => None,
            };
            if let Some(icon) = cursor_icon {
                ui.ctx().set_cursor_icon(icon);
            }
        }

        if pressed_now && !over_ui && in_canvas {
            if let Some(di) = hovered_divider {
                self.drag = Some(DragMode::Divider {
                    divider: dividers[di].clone(),
                    start_slots: self.slots.clone(),
                });
                self.dirty = true;
            } else if let Some((pane, edges)) = hit_pane_edges_on(
                &shown_slots(&self.slots, &shown),
                active_mon,
                mon_count,
                local_cursor,
                canvas_size,
            ) {
                self.selected = pane;
                // A pane with black bars is grabbed by its picture: dragged, it becomes
                // the picture's size, and the bars' room is free.
                let start_rect = shown[pane];
                bring_to_front(&mut self.slots, pane, mon_count);
                if edges.any() {
                    let locked = pictures[pane].is_some() || self.slots[pane].keep_picture;
                    let aspect = (locked && !self.kbm.alt_down)
                        .then(|| picture(pane))
                        .flatten()
                        .map(|(w, h)| w as f32 / h as f32);
                    self.drag = Some(DragMode::Resize {
                        pane,
                        edges,
                        start_rect,
                        anchor: local_cursor,
                        aspect,
                    });
                } else {
                    self.drag = Some(DragMode::Move {
                        pane,
                        start_rect,
                        anchor: local_cursor,
                        swap_target: None,
                        pane_rect: self.slots[pane].rect,
                    });
                }
                self.dirty = true;
            }
        }

        if self.kbm.pointer_down {
            let mut preview_changed = false;
            match self.drag.clone() {
                Some(DragMode::Divider {
                    divider,
                    start_slots,
                }) => {
                    let mut next = apply_divider_drag(
                        &start_slots,
                        &divider,
                        local_cursor,
                        canvas_size,
                        snap_on,
                    );
                    relock_divider(
                        &start_slots,
                        &mut next,
                        &divider,
                        &info.pictures,
                        info.screen,
                    );
                    if next != self.slots {
                        self.slots = next;
                        preview_changed = true;
                    }
                }
                Some(DragMode::Resize {
                    pane,
                    edges,
                    start_rect,
                    anchor,
                    aspect,
                }) if local_cursor != anchor => {
                    let mut next_rect = apply_resize_drag(
                        &self.slots,
                        pane,
                        start_rect,
                        edges,
                        local_cursor - anchor,
                        canvas_size,
                        snap_on,
                        mon_count,
                    );
                    if let Some(a) = aspect {
                        next_rect = keep_aspect(start_rect, next_rect, edges, a, info.screen);
                    }
                    if next_rect != self.slots[pane].rect {
                        self.slots[pane].rect = next_rect;
                        // Resized freely (Alt held), it's a shape of its own now.
                        self.slots[pane].keep_picture = aspect.is_some();
                        preview_changed = true;
                    }
                }
                Some(DragMode::Move {
                    pane,
                    start_rect,
                    anchor,
                    pane_rect,
                    ..
                }) if local_cursor != anchor => {
                    let next_rect = apply_move_drag(
                        &self.slots,
                        pane,
                        start_rect,
                        local_cursor - anchor,
                        canvas_size,
                        snap_on,
                        mon_count,
                    );
                    self.slots[pane].keep_picture |= start_rect != pane_rect;
                    let swap_target = find_swap_target(
                        &self.slots,
                        pane,
                        start_rect,
                        local_cursor,
                        canvas_size,
                        mon_count,
                    );
                    if let Some(DragMode::Move {
                        swap_target: st, ..
                    }) = self.drag.as_mut()
                    {
                        *st = swap_target;
                    }
                    if next_rect != self.slots[pane].rect {
                        self.slots[pane].rect = next_rect;
                        preview_changed = true;
                    }
                }
                _ => {}
            }
            if preview_changed {
                actions.push(StudioAction::Preview(self.slots.clone()));
                self.dirty = true;
            }
        }

        if released_now && let Some(drag) = self.drag.take() {
            match drag {
                DragMode::Move {
                    pane,
                    pane_rect,
                    swap_target: Some(other),
                    ..
                } if other != pane => {
                    // Restore dragged pane's pre-drag rect, then swap slots (rect & z) cleanly!
                    self.slots[pane].rect = pane_rect;
                    swap_slot_rects(&mut self.slots, pane, other);
                    actions.push(StudioAction::Commit(self.slots.clone()));
                }
                _ => {
                    actions.push(StudioAction::Commit(self.slots.clone()));
                }
            }
            self.dirty = true;
        }
        hovered_divider
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_canvas_overlay(
        &self,
        ui: &mut egui::Ui,
        screen: Vec2,
        canvas: Rect,
        canvas_size: Vec2,
        origin: Vec2,
        info: &StudioInfo,
        order: &[usize],
        shown: &[NormRect],
        pictures: &[Option<NormRect>],
        dividers: &[SharedDivider],
        hovered_divider: Option<usize>,
        active_mon: usize,
        mon_count: usize,
        snap_on: bool,
        style: pad::Style,
        pad_adjust: bool,
    ) {
        let to_canvas = |n: NormRect| norm_to_egui(n, canvas_size).translate(origin);
        let p = ui.painter();
        let swap_target = match &self.drag {
            Some(DragMode::Move {
                pane,
                swap_target: Some(target),
                ..
            }) => Some((*pane, *target)),
            _ => None,
        };

        for &i in order {
            let pr = to_canvas(shown[i]);
            let color = PLAYER_COLORS[i % PLAYER_COLORS.len()];
            let is_sel = i == self.selected;
            let is_swap = swap_target.is_some_and(|(_, t)| t == i);
            if pictures[i].is_some() {
                paint_bars(p, to_canvas(self.slots[i].rect), pr, color);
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
                let msg = t!("studio.swap_hint", a = src + 1, b = dst + 1);
                let gal = p.layout_no_wrap(msg, theme::strong(14.0), TEXT);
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

        // Magnetic snap alignment guides during active drag (when snap is engaged).
        if snap_on {
            paint_snap_guides(p, &self.slots, &self.drag, canvas, active_mon, mon_count);
        }

        // Controller Adjust Mode card centered on the selected pane.
        if pad_adjust && self.selected < self.slots.len() {
            let i = self.selected;
            let pr = to_canvas(self.slots[i].rect);
            let phys = self.slots[i]
                .rect
                .to_pane_rect(info.screen.0, info.screen.1);
            let (vw, vh) = self.slots[i].virtual_size_for(
                phys.width,
                phys.height,
                info.screen.0,
                info.screen.1,
            );
            let pw =
                (f32::from(self.slots[i].rect.w) / f32::from(NORM_SCALE) * 100.0).round() as u32;
            let ph =
                (f32::from(self.slots[i].rect.h) / f32::from(NORM_SCALE) * 100.0).round() as u32;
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

        // Shared divider bars + centered grip capsule + live percentage split readout.
        let active_div = match &self.drag {
            Some(DragMode::Divider { divider, .. }) => Some(divider.clone()),
            _ => hovered_divider.and_then(|di| dividers.get(di).cloned()),
        };
        for (di, d) in dividers.iter().enumerate() {
            let is_hot = hovered_divider == Some(di)
                || matches!(&self.drag, Some(DragMode::Divider { divider, .. }) if divider.axis == d.axis && divider.neg == d.neg && divider.pos_panes == d.pos_panes);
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
        if let Some(d) = active_div
            && matches!(self.drag, Some(DragMode::Divider { .. }))
        {
            let pos = d
                .neg
                .first()
                .map(|&i| match d.axis {
                    Axis::Vertical => self.slots[i].rect.right(),
                    Axis::Horizontal => self.slots[i].rect.bottom(),
                })
                .unwrap_or(d.pos);
            let pct_a = (f32::from(pos) / f32::from(NORM_SCALE) * 100.0).round() as u32;
            let pct_b = 100u32.saturating_sub(pct_a);
            let txt = if self.kbm.alt_down && self.snap {
                format!("{pct_a}%  |  {pct_b}%  ·  {}", t!("studio.free_tag"))
            } else {
                format!("{pct_a}%  |  {pct_b}%")
            };
            let gal = p.layout_no_wrap(txt, theme::strong(12.5), TEXT);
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
            let accent = if self.kbm.alt_down && self.snap {
                WARN
            } else {
                ACCENT_HI
            };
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

    fn draw_bottom_hints_and_notice(
        &self,
        ui: &mut egui::Ui,
        screen: Vec2,
        mon_count: usize,
        style: pad::Style,
        embedded: bool,
        fixed_res: &[(usize, (u32, u32), (u32, u32))],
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
                                        peerparty_launcher_ui_kit::shared::top_bar_divider_h(
                                            ui, 14.0,
                                        );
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
            peerparty_launcher_ui_kit::shared::BOTTOM_BAR_H + 10.0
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

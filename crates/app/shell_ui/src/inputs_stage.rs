use std::time::Instant;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};

use super::inputs_stage_chips::{
    PaneChip, StageDrawCtx, StagePointer, assign_toast_msg, collect_pane_chips,
    compute_chip_layout, effective_profiles,
};
use super::{
    DragPhase, INPUT_DRAG_THRESHOLD, INPUT_DROP_RIPPLE_SECS, INPUT_SNAP_BACK_SECS, InputDrag,
    ShellAction, ShellSessionView, ShellUi, SnapBack, map_slot_to_stage,
};
use peerparty_input::stage::StageDevice;
use peerparty_layout::{StudioInfo, slot_monitor};
use peerparty_rt::launch_types::{InstanceInputMode, InstanceInputs};
use peerparty_rt::t;
use peerparty_ui_kit::input_stage::{draw_dashed_pill, owner_of_device};
use peerparty_ui_kit::theme::{self, ACCENT_HI, CARD_HI, GOOD, TEXT, TEXT2, TEXT3, WARN};

struct PaneLayout {
    index: usize,
    card: Rect,
    col: Color32,
    header_y: f32,
    pad_in: f32,
    is_target: bool,
    watch_on: bool,
    is_auto: bool,
}

pub(super) struct InputsStageArgs<'a> {
    pub stage_rect: Rect,
    pub ease: f32,
    pub studio_info: &'a StudioInfo,
    pub view: &'a ShellSessionView,
    pub cursor: Pos2,
    pub pointer_down: bool,
    pub pressed_now: bool,
    pub released_now: bool,
    pub clicked_mon_pill: bool,
}

impl ShellUi {
    pub(super) fn draw_inputs_stage_overlay(
        &mut self,
        ctx: &egui::Context,
        args: InputsStageArgs<'_>,
        actions: &mut Vec<ShellAction>,
    ) {
        let InputsStageArgs {
            stage_rect,
            ease,
            studio_info,
            view,
            cursor,
            pointer_down,
            pressed_now,
            released_now,
            clicked_mon_pill,
        } = args;
        let now = Instant::now();
        let dt_s = now
            .saturating_duration_since(self.inputs_tab.last_tick)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.inputs_tab.last_tick = now;

        let count = view
            .session
            .total_players
            .max(view.session.player_count)
            .max(self.studio.slots.len())
            .max(1);
        let profiles = effective_profiles(view, count);

        // 1. Collect active-monitor pane rects.
        self.collect_active_monitor_panes(stage_rect, studio_info, view, count);

        let pointer = StagePointer {
            cursor,
            pointer_down,
            pressed_now,
            released_now,
            pointer_free: self.pointer.visible
                && !clicked_mon_pill
                && !egui::Popup::is_any_open(ctx)
                && !ctx.is_pointer_over_egui(),
        };

        // 2. Step active drag-and-drop state machine (pickup threshold, spring-lerp, release).
        self.step_input_drag(ctx, &profiles, &pointer, dt_s, now, actions);

        // Prune expired ripples and snap-backs.
        self.inputs_tab
            .drop_ripples
            .retain(|r| r.started_at.elapsed().as_secs_f32() < INPUT_DROP_RIPPLE_SECS);
        self.inputs_tab
            .snap_backs
            .retain(|s| s.started_at.elapsed().as_secs_f32() < INPUT_SNAP_BACK_SECS);

        let has_active_drag = self
            .inputs_tab
            .input_drag
            .as_ref()
            .is_some_and(InputDrag::is_active);
        let drag_dev: Option<StageDevice> = self
            .inputs_tab
            .input_drag
            .as_ref()
            .filter(|d| d.is_active())
            .map(|d| d.device.clone())
            .or_else(|| self.inputs_tab.selected_device.clone());
        let is_targeting = has_active_drag
            || self.inputs_tab.pad_target_pane.is_some()
            || self.inputs_tab.selected_device.is_some();
        let hovered_drag_pane = if has_active_drag {
            self.inputs_tab
                .pane_rects
                .iter()
                .find(|(_, r)| r.contains(pointer.cursor))
                .map(|(i, _)| *i)
        } else {
            None
        };
        let hovered_select_pane = if !has_active_drag
            && self.inputs_tab.selected_device.is_some()
            && pointer.pointer_free
        {
            self.inputs_tab
                .pane_rects
                .iter()
                .find(|(_, r)| r.contains(pointer.cursor))
                .map(|(i, _)| *i)
        } else {
            None
        };

        let pane_layer =
            egui::LayerId::new(egui::Order::Middle, egui::Id::unique("shell-inputs-stage"));
        let p = ctx.layer_painter(pane_layer);
        let pulse_wave = ((ctx.input(|i| i.time) * 5.0).sin() as f32 * 0.5 + 0.5).clamp(0.0, 1.0);
        let stage = StageDrawCtx {
            stage_rect,
            ease,
            pulse_wave,
            view,
            profiles: &profiles,
            pointer,
            has_active_drag,
            is_targeting,
            hovered_drag_pane,
            hovered_select_pane,
            drag_dev,
        };
        let panes_snapshot = std::mem::take(&mut self.inputs_tab.pane_rects);

        // 3. Draw each dimmed live view pane as an interactive drop target & device overlay.
        for &(i, mapped) in &panes_snapshot {
            self.draw_stage_pane(ctx, &p, &stage, i, mapped, actions);
        }
        self.inputs_tab.pane_rects = panes_snapshot;

        // 4. Foreground FX layer: expanding drop ripples, snap-back ghosts, and active drag ghost card.
        self.paint_stage_fx(ctx, &stage);
    }

    fn collect_active_monitor_panes(
        &mut self,
        stage_rect: Rect,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        count: usize,
    ) {
        let mon_count = view.chrome.monitor_count.max(1);
        let active_mon = self.studio.active_monitor.min(mon_count - 1);
        self.inputs_tab.pane_rects.clear();
        for (i, slot) in self.studio.slots.iter().enumerate() {
            if i >= count {
                break;
            }
            if slot_monitor(slot, mon_count) != active_mon {
                continue;
            }
            if let Some(z) = studio_info.zoomed
                && z != i
            {
                continue;
            }
            let mapped = if studio_info.zoomed == Some(i) {
                stage_rect
            } else {
                map_slot_to_stage(slot, stage_rect)
            };
            if mapped.width() >= 28.0 && mapped.height() >= 20.0 {
                self.inputs_tab.pane_rects.push((i, mapped));
            }
        }
    }

    fn step_input_drag(
        &mut self,
        ctx: &egui::Context,
        profiles: &[InstanceInputs],
        pointer: &StagePointer,
        dt_s: f32,
        now: Instant,
        actions: &mut Vec<ShellAction>,
    ) {
        let Some(drag) = self.inputs_tab.input_drag.as_mut() else {
            return;
        };
        if pointer.pointer_down {
            if !drag.is_active() && pointer.cursor.distance(drag.start_pos) > INPUT_DRAG_THRESHOLD {
                drag.phase = DragPhase::Active { picked_at: now };
                drag.ghost_pos = drag.origin;
                self.inputs_tab.selected_device = None;
                self.inputs_tab.pad_target_pane = None;
            }
            if drag.is_active() {
                if self.feedback.animations {
                    let alpha = 1.0 - (-dt_s * 24.0).exp();
                    drag.ghost_pos = pos2(
                        drag.ghost_pos.x + (pointer.cursor.x - drag.ghost_pos.x) * alpha,
                        drag.ghost_pos.y + (pointer.cursor.y - drag.ghost_pos.y) * alpha,
                    );
                } else {
                    drag.ghost_pos = pointer.cursor;
                }
                ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                self.cache.dirty = true;
            }
        }
        if pointer.released_now || !pointer.pointer_down {
            let Some(finished) = self.inputs_tab.input_drag.take() else {
                return;
            };
            if finished.is_active() {
                let hit = self
                    .inputs_tab
                    .pane_rects
                    .iter()
                    .find(|(_, r)| r.contains(pointer.cursor))
                    .copied();
                let (_, label) = finished.device.name_entry();
                if let Some((target, rect)) = hit {
                    if finished.from_pane != Some(target) {
                        let moved = finished.from_pane.is_some()
                            || owner_of_device(profiles, &finished.device)
                                .is_some_and(|(o, _)| o != target);
                        actions.push(ShellAction::AssignInputDevice {
                            target,
                            device: finished.device,
                        });
                        let clamped = pos2(
                            pointer.cursor.x.clamp(rect.left(), rect.right()),
                            pointer.cursor.y.clamp(rect.top(), rect.bottom()),
                        );
                        self.spawn_drop_ripple(target, Some(clamped));
                        let msg = assign_toast_msg(&label, target, moved);
                        self.show_toast(msg, crate::input_widgets::player_color(target));
                    }
                } else if let Some(src) = finished.from_pane {
                    // Dragging a pinned chip off its pane into empty space unassigns it.
                    actions.push(ShellAction::UnassignInputDevice {
                        target: src,
                        device: finished.device,
                    });
                    self.show_toast(
                        t!("shell.inputs_toast_unassigned", dev = label, n = src + 1),
                        ACCENT_HI,
                    );
                } else if self.feedback.animations {
                    // Sidebar drag missed all panes -> smooth snap-back to origin.
                    self.inputs_tab.snap_backs.push(SnapBack {
                        device: finished.device,
                        from: finished.ghost_pos,
                        to: finished.origin,
                        started_at: now,
                    });
                }
                self.cache.dirty = true;
            }
        }
    }

    fn draw_stage_pane(
        &mut self,
        ctx: &egui::Context,
        p: &egui::Painter,
        stage: &StageDrawCtx<'_>,
        i: usize,
        mapped: Rect,
        actions: &mut Vec<ShellAction>,
    ) {
        let card = mapped.shrink(4.0);
        if card.width() < 24.0 || card.height() < 20.0 {
            return;
        }
        let col = crate::input_widgets::player_color(i);
        let default_prof;
        let prof = match stage.profiles.get(i) {
            Some(p) => p,
            None => {
                default_prof = InstanceInputs::auto();
                &default_prof
            }
        };
        let is_target_pane = stage.hovered_drag_pane == Some(i)
            || self.inputs_tab.pad_target_pane == Some(i)
            || stage.hovered_select_pane == Some(i);
        let ripple_boost = self
            .inputs_tab
            .drop_ripples
            .iter()
            .filter(|r| r.pane == i)
            .map(|r| {
                (1.0 - (r.started_at.elapsed().as_secs_f32() / INPUT_DROP_RIPPLE_SECS)
                    .clamp(0.0, 1.0))
                .powi(2)
            })
            .fold(0.0f32, f32::max);

        // Dark glass scrim: ~112 on hovered target, ~180 on non-hovered during drag/target, ~150 normally.
        let base_alpha = if is_target_pane {
            112.0
        } else if stage.is_targeting {
            180.0
        } else {
            150.0
        };
        let scrim =
            Color32::from_rgba_unmultiplied(12, 16, 24, (base_alpha * stage.ease).round() as u8);
        p.rect_filled(card, 10.0, scrim);

        // Animated pulsing halo when targeted or right after drop.
        if is_target_pane {
            let halo_a = (0.28 + 0.16 * stage.pulse_wave) * stage.ease;
            peerparty_ui_kit::fx::glow(p, card, 10.0, col.gamma_multiply(halo_a), 14.0);
        } else if ripple_boost > 0.02 {
            peerparty_ui_kit::fx::glow(
                p,
                card,
                10.0,
                col.gamma_multiply(0.36 * ripple_boost * stage.ease),
                14.0,
            );
        }
        let border_w = if is_target_pane {
            2.4
        } else if ripple_boost > 0.05 {
            2.0
        } else {
            1.4
        };
        let border_col = if is_target_pane {
            col.gamma_multiply(stage.ease)
        } else {
            col.gamma_multiply((0.58 + 0.35 * ripple_boost) * stage.ease)
        };
        p.rect_stroke(
            card,
            10.0,
            Stroke::new(border_w, border_col),
            StrokeKind::Inside,
        );

        let clip = p.with_clip_rect(card);
        let pad_in = 10.0;
        // Offset the top-left pane header below the multi-monitor M1/M2 pills when present.
        let mon_pills_right =
            stage.stage_rect.left() + stage.view.chrome.monitor_count as f32 * 38.0 + 16.0;
        let mon_header_offset = if stage.view.chrome.monitor_count > 1
            && card.top() < stage.stage_rect.top() + 34.0
            && card.left() < mon_pills_right
        {
            28.0
        } else {
            0.0
        };
        let pane = PaneLayout {
            index: i,
            card,
            col,
            header_y: card.top() + pad_in + mon_header_offset,
            pad_in,
            is_target: is_target_pane,
            watch_on: prof.mode == InstanceInputMode::WatchOnly,
            is_auto: prof.is_auto(),
        };

        let mut interactive_hit = self.draw_pane_header(ctx, &clip, stage, &pane, prof, actions);
        let chips = collect_pane_chips(stage.view, i, prof, col);
        interactive_hit |= self.draw_pane_chips(ctx, &clip, stage, &pane, &chips, actions);

        // --- Bottom floating target callout ("+ Assign to P{n}" / "⇄ Move to P{n}") ---
        if is_target_pane && let Some(ref dev) = stage.drag_dev {
            let is_move = owner_of_device(stage.profiles, dev).is_some_and(|(o, _)| o != i);
            let callout = if is_move {
                t!("shell.inputs_move_to", n = i + 1)
            } else {
                t!("shell.inputs_assign_to", n = i + 1)
            };
            let cgal = cached_no_wrap_galley(
                &clip,
                egui::Id::unique(("stage-pane-callout", i, is_move)),
                &callout,
                theme::strong(12.0),
            );
            let cr = Rect::from_center_size(
                pos2(card.center().x, card.bottom() - 22.0),
                cgal.size() + vec2(22.0, 12.0),
            );
            peerparty_ui_kit::fx::shadow(&clip, cr, 8.0, 16, 4, (110.0 * stage.ease) as u8);
            clip.rect_filled(cr, 8.0, col);
            clip.galley(cr.center() - cgal.size() * 0.5, cgal, Color32::WHITE);
        }

        // Click-to-assign on pane body when a device is selected.
        if stage.pointer.pressed_now
            && !interactive_hit
            && !stage.has_active_drag
            && card.contains(stage.pointer.cursor)
            && stage.pointer.pointer_free
            && let Some(dev) = self.inputs_tab.selected_device.take()
        {
            let (_, label) = dev.name_entry();
            let moved = owner_of_device(stage.profiles, &dev).is_some_and(|(o, _)| o != i);
            actions.push(ShellAction::AssignInputDevice {
                target: i,
                device: dev,
            });
            self.spawn_drop_ripple(i, Some(stage.pointer.cursor));
            let msg = assign_toast_msg(&label, i, moved);
            self.show_toast(msg, col);
            self.inputs_tab.pad_target_pane = None;
            self.cache.dirty = true;
        }
    }

    fn draw_pane_header(
        &mut self,
        ctx: &egui::Context,
        clip: &egui::Painter,
        stage: &StageDrawCtx<'_>,
        pane: &PaneLayout,
        prof: &InstanceInputs,
        actions: &mut Vec<ShellAction>,
    ) -> bool {
        // --- Pane Header: P{n} pill + player name + status pill + right-aligned Auto / Watch mini-pills ---
        let i = pane.index;
        let card = pane.card;
        let header_y = pane.header_y;
        let watch_on = pane.watch_on;
        let show_reset = !pane.is_auto;
        let mut right_x = card.right() - pane.pad_in;
        let mut interactive_hit = false;

        // Watch toggle mini-pill.
        let w_lbl = t!("shell.inputs_watch_short");
        let w_col = if watch_on { WARN } else { TEXT2 };
        let w_gal = cached_no_wrap_galley(
            clip,
            egui::Id::unique("stage-pane-watch-pill"),
            w_lbl,
            theme::strong(10.5),
        );
        let w_rect = Rect::from_min_size(
            pos2(right_x - w_gal.size().x - 12.0, header_y),
            vec2(w_gal.size().x + 12.0, 20.0),
        );
        let w_hov = !stage.has_active_drag
            && w_rect.contains(stage.pointer.cursor)
            && stage.pointer.pointer_free;
        if w_hov {
            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        clip.rect_filled(
            w_rect,
            5.0,
            if watch_on {
                WARN.gamma_multiply(0.24)
            } else if w_hov {
                CARD_HI
            } else {
                Color32::from_white_alpha(14)
            },
        );
        if watch_on {
            clip.rect_stroke(
                w_rect,
                5.0,
                Stroke::new(1.0, WARN.gamma_multiply(0.65)),
                StrokeKind::Inside,
            );
        }
        clip.galley(w_rect.center() - w_gal.size() * 0.5, w_gal, w_col);
        if stage.pointer.pressed_now && w_hov {
            interactive_hit = true;
            let mut next_prof = prof.clone();
            next_prof.mode = if watch_on {
                InstanceInputMode::Custom
            } else {
                InstanceInputMode::WatchOnly
            };
            actions.push(ShellAction::SetLiveProfile {
                target: i,
                profile: next_prof,
            });
            if !watch_on {
                self.show_toast(t!("shell.inputs_toast_watch", n = i + 1), WARN);
            }
        }
        right_x = w_rect.left() - 5.0;

        // Reset to Auto mini-pill (shown when customized).
        if show_reset {
            let a_lbl = t!("input_stage.preset_auto");
            let a_gal = cached_no_wrap_galley(
                clip,
                egui::Id::unique("stage-pane-auto-pill"),
                a_lbl,
                theme::strong(10.5),
            );
            let a_rect = Rect::from_min_size(
                pos2(right_x - a_gal.size().x - 12.0, header_y),
                vec2(a_gal.size().x + 12.0, 20.0),
            );
            let a_hov = !stage.has_active_drag
                && a_rect.contains(stage.pointer.cursor)
                && stage.pointer.pointer_free;
            if a_hov {
                ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
            }
            clip.rect_filled(
                a_rect,
                5.0,
                if a_hov {
                    CARD_HI
                } else {
                    Color32::from_white_alpha(14)
                },
            );
            clip.galley(
                a_rect.center() - a_gal.size() * 0.5,
                a_gal,
                if a_hov { TEXT } else { TEXT2 },
            );
            if stage.pointer.pressed_now && a_hov {
                interactive_hit = true;
                actions.push(ShellAction::SetLiveProfile {
                    target: i,
                    profile: InstanceInputs::auto(),
                });
                self.show_toast(t!("shell.inputs_toast_reset", n = i + 1), ACCENT_HI);
            }
            right_x = a_rect.left() - 6.0;
        }

        // Left side of header: P{n} pill + player name + status pill.
        const PLAYER_TAGS: [&str; 8] = ["P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8"];
        let pname: std::borrow::Cow<'_, str> = stage.view.session.players.get(i).map_or_else(
            || std::borrow::Cow::Owned(t!("game.input_player", n = i + 1)),
            |pl| std::borrow::Cow::Borrowed(pl.name.as_str()),
        );
        let p_tag: std::borrow::Cow<'static, str> = PLAYER_TAGS.get(i).copied().map_or_else(
            || std::borrow::Cow::Owned(format!("P{}", i + 1)),
            std::borrow::Cow::Borrowed,
        );
        let p_gal = cached_no_wrap_galley(
            clip,
            egui::Id::unique(("stage-pane-ptag", i)),
            &p_tag,
            theme::strong(11.5),
        );
        let p_rect = Rect::from_min_size(
            pos2(card.left() + pane.pad_in, header_y),
            vec2(p_gal.size().x + 12.0, 20.0),
        );
        clip.rect_filled(p_rect, 6.0, pane.col);
        clip.galley(p_rect.center() - p_gal.size() * 0.5, p_gal, Color32::WHITE);

        let mut hx = p_rect.right() + 7.0;
        let name_id = egui::Id::unique(("stage-pane-name", i));
        if watch_on || pane.is_auto {
            let (st_txt, st_col) = if watch_on {
                (t!("input_stage.watch_only"), WARN)
            } else {
                (t!("input_stage.preset_auto"), ACCENT_HI)
            };
            let st_gal = cached_no_wrap_galley(
                clip,
                egui::Id::unique(("stage-pane-status", i, watch_on)),
                st_txt,
                theme::strong(10.0),
            );
            let st_w = st_gal.size().x + 10.0;
            if right_x - hx > st_w + 46.0 {
                let name_max = (right_x - hx - st_w - 8.0).max(20.0);
                let ng =
                    cached_truncated_galley(clip, name_id, &pname, theme::strong(12.5), name_max);
                let nw = ng.size().x.min(name_max);
                clip.galley(pos2(hx, header_y + (20.0 - ng.size().y) * 0.5), ng, TEXT);
                hx += nw + 6.0;
                let st_r = Rect::from_min_size(pos2(hx, header_y + 1.5), vec2(st_w, 17.0));
                clip.rect_filled(st_r, 5.0, st_col.gamma_multiply(0.18));
                clip.galley(st_r.center() - st_gal.size() * 0.5, st_gal, st_col);
            }
        } else if right_x > hx + 20.0 {
            let ng =
                cached_truncated_galley(clip, name_id, &pname, theme::strong(12.5), right_x - hx);
            clip.galley(pos2(hx, header_y + (20.0 - ng.size().y) * 0.5), ng, TEXT);
        }

        interactive_hit
    }

    fn draw_pane_chips(
        &mut self,
        ctx: &egui::Context,
        clip: &egui::Painter,
        stage: &StageDrawCtx<'_>,
        pane: &PaneLayout,
        chips: &[PaneChip],
        actions: &mut Vec<ShellAction>,
    ) -> bool {
        let card = pane.card;
        let chips_top = pane.header_y + 28.0;
        let chips_bottom = card.bottom() - if pane.is_target { 44.0 } else { 14.0 };
        let avail_w = (card.width() - pane.pad_in * 2.0).max(40.0);
        let avail_h = (chips_bottom - chips_top).max(28.0);
        let mut interactive_hit = false;

        if pane.watch_on {
            let w_gal = cached_no_wrap_galley(
                clip,
                egui::Id::unique("stage-pane-watch-center"),
                t!("input_stage.watch_only"),
                theme::font(13.0),
            );
            clip.galley(
                pos2(
                    card.center().x - w_gal.size().x * 0.5,
                    ((chips_top + chips_bottom) * 0.5 - w_gal.size().y * 0.5).max(chips_top + 4.0),
                ),
                w_gal,
                TEXT3,
            );
            return false;
        }
        if chips.is_empty() {
            let drop_scale = ((avail_w.min(avail_h * 1.6) - 180.0) / 360.0).clamp(0.0, 1.0);
            let drop_h = 30.0 + 10.0 * drop_scale;
            let drop_w = avail_w.min(190.0 + 60.0 * drop_scale);
            let drop_r = Rect::from_center_size(
                pos2(
                    card.center().x,
                    ((chips_top + chips_bottom) * 0.5).max(chips_top + drop_h * 0.5),
                ),
                vec2(drop_w, drop_h),
            );
            draw_dashed_pill(
                clip,
                drop_r,
                9.0,
                if pane.is_target {
                    pane.col
                } else {
                    TEXT3.gamma_multiply(0.65)
                },
            );
            clip.text(
                drop_r.center(),
                Align2::CENTER_CENTER,
                t!("shell.inputs_drop_here"),
                theme::strong(12.0 + 2.5 * drop_scale),
                if pane.is_target { TEXT } else { TEXT2 },
            );
            return false;
        }

        // Dynamically scale chip typography, icon, and padding to the live pane size.
        let layout = compute_chip_layout(clip, pane.index, chips, avail_w, avail_h, pane.is_auto);
        let (chip_font, chip_icon, chip_h, chip_pad_x, chip_gap) = (
            layout.chip_font,
            layout.chip_icon,
            layout.chip_h,
            layout.chip_pad_x,
            layout.chip_gap,
        );
        let measured = &layout.measured;
        let rows = &layout.rows;
        let auto_hint_h = if pane.is_auto { 20.0 } else { 0.0 };
        let rows_h = |n: usize, ch: f32, gap: f32| -> f32 {
            n as f32 * ch + (n.saturating_sub(1)) as f32 * gap
        };

        let total_block_h = rows_h(rows.len(), chip_h, chip_gap) + auto_hint_h;
        let mut cy = (chips_top + (avail_h - total_block_h).max(0.0) * 0.5).max(chips_top);
        let chip_radius = (chip_h * 0.26).clamp(7.0, 11.0);
        let dot_r = (chip_icon * 0.21).clamp(2.6, 4.0);
        let x_btn_w = (chip_icon * 1.15).clamp(17.0, 24.0);

        for row in rows {
            if cy + chip_h > chips_bottom + 2.0 {
                break;
            }
            let row_w: f32 = row.iter().map(|(_, w)| *w).sum::<f32>()
                + (row.len().saturating_sub(1)) as f32 * chip_gap;
            let mut cx = (card.center().x - row_w * 0.5).max(card.left() + pane.pad_in);
            for &(idx, cw) in row {
                let (Some(chip), Some(&(_, extra_w, ref cached_gal))) =
                    (chips.get(idx), measured.get(idx))
                else {
                    continue;
                };
                let removable = chip.pinned_dev.is_some();
                let text_max = (cw - extra_w).max(24.0);
                let cgal = if let Some(gal) = cached_gal {
                    std::sync::Arc::clone(gal)
                } else {
                    cached_truncated_galley(
                        clip,
                        egui::Id::unique(("stage-chip-trunc", pane.index, idx)),
                        &chip.label,
                        theme::strong(chip_font),
                        text_max,
                    )
                };
                let cr = Rect::from_min_size(pos2(cx, cy), vec2(cw, chip_h));
                let x_rect = removable.then(|| {
                    Rect::from_min_size(
                        pos2(cr.right() - x_btn_w - 4.0, cr.top() + 3.0),
                        vec2(x_btn_w, (chip_h - 6.0).max(16.0)),
                    )
                });
                let x_hov = x_rect.is_some_and(|xr| {
                    !stage.has_active_drag
                        && xr.contains(stage.pointer.cursor)
                        && stage.pointer.pointer_free
                });
                let chip_hov = removable
                    && !x_hov
                    && !stage.has_active_drag
                    && cr.contains(stage.pointer.cursor)
                    && stage.pointer.pointer_free;
                if x_hov {
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                } else if chip_hov {
                    ctx.set_cursor_icon(egui::CursorIcon::Grab);
                }
                let fill =
                    Color32::from_rgba_unmultiplied(24, 30, 44, (232.0 * stage.ease).round() as u8);
                let stroke = if chip.active {
                    GOOD.gamma_multiply(0.90)
                } else if chip_hov {
                    pane.col
                } else if removable {
                    chip.accent.gamma_multiply(0.62)
                } else {
                    theme::line_strong()
                };
                clip.rect_filled(cr, chip_radius, fill);
                clip.rect_stroke(
                    cr,
                    chip_radius,
                    Stroke::new(1.15, stroke),
                    StrokeKind::Inside,
                );

                let mut tx = cr.left() + chip_pad_x + chip_icon * 0.5;
                chip.icon.paint(
                    clip,
                    pos2(tx, cr.center().y),
                    chip_icon,
                    if chip.active { GOOD } else { chip.accent },
                );
                tx += chip_icon * 0.5 + 8.0;
                if chip.active {
                    peerparty_ui_kit::fx::dot(clip, pos2(tx + dot_r, cr.center().y), dot_r, GOOD);
                    tx += chip_icon * 0.65;
                }
                clip.galley(pos2(tx, cr.center().y - cgal.size().y * 0.5), cgal, TEXT);

                if let Some(xr) = x_rect {
                    if x_hov {
                        clip.rect_filled(xr, 5.0, Color32::from_white_alpha(26));
                    }
                    clip.text(
                        xr.center(),
                        Align2::CENTER_CENTER,
                        "×",
                        theme::strong((chip_font * 0.95).clamp(11.5, 16.0)),
                        if x_hov { TEXT } else { TEXT3 },
                    );
                    if stage.pointer.pressed_now && x_hov {
                        interactive_hit = true;
                        if let Some(ref pdev) = chip.pinned_dev {
                            let (_, dlabel) = pdev.name_entry();
                            actions.push(ShellAction::UnassignInputDevice {
                                target: pane.index,
                                device: pdev.clone(),
                            });
                            self.show_toast(
                                t!(
                                    "shell.inputs_toast_unassigned",
                                    dev = dlabel,
                                    n = pane.index + 1
                                ),
                                ACCENT_HI,
                            );
                        }
                    }
                }
                if stage.pointer.pressed_now && chip_hov && self.inputs_tab.input_drag.is_none() {
                    interactive_hit = true;
                    if let Some(ref pdev) = chip.pinned_dev {
                        self.inputs_tab.input_drag = Some(InputDrag {
                            device: pdev.clone(),
                            from_pane: Some(pane.index),
                            origin: cr.center(),
                            start_pos: stage.pointer.cursor,
                            ghost_pos: cr.center(),
                            phase: DragPhase::Pending,
                        });
                        self.cache.dirty = true;
                    }
                }

                cx += cw + chip_gap;
            }
            cy += chip_h + chip_gap;
        }
        if pane.is_auto && cy + 16.0 <= chips_bottom {
            let tag = t!("shell.inputs_auto_pin");
            let tgal = cached_no_wrap_galley(
                clip,
                egui::Id::unique("stage-pane-auto-pin"),
                tag,
                theme::font((chip_font * 0.78).clamp(10.5, 13.0)),
            );
            clip.galley(
                pos2(card.center().x - tgal.size().x * 0.5, cy + 2.0),
                tgal,
                TEXT3,
            );
        }
        interactive_hit
    }
}

struct CachedTextGalley {
    ppp_bits: u32,
    lang: &'static str,
    text: String,
    font_size_bits: u32,
    max_width_bits: u32,
    galley: std::sync::Arc<egui::Galley>,
}

pub(super) fn cached_no_wrap_galley(
    p: &egui::Painter,
    id: egui::Id,
    text: &str,
    font: egui::FontId,
) -> std::sync::Arc<egui::Galley> {
    let ppp_bits = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_size_bits = font.size.to_bits();
    let max_width_bits = f32::INFINITY.to_bits();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<std::sync::Arc<CachedTextGalley>>(id)
            .filter(|c| {
                c.ppp_bits == ppp_bits
                    && c.lang == lang
                    && c.font_size_bits == font_size_bits
                    && c.max_width_bits == max_width_bits
                    && c.text == text
            })
            .map(|c| std::sync::Arc::clone(&c.galley))
    }) {
        return hit;
    }
    let galley = p.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER);
    let entry = std::sync::Arc::new(CachedTextGalley {
        ppp_bits,
        lang,
        text: text.to_owned(),
        font_size_bits,
        max_width_bits,
        galley: std::sync::Arc::clone(&galley),
    });
    p.ctx().data_mut(|d| d.insert_temp(id, entry));
    galley
}

pub(super) fn cached_truncated_galley(
    p: &egui::Painter,
    id: egui::Id,
    text: &str,
    font: egui::FontId,
    max_width: f32,
) -> std::sync::Arc<egui::Galley> {
    let ppp_bits = p.ctx().pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_size_bits = font.size.to_bits();
    let max_width_bits = max_width.to_bits();
    if let Some(hit) = p.ctx().data(|d| {
        d.get_temp::<std::sync::Arc<CachedTextGalley>>(id)
            .filter(|c| {
                c.ppp_bits == ppp_bits
                    && c.lang == lang
                    && c.font_size_bits == font_size_bits
                    && c.max_width_bits == max_width_bits
                    && c.text == text
            })
            .map(|c| std::sync::Arc::clone(&c.galley))
    }) {
        return hit;
    }
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.to_owned(), font, Color32::PLACEHOLDER);
    job.wrap = egui::text::TextWrapping::truncate_at_width(max_width);
    let galley = p.layout_job(job);
    let entry = std::sync::Arc::new(CachedTextGalley {
        ppp_bits,
        lang,
        text: text.to_owned(),
        font_size_bits,
        max_width_bits,
        galley: std::sync::Arc::clone(&galley),
    });
    p.ctx().data_mut(|d| d.insert_temp(id, entry));
    galley
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_galley_cache_invalidates_on_font_size_change() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test-text-galley-font-sz");
        let mut g1 = None;
        let mut g2 = None;
        let mut g3 = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            g1 = Some(cached_no_wrap_galley(p, id, "Chip", theme::strong(12.0)));
            g2 = Some(cached_no_wrap_galley(p, id, "Chip", theme::strong(12.0)));
            g3 = Some(cached_no_wrap_galley(p, id, "Chip", theme::strong(14.0)));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(b), Some(c)) = (g1.as_ref(), g2.as_ref(), g3.as_ref()) {
            assert!(std::sync::Arc::ptr_eq(a, b));
            assert!(!std::sync::Arc::ptr_eq(a, c));
        } else {
            panic!("expected cached galleys");
        }
    }
}

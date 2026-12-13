use std::time::Instant;

use eframe::egui::{self, Align2, Color32, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};

use super::inputs::{
    PaneChip, draw_dashed_pill, draw_drag_ghost_card, effective_profiles, kbm_info_for,
    layout_pane_chips, owner_of_device,
};
use super::{
    DragPhase, INPUT_DRAG_PICKUP_SECS, INPUT_DRAG_THRESHOLD, INPUT_DROP_RIPPLE_SECS,
    INPUT_SNAP_BACK_SECS, InputDrag, ShellAction, ShellSessionView, ShellUi, SnapBack,
    map_slot_to_stage,
};
use peerparty_launcher_input::input_hub::KbmKind;
use peerparty_launcher_input::stage::StageDevice;
use peerparty_launcher_layout::{PLAYER_COLORS, StudioInfo, slot_monitor};
use peerparty_launcher_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding,
};
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{self, ACCENT_HI, CARD_HI, GOOD, TEXT, TEXT2, TEXT3, WARN};

impl<A: crate::embedded::EmbeddedApp> ShellUi<A> {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn draw_inputs_stage_overlay(
        &mut self,
        ctx: &egui::Context,
        stage_rect: Rect,
        ease: f32,
        studio_info: &StudioInfo,
        view: &ShellSessionView,
        cursor: Pos2,
        pointer_down: bool,
        pressed_now: bool,
        released_now: bool,
        clicked_mon_pill: bool,
        actions: &mut Vec<ShellAction>,
    ) {
        let now = Instant::now();
        let dt_s = now
            .saturating_duration_since(self.inputs_tab.last_tick)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.inputs_tab.last_tick = now;

        let count = view
            .total_players
            .max(view.player_count)
            .max(self.studio.slots.len())
            .max(1);
        let profiles = effective_profiles(view, count);

        // 1. Collect active-monitor pane rects.
        let mon_count = view.monitor_count.max(1);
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

        // 2. Step active drag-and-drop state machine (pickup threshold, spring-lerp, release).
        if let Some(drag) = self.inputs_tab.input_drag.as_mut() {
            if pointer_down {
                if !drag.is_active() && cursor.distance(drag.start_pos) > INPUT_DRAG_THRESHOLD {
                    drag.phase = DragPhase::Active { picked_at: now };
                    drag.ghost_pos = drag.origin;
                    self.inputs_tab.selected_device = None;
                    self.inputs_tab.pad_target_pane = None;
                }
                if drag.is_active() {
                    if self.animations {
                        let alpha = 1.0 - (-dt_s * 24.0).exp();
                        drag.ghost_pos = pos2(
                            drag.ghost_pos.x + (cursor.x - drag.ghost_pos.x) * alpha,
                            drag.ghost_pos.y + (cursor.y - drag.ghost_pos.y) * alpha,
                        );
                    } else {
                        drag.ghost_pos = cursor;
                    }
                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    self.cache.dirty = true;
                }
            }
            if released_now || !pointer_down {
                let finished = self.inputs_tab.input_drag.take().expect("drag present");
                if finished.is_active() {
                    let hit = self
                        .inputs_tab
                        .pane_rects
                        .iter()
                        .find(|(_, r)| r.contains(cursor))
                        .copied();
                    let (_, label) = finished.device.name_entry();
                    if let Some((target, rect)) = hit {
                        if finished.from_pane != Some(target) {
                            let moved = finished.from_pane.is_some()
                                || owner_of_device(&profiles, &finished.device)
                                    .is_some_and(|(o, _)| o != target);
                            actions.push(ShellAction::AssignInputDevice {
                                target,
                                device: finished.device,
                            });
                            let clamped = pos2(
                                cursor.x.clamp(rect.left(), rect.right()),
                                cursor.y.clamp(rect.top(), rect.bottom()),
                            );
                            self.spawn_drop_ripple(target, Some(clamped));
                            let msg = if moved {
                                t!("shell.inputs_toast_moved", dev = label, n = target + 1)
                            } else {
                                t!("shell.inputs_toast_assigned", dev = label, n = target + 1)
                            };
                            self.show_toast(msg, PLAYER_COLORS[target % PLAYER_COLORS.len()]);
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
                    } else if self.animations {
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
        let drag_dev_clone: Option<StageDevice> = self
            .inputs_tab
            .input_drag
            .as_ref()
            .filter(|d| d.is_active())
            .map(|d| d.device.clone())
            .or_else(|| self.inputs_tab.selected_device.clone());
        let is_targeting = has_active_drag
            || self.inputs_tab.pad_target_pane.is_some()
            || self.inputs_tab.selected_device.is_some();
        let pointer_free = self.pointer.visible
            && !clicked_mon_pill
            && !egui::Popup::is_any_open(ctx)
            && !ctx.is_pointer_over_egui();
        let hovered_drag_pane = if has_active_drag {
            self.inputs_tab
                .pane_rects
                .iter()
                .find(|(_, r)| r.contains(cursor))
                .map(|(i, _)| *i)
        } else {
            None
        };
        let hovered_select_pane =
            if !has_active_drag && self.inputs_tab.selected_device.is_some() && pointer_free {
                self.inputs_tab
                    .pane_rects
                    .iter()
                    .find(|(_, r)| r.contains(cursor))
                    .map(|(i, _)| *i)
            } else {
                None
            };

        let pane_layer =
            egui::LayerId::new(egui::Order::Middle, egui::Id::unique("shell-inputs-stage"));
        let p = ctx.layer_painter(pane_layer);
        let pulse_wave = ((ctx.input(|i| i.time) * 5.0).sin() as f32 * 0.5 + 0.5).clamp(0.0, 1.0);
        let panes_snapshot = self.inputs_tab.pane_rects.clone();

        // 3. Draw each dimmed live view pane as an interactive drop target & device overlay.
        for (i, mapped) in panes_snapshot {
            let card = mapped.shrink(4.0);
            if card.width() < 24.0 || card.height() < 20.0 {
                continue;
            }
            let col = PLAYER_COLORS[i % PLAYER_COLORS.len()];
            let prof = profiles
                .get(i)
                .cloned()
                .unwrap_or_else(InstanceInputs::auto);
            let pname = view
                .players
                .get(i)
                .map_or_else(|| t!("game.input_player", n = i + 1), |pl| pl.name.clone());
            let is_target_pane = hovered_drag_pane == Some(i)
                || self.inputs_tab.pad_target_pane == Some(i)
                || hovered_select_pane == Some(i);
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
            } else if is_targeting {
                180.0
            } else {
                150.0
            };
            let scrim =
                Color32::from_rgba_unmultiplied(12, 16, 24, (base_alpha * ease).round() as u8);
            p.rect_filled(card, 10.0, scrim);

            // Animated pulsing halo when targeted or right after drop.
            if is_target_pane {
                let halo_a = (0.28 + 0.16 * pulse_wave) * ease;
                peerparty_launcher_ui_kit::fx::glow(
                    &p,
                    card,
                    10.0,
                    col.gamma_multiply(halo_a),
                    14.0,
                );
            } else if ripple_boost > 0.02 {
                peerparty_launcher_ui_kit::fx::glow(
                    &p,
                    card,
                    10.0,
                    col.gamma_multiply(0.36 * ripple_boost * ease),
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
                col.gamma_multiply(ease)
            } else {
                col.gamma_multiply((0.58 + 0.35 * ripple_boost) * ease)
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
            let mon_pills_right = stage_rect.left() + view.monitor_count as f32 * 38.0 + 16.0;
            let mon_header_offset = if view.monitor_count > 1
                && card.top() < stage_rect.top() + 34.0
                && card.left() < mon_pills_right
            {
                28.0
            } else {
                0.0
            };
            let header_y = card.top() + pad_in + mon_header_offset;
            let mut interactive_hit = false;

            // --- Pane Header: P{n} pill + player name + status pill + right-aligned Auto / Watch mini-pills ---
            let watch_on = prof.mode == InstanceInputMode::WatchOnly;
            let show_reset = !prof.is_auto();
            let mut right_x = card.right() - pad_in;

            // Watch toggle mini-pill.
            let w_lbl = t!("shell.inputs_watch_short");
            let w_col = if watch_on { WARN } else { TEXT2 };
            let w_gal = clip.layout_no_wrap(w_lbl.to_string(), theme::strong(10.5), w_col);
            let w_rect = Rect::from_min_size(
                pos2(right_x - w_gal.size().x - 12.0, header_y),
                vec2(w_gal.size().x + 12.0, 20.0),
            );
            let w_hov = !has_active_drag && w_rect.contains(cursor) && pointer_free;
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
            if pressed_now && w_hov {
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
                let a_gal = clip.layout_no_wrap(a_lbl.to_string(), theme::strong(10.5), TEXT2);
                let a_rect = Rect::from_min_size(
                    pos2(right_x - a_gal.size().x - 12.0, header_y),
                    vec2(a_gal.size().x + 12.0, 20.0),
                );
                let a_hov = !has_active_drag && a_rect.contains(cursor) && pointer_free;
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
                if pressed_now && a_hov {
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
            let p_tag = format!("P{}", i + 1);
            let p_gal = clip.layout_no_wrap(p_tag, theme::strong(11.5), Color32::WHITE);
            let p_rect = Rect::from_min_size(
                pos2(card.left() + pad_in, header_y),
                vec2(p_gal.size().x + 12.0, 20.0),
            );
            clip.rect_filled(p_rect, 6.0, col);
            clip.galley(p_rect.center() - p_gal.size() * 0.5, p_gal, Color32::WHITE);

            let mut hx = p_rect.right() + 7.0;
            if watch_on || prof.is_auto() {
                let (st_txt, st_col) = if watch_on {
                    (t!("input_stage.watch_only"), WARN)
                } else {
                    (t!("input_stage.preset_auto"), ACCENT_HI)
                };
                let st_gal = clip.layout_no_wrap(st_txt.to_string(), theme::strong(10.0), st_col);
                let st_w = st_gal.size().x + 10.0;
                if right_x - hx > st_w + 46.0 {
                    let name_max = (right_x - hx - st_w - 8.0).max(20.0);
                    let mut nj =
                        egui::text::LayoutJob::simple_singleline(pname, theme::strong(12.5), TEXT);
                    nj.wrap = egui::text::TextWrapping::truncate_at_width(name_max);
                    let ng = clip.layout_job(nj);
                    let nw = ng.size().x.min(name_max);
                    clip.galley(pos2(hx, header_y + (20.0 - ng.size().y) * 0.5), ng, TEXT);
                    hx += nw + 6.0;
                    let st_r = Rect::from_min_size(pos2(hx, header_y + 1.5), vec2(st_w, 17.0));
                    clip.rect_filled(st_r, 5.0, st_col.gamma_multiply(0.18));
                    clip.galley(st_r.center() - st_gal.size() * 0.5, st_gal, st_col);
                }
            } else if right_x > hx + 20.0 {
                let mut nj =
                    egui::text::LayoutJob::simple_singleline(pname, theme::strong(12.5), TEXT);
                nj.wrap = egui::text::TextWrapping::truncate_at_width(right_x - hx);
                let ng = clip.layout_job(nj);
                clip.galley(pos2(hx, header_y + (20.0 - ng.size().y) * 0.5), ng, TEXT);
            }

            // --- Assigned Device Chips inside the dimmed pane ---
            let mut chips: Vec<PaneChip> = Vec::new();
            if !watch_on {
                // Keyboard chip
                match prof.keyboard {
                    KbmDeviceBinding::Pinned(key) => {
                        let (lbl, active) = kbm_info_for(key, KbmKind::Keyboard, &view.kbm_devices);
                        chips.push(PaneChip {
                            icon: Icon::Keyboard,
                            label: lbl.clone(),
                            active,
                            accent: col,
                            pinned_dev: Some(StageDevice::Keyboard { key, label: lbl }),
                        });
                    }
                    KbmDeviceBinding::Shared if !view.kbm_off && view.kbm_player == Some(i) => {
                        chips.push(PaneChip {
                            icon: Icon::Keyboard,
                            label: t!("input_stage.kb_shared").to_string(),
                            active: view
                                .kbm_devices
                                .iter()
                                .any(|d| d.kind == KbmKind::Keyboard && d.active),
                            accent: TEXT2,
                            pinned_dev: None,
                        });
                    }
                    _ => {}
                }
                // Mouse chip
                match prof.mouse {
                    KbmDeviceBinding::Pinned(key) => {
                        let (lbl, active) = kbm_info_for(key, KbmKind::Mouse, &view.kbm_devices);
                        chips.push(PaneChip {
                            icon: Icon::Mouse,
                            label: lbl.clone(),
                            active,
                            accent: col,
                            pinned_dev: Some(StageDevice::Mouse { key, label: lbl }),
                        });
                    }
                    KbmDeviceBinding::Shared if !view.kbm_off && view.kbm_player == Some(i) => {
                        chips.push(PaneChip {
                            icon: Icon::Mouse,
                            label: t!("input_stage.mouse_shared").to_string(),
                            active: view
                                .kbm_devices
                                .iter()
                                .any(|d| d.kind == KbmKind::Mouse && d.active),
                            accent: TEXT2,
                            pinned_dev: None,
                        });
                    }
                    _ => {}
                }
                // Controller chip(s)
                let multi_pad = prof.pads.len() > 1;
                let pad_pressed = view.players.get(i).is_some_and(|pl| pl.pad_pressed);
                for (port_idx, binding) in prof.pads.iter().enumerate() {
                    match binding {
                        PadPortBinding::Pinned(pin) => {
                            let tok = pin.to_token();
                            let (raw_lbl, active) =
                                match view.pad_devices.iter().find(|d| d.id == tok) {
                                    Some(dev) => (dev.label.clone(), dev.active || pad_pressed),
                                    None => (tok.clone(), pad_pressed),
                                };
                            let lbl = if multi_pad {
                                format!("{} · {raw_lbl}", t!("input_stage.port", n = port_idx + 1))
                            } else {
                                raw_lbl.clone()
                            };
                            chips.push(PaneChip {
                                icon: Icon::Gamepad,
                                label: lbl,
                                active,
                                accent: col,
                                pinned_dev: Some(StageDevice::Pad {
                                    pin: *pin,
                                    token: tok,
                                    label: raw_lbl,
                                }),
                            });
                        }
                        PadPortBinding::Auto | PadPortBinding::AnyPad => {
                            if let Some(name) = view
                                .seated_pads
                                .get(i)
                                .and_then(|v| v.get(port_idx))
                                .filter(|s| !s.is_empty())
                            {
                                let lbl = if multi_pad {
                                    format!("{} · {name}", t!("input_stage.port", n = port_idx + 1))
                                } else {
                                    name.clone()
                                };
                                let dev_active = view
                                    .pad_devices
                                    .iter()
                                    .find(|d| d.label == *name)
                                    .is_some_and(|d| d.active);
                                chips.push(PaneChip {
                                    icon: Icon::Gamepad,
                                    label: lbl,
                                    active: dev_active || pad_pressed,
                                    accent: GOOD,
                                    pinned_dev: None,
                                });
                            }
                        }
                    }
                }
            }

            let chips_top = header_y + 28.0;
            let chips_bottom = card.bottom() - if is_target_pane { 44.0 } else { 14.0 };
            let avail_w = (card.width() - pad_in * 2.0).max(40.0);
            let avail_h = (chips_bottom - chips_top).max(28.0);

            if watch_on {
                let w_gal = clip.layout_no_wrap(
                    t!("input_stage.watch_only").to_string(),
                    theme::font(13.0),
                    TEXT3,
                );
                clip.galley(
                    pos2(
                        card.center().x - w_gal.size().x * 0.5,
                        ((chips_top + chips_bottom) * 0.5 - w_gal.size().y * 0.5)
                            .max(chips_top + 4.0),
                    ),
                    w_gal,
                    TEXT3,
                );
            } else if chips.is_empty() {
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
                    &clip,
                    drop_r,
                    9.0,
                    if is_target_pane {
                        col
                    } else {
                        TEXT3.gamma_multiply(0.65)
                    },
                );
                clip.text(
                    drop_r.center(),
                    Align2::CENTER_CENTER,
                    t!("shell.inputs_drop_here"),
                    theme::strong(12.0 + 2.5 * drop_scale),
                    if is_target_pane { TEXT } else { TEXT2 },
                );
            } else {
                // Dynamically scale chip typography, icon, and padding to the live pane size,
                // laying chips out in centered horizontal wrapped rows when 2+ fit comfortably
                // side-by-side (`avail_w >= 320`) or falling back to a centered vertical stack.
                let size_basis = avail_w.min(avail_h * 1.6);
                let scale = ((size_basis - 180.0) / 360.0).clamp(0.0, 1.0);
                let mut chip_font = 11.5 + 5.5 * scale;
                let mut chip_icon = 13.0 + 7.0 * scale;
                let mut chip_h = 28.0 + 16.0 * scale;
                let mut chip_pad_x = 10.0 + 6.0 * scale;
                let mut chip_gap = 6.0 + 4.0 * scale;

                let measure_widths = |font_sz: f32, icon_sz: f32, pad_x: f32| -> Vec<(f32, f32)> {
                    chips
                        .iter()
                        .map(|chip| {
                            let removable = chip.pinned_dev.is_some();
                            let dot_w = if chip.active { icon_sz * 0.65 } else { 0.0 };
                            let x_w = if removable { icon_sz * 1.15 + 4.0 } else { 0.0 };
                            let extra_w = pad_x * 2.0 + icon_sz + 8.0 + dot_w + x_w;
                            let nat_w = clip
                                .layout_no_wrap(chip.label.clone(), theme::strong(font_sz), TEXT)
                                .size()
                                .x;
                            ((nat_w + extra_w).min(avail_w), extra_w)
                        })
                        .collect()
                };

                let mut measured = measure_widths(chip_font, chip_icon, chip_pad_x);
                let ideal_ws: Vec<f32> = measured.iter().map(|(w, _)| *w).collect();
                let mut rows = layout_pane_chips(&ideal_ws, avail_w, chip_gap);
                let auto_hint_h = if prof.is_auto() { 20.0 } else { 0.0 };
                let rows_h = |n: usize, ch: f32, gap: f32| -> f32 {
                    n as f32 * ch + (n.saturating_sub(1)) as f32 * gap
                };
                let needed_h = rows_h(rows.len(), chip_h, chip_gap) + auto_hint_h;
                if needed_h > avail_h && chip_h > 26.0 {
                    let shrink = ((avail_h - auto_hint_h).max(26.0)
                        / rows_h(rows.len(), chip_h, chip_gap).max(1.0))
                    .clamp(0.55, 1.0);
                    chip_h = (chip_h * shrink).max(26.0);
                    chip_font = (chip_font * shrink).max(11.0);
                    chip_icon = (chip_icon * shrink).max(12.5);
                    chip_pad_x = (chip_pad_x * shrink).max(9.0);
                    chip_gap = (chip_gap * shrink).max(5.0);
                    measured = measure_widths(chip_font, chip_icon, chip_pad_x);
                    let ws2: Vec<f32> = measured.iter().map(|(w, _)| *w).collect();
                    rows = layout_pane_chips(&ws2, avail_w, chip_gap);
                }

                let total_block_h = rows_h(rows.len(), chip_h, chip_gap) + auto_hint_h;
                let mut cy = (chips_top + (avail_h - total_block_h).max(0.0) * 0.5).max(chips_top);
                let chip_radius = (chip_h * 0.26).clamp(7.0, 11.0);
                let dot_r = (chip_icon * 0.21).clamp(2.6, 4.0);
                let x_btn_w = (chip_icon * 1.15).clamp(17.0, 24.0);

                for row in &rows {
                    if cy + chip_h > chips_bottom + 2.0 {
                        break;
                    }
                    let row_w: f32 = row.iter().map(|(_, w)| *w).sum::<f32>()
                        + (row.len().saturating_sub(1)) as f32 * chip_gap;
                    let mut cx = (card.center().x - row_w * 0.5).max(card.left() + pad_in);
                    for &(idx, cw) in row {
                        let chip = &chips[idx];
                        let extra_w = measured[idx].1;
                        let removable = chip.pinned_dev.is_some();
                        let text_max = (cw - extra_w).max(24.0);
                        let mut cjob = egui::text::LayoutJob::simple_singleline(
                            chip.label.clone(),
                            theme::strong(chip_font),
                            TEXT,
                        );
                        cjob.wrap = egui::text::TextWrapping::truncate_at_width(text_max);
                        let cgal = clip.layout_job(cjob);
                        let cr = Rect::from_min_size(pos2(cx, cy), vec2(cw, chip_h));
                        let x_rect = removable.then(|| {
                            Rect::from_min_size(
                                pos2(cr.right() - x_btn_w - 4.0, cr.top() + 3.0),
                                vec2(x_btn_w, (chip_h - 6.0).max(16.0)),
                            )
                        });
                        let x_hov = x_rect.is_some_and(|xr| {
                            !has_active_drag && xr.contains(cursor) && pointer_free
                        });
                        let chip_hov = removable
                            && !x_hov
                            && !has_active_drag
                            && cr.contains(cursor)
                            && pointer_free;
                        if x_hov {
                            ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                        } else if chip_hov {
                            ctx.set_cursor_icon(egui::CursorIcon::Grab);
                        }
                        let fill = Color32::from_rgba_unmultiplied(
                            24,
                            30,
                            44,
                            (232.0 * ease).round() as u8,
                        );
                        let stroke = if chip.active {
                            GOOD.gamma_multiply(0.90)
                        } else if chip_hov {
                            col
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
                            &clip,
                            pos2(tx, cr.center().y),
                            chip_icon,
                            if chip.active { GOOD } else { chip.accent },
                        );
                        tx += chip_icon * 0.5 + 8.0;
                        if chip.active {
                            peerparty_launcher_ui_kit::fx::dot(
                                &clip,
                                pos2(tx + dot_r, cr.center().y),
                                dot_r,
                                GOOD,
                            );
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
                            if pressed_now && x_hov {
                                interactive_hit = true;
                                if let Some(ref pdev) = chip.pinned_dev {
                                    let (_, dlabel) = pdev.name_entry();
                                    actions.push(ShellAction::UnassignInputDevice {
                                        target: i,
                                        device: pdev.clone(),
                                    });
                                    self.show_toast(
                                        t!(
                                            "shell.inputs_toast_unassigned",
                                            dev = dlabel,
                                            n = i + 1
                                        ),
                                        ACCENT_HI,
                                    );
                                }
                            }
                        }
                        if pressed_now && chip_hov && self.inputs_tab.input_drag.is_none() {
                            interactive_hit = true;
                            if let Some(ref pdev) = chip.pinned_dev {
                                self.inputs_tab.input_drag = Some(InputDrag {
                                    device: pdev.clone(),
                                    from_pane: Some(i),
                                    origin: cr.center(),
                                    start_pos: cursor,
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
                if prof.is_auto() && cy + 16.0 <= chips_bottom {
                    let tag = t!("shell.inputs_auto_pin");
                    let tgal = clip.layout_no_wrap(
                        tag.to_string(),
                        theme::font((chip_font * 0.78).clamp(10.5, 13.0)),
                        TEXT3,
                    );
                    clip.galley(
                        pos2(card.center().x - tgal.size().x * 0.5, cy + 2.0),
                        tgal,
                        TEXT3,
                    );
                }
            }

            // --- Bottom floating target callout ("+ Assign to P{n}" / "⇄ Move to P{n}") ---
            if is_target_pane && let Some(ref dev) = drag_dev_clone {
                let is_move = owner_of_device(&profiles, dev).is_some_and(|(o, _)| o != i);
                let callout = if is_move {
                    t!("shell.inputs_move_to", n = i + 1)
                } else {
                    t!("shell.inputs_assign_to", n = i + 1)
                };
                let cgal = clip.layout_no_wrap(callout, theme::strong(12.0), Color32::WHITE);
                let cr = Rect::from_center_size(
                    pos2(card.center().x, card.bottom() - 22.0),
                    cgal.size() + vec2(22.0, 12.0),
                );
                peerparty_launcher_ui_kit::fx::shadow(&clip, cr, 8.0, 16, 4, (110.0 * ease) as u8);
                clip.rect_filled(cr, 8.0, col);
                clip.galley(cr.center() - cgal.size() * 0.5, cgal, Color32::WHITE);
            }

            // Click-to-assign on pane body when a device is selected.
            if pressed_now
                && !interactive_hit
                && !has_active_drag
                && card.contains(cursor)
                && pointer_free
            {
                if let Some(dev) = self.inputs_tab.selected_device.take() {
                    let (_, label) = dev.name_entry();
                    let moved = owner_of_device(&profiles, &dev).is_some_and(|(o, _)| o != i);
                    actions.push(ShellAction::AssignInputDevice {
                        target: i,
                        device: dev,
                    });
                    self.spawn_drop_ripple(i, Some(cursor));
                    let msg = if moved {
                        t!("shell.inputs_toast_moved", dev = label, n = i + 1)
                    } else {
                        t!("shell.inputs_toast_assigned", dev = label, n = i + 1)
                    };
                    self.show_toast(msg, col);
                    self.inputs_tab.pad_target_pane = None;
                    self.cache.dirty = true;
                }
            }
        }

        // 4. Foreground FX layer: expanding drop ripples, snap-back ghosts, and active drag ghost card.
        let fx_layer =
            egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("shell-inputs-fx"));
        let fx_p = ctx.layer_painter(fx_layer);

        for rip in &self.inputs_tab.drop_ripples {
            let t =
                (rip.started_at.elapsed().as_secs_f32() / INPUT_DROP_RIPPLE_SECS).clamp(0.0, 1.0);
            let rease = 1.0 - (1.0 - t).powi(3);
            let radius = 14.0 + 72.0 * rease;
            let alpha = (1.0 - t).powi(2) * ease;
            fx_p.circle_stroke(
                rip.center,
                radius,
                Stroke::new(2.5 * (1.0 - t * 0.5), rip.color.gamma_multiply(alpha)),
            );
            fx_p.circle_filled(
                rip.center,
                radius * 0.45,
                rip.color.gamma_multiply(0.16 * alpha),
            );
        }

        for sb in &self.inputs_tab.snap_backs {
            let t = (sb.started_at.elapsed().as_secs_f32() / INPUT_SNAP_BACK_SECS).clamp(0.0, 1.0);
            let sease = 1.0 - (1.0 - t).powi(3);
            let pos = pos2(
                sb.from.x + (sb.to.x - sb.from.x) * sease,
                sb.from.y + (sb.to.y - sb.from.y) * sease,
            );
            let fade = (1.0 - t) * ease;
            draw_drag_ghost_card(&fx_p, pos, &sb.device, None, false, 1.0 - 0.08 * t, fade);
        }

        if let Some(drag) = self
            .inputs_tab
            .input_drag
            .as_ref()
            .filter(|d| d.is_active())
        {
            let pick_t = if self.animations {
                drag.picked_at().map_or(1.0, |at| {
                    (at.elapsed().as_secs_f32() / INPUT_DRAG_PICKUP_SECS).clamp(0.0, 1.0)
                })
            } else {
                1.0
            };
            let pick_scale = 0.92 + 0.08 * (1.0 - (1.0 - pick_t).powi(3));
            let is_move = drag.from_pane.is_some()
                || hovered_drag_pane.is_some_and(|h| {
                    owner_of_device(&profiles, &drag.device).is_some_and(|(o, _)| o != h)
                });
            let badge = match hovered_drag_pane {
                Some(h) if drag.from_pane != Some(h) => {
                    let prefix = if is_move { "⇄" } else { "→" };
                    Some((
                        format!("{prefix} P{}", h + 1),
                        PLAYER_COLORS[h % PLAYER_COLORS.len()],
                    ))
                }
                None if drag.from_pane.is_some() => {
                    Some((t!("shell.inputs_unassign").to_string(), WARN))
                }
                _ => None,
            };
            draw_drag_ghost_card(
                &fx_p,
                drag.ghost_pos,
                &drag.device,
                badge.as_ref().map(|(s, c)| (s.as_str(), *c)),
                true,
                pick_scale,
                ease,
            );
        }
    }
}

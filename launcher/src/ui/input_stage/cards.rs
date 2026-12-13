//! Input Stage right-column player instance cards and device slot rows.

use std::collections::HashMap;

use eframe::egui::{self, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, pos2, vec2};
use peerparty_launcher_input::stage::{StageDevice, assign_device_to_instance};
use peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE;

use super::state::{InputStage, kbm_label};
use super::{mini_btn, mini_btn_width};
use crate::host::input_hub::{KbmDeviceInfo, KbmKind};
use crate::host::layout_studio::PLAYER_COLORS;
use crate::host::pad::DeviceInfo;
use crate::launch::{InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding};
use crate::t;
use crate::ui::icons::Icon;
use crate::ui::store::GameOptions;
use crate::ui::theme::{self, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3, WARN};
use crate::ui::{fx, widgets};

pub(super) fn draw_instance_cards_column(
    ui: &mut egui::Ui,
    cards_w: f32,
    body_h: f32,
    stage: &mut InputStage,
    o: &mut GameOptions,
    count: usize,
    player_names: &[String],
    pads: &[DeviceInfo],
    kbm: &[KbmDeviceInfo],
    profiles: &mut [InstanceInputs],
    changed: &mut bool,
) {
    ui.allocate_ui_with_layout(
        vec2(cards_w, body_h),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            widgets::vscroll()
                .id_salt("input-stage-cards")
                .auto_shrink([false, false])
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
                .show(ui, |ui| {
                    if stage.pad_scroll_vel.abs() > 1.0 && stage.wizard.is_none() {
                        let dy =
                            stage.pad_scroll_vel * ui.input(|i| i.stable_dt).clamp(0.004, 0.05);
                        ui.scroll_with_delta_animation(
                            vec2(0.0, dy),
                            egui::style::ScrollAnimation::none(),
                        );
                    }
                    egui::Frame::new()
                        .inner_margin(Margin {
                            left: 0,
                            right: 8,
                            top: 0,
                            bottom: 2,
                        })
                        .show(ui, |ui| {
                            let avail_w = ui.available_width();
                            let cols = if avail_w >= 480.0 { 2 } else { 1 };
                            let gap = 10.0;
                            let card_w = ((avail_w - gap * (cols as f32 - 1.0)) / cols as f32)
                                .floor()
                                .max(200.0);
                            let mut row_start = 0;
                            while row_start < count {
                                ui.horizontal_top(|ui| {
                                    ui.spacing_mut().item_spacing.x = gap;
                                    for col_i in 0..cols {
                                        let idx = row_start + col_i;
                                        if idx >= count {
                                            break;
                                        }
                                        let pname =
                                            player_names.get(idx).cloned().unwrap_or_else(|| {
                                                t!("game.input_player", n = idx + 1)
                                            });
                                        let wiz_focus =
                                            stage.wizard.as_ref().is_some_and(|w| w.slot == idx);
                                        ui.allocate_ui_with_layout(
                                            vec2(card_w, 0.0),
                                            egui::Layout::top_down(egui::Align::Min),
                                            |ui| {
                                                ui.set_width(card_w);
                                                ui.set_max_width(card_w);
                                                if draw_instance_card(
                                                    ui,
                                                    idx,
                                                    card_w,
                                                    &pname,
                                                    profiles,
                                                    stage.selected.as_ref(),
                                                    wiz_focus,
                                                    kbm,
                                                    pads,
                                                    &mut o.split_input_names,
                                                ) {
                                                    if stage.selected.is_some() {
                                                        stage.selected = None;
                                                    }
                                                    *changed = true;
                                                }
                                            },
                                        );
                                    }
                                });
                                ui.add_space(gap);
                                row_start += cols;
                            }
                        });
                });
        },
    );
}

/// Renders one color-coded Player Instance Card (independent KB slot, independent Mouse
/// slot, stacked 0..=8 controller ports, Watch Only / Reset toggles, and drop target).
/// Returns `true` if `profiles` was modified.
fn draw_instance_card(
    ui: &mut egui::Ui,
    idx: usize,
    width: f32,
    player_name: &str,
    profiles: &mut [InstanceInputs],
    selected: Option<&StageDevice>,
    wizard_focus: bool,
    kbm: &[KbmDeviceInfo],
    pads: &[DeviceInfo],
    saved_names: &mut HashMap<String, String>,
) -> bool {
    let mut changed = false;
    let accent = PLAYER_COLORS[idx % PLAYER_COLORS.len()];
    let drag_payload: Option<std::sync::Arc<StageDevice>> =
        egui::DragAndDrop::payload::<StageDevice>(ui.ctx());
    let accepting = selected.is_some() || drag_payload.is_some();

    let border_col = if wizard_focus {
        accent
    } else if accepting {
        accent.gamma_multiply(0.65)
    } else {
        theme::line()
    };

    let card = egui::Frame::new()
        .fill(theme::CARD)
        .stroke(Stroke::new(
            if wizard_focus { 1.8 } else { 1.0 },
            border_col,
        ))
        .corner_radius(CornerRadius::same(12))
        .inner_margin(Margin::same(10));

    let resp = card.show(ui, |ui| {
        let inner_w = (width - 20.0).max(160.0);
        ui.set_width(inner_w);
        ui.set_max_width(inner_w);
        // Header row: player pill + name (constrained so right buttons never overflow) + mode / reset controls.
        let sx = ui.spacing().item_spacing.x;
        let show_reset = !profiles[idx].is_auto();
        let watch_w = mini_btn_width(ui, t!("input_stage.watch_only"));
        let reset_w = if show_reset {
            mini_btn_width(ui, t!("input_stage.reset")) + sx
        } else {
            0.0
        };
        let name_w = (inner_w - 28.0 - watch_w - reset_w - sx * 2.0 - 4.0).max(36.0);
        ui.horizontal(|ui| {
            let (pr, _) = ui.allocate_exact_size(vec2(28.0, 22.0), Sense::hover());
            ui.painter()
                .rect_filled(pr, 6.0, accent.gamma_multiply(0.22));
            ui.painter().text(
                pr.center(),
                Align2::CENTER_CENTER,
                format!("P{}", idx + 1),
                theme::strong(11.5),
                accent,
            );
            ui.allocate_ui_with_layout(
                vec2(name_w, 22.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_max_width(name_w);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(player_name)
                                .font(theme::strong(13.0))
                                .color(TEXT),
                        )
                        .truncate(),
                    )
                    .on_hover_text(player_name);
                },
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if show_reset && mini_btn(ui, t!("input_stage.reset"), TEXT3) {
                    profiles[idx] = InstanceInputs::auto();
                    changed = true;
                }
                let watch = profiles[idx].mode == InstanceInputMode::WatchOnly;
                if mini_btn(
                    ui,
                    t!("input_stage.watch_only"),
                    if watch { WARN } else { TEXT3 },
                ) {
                    profiles[idx].mode = if watch {
                        InstanceInputMode::Custom
                    } else {
                        InstanceInputMode::WatchOnly
                    };
                    changed = true;
                }
            });
        });

        ui.add_space(6.0);

        if profiles[idx].mode == InstanceInputMode::WatchOnly {
            ui.label(
                egui::RichText::new(t!("input_stage.watch_only"))
                    .size(12.0)
                    .color(TEXT3),
            );
            return;
        }

        // --- Independent Keyboard Slot ---
        let (kb_text, kb_col, kb_pinned) = match profiles[idx].keyboard {
            KbmDeviceBinding::Pinned(key) => (
                kbm_label(key, KbmKind::Keyboard, kbm, saved_names),
                accent,
                true,
            ),
            KbmDeviceBinding::Shared => (t!("input_stage.kb_shared").to_string(), TEXT2, false),
            KbmDeviceBinding::None => (t!("input_stage.kb_none").to_string(), TEXT3, false),
        };
        if let Some(act) = draw_slot_row(ui, Icon::Keyboard, &kb_text, kb_col, kb_pinned) {
            match act {
                SlotAction::Click => {
                    profiles[idx].keyboard = match profiles[idx].keyboard {
                        KbmDeviceBinding::None => KbmDeviceBinding::Shared,
                        KbmDeviceBinding::Shared | KbmDeviceBinding::Pinned(_) => {
                            KbmDeviceBinding::None
                        }
                    };
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
                SlotAction::Clear => {
                    profiles[idx].keyboard = KbmDeviceBinding::None;
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
            }
        }

        ui.add_space(3.0);

        // --- Independent Mouse Slot ---
        let (ms_text, ms_col, ms_pinned) = match profiles[idx].mouse {
            KbmDeviceBinding::Pinned(key) => (
                kbm_label(key, KbmKind::Mouse, kbm, saved_names),
                accent,
                true,
            ),
            KbmDeviceBinding::Shared => (t!("input_stage.mouse_shared").to_string(), TEXT2, false),
            KbmDeviceBinding::None => (t!("input_stage.mouse_none").to_string(), TEXT3, false),
        };
        if let Some(act) = draw_slot_row(ui, Icon::Mouse, &ms_text, ms_col, ms_pinned) {
            match act {
                SlotAction::Click => {
                    profiles[idx].mouse = match profiles[idx].mouse {
                        KbmDeviceBinding::None => KbmDeviceBinding::Shared,
                        KbmDeviceBinding::Shared | KbmDeviceBinding::Pinned(_) => {
                            KbmDeviceBinding::None
                        }
                    };
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
                SlotAction::Clear => {
                    profiles[idx].mouse = KbmDeviceBinding::None;
                    profiles[idx].mode = InstanceInputMode::Custom;
                    changed = true;
                }
            }
        }

        ui.add_space(5.0);

        // --- Stacked Controller Ports (0..=8) ---
        let mut remove_port: Option<usize> = None;
        let mut swap_ports: Option<(usize, usize)> = None;
        let pad_len = profiles[idx].pads.len();
        for (port_i, &binding) in profiles[idx].pads.iter().enumerate() {
            let (label, col, dot) = match binding {
                PadPortBinding::Auto => (
                    format!(
                        "{} · {}",
                        t!("input_stage.port", n = port_i + 1),
                        t!("game.input_auto")
                    ),
                    TEXT2,
                    None,
                ),
                PadPortBinding::AnyPad => (
                    format!(
                        "{} · {}",
                        t!("input_stage.port", n = port_i + 1),
                        t!("game.input_any_pad")
                    ),
                    TEXT,
                    None,
                ),
                PadPortBinding::Pinned(pin) => {
                    let tok = pin.to_token();
                    match pads.iter().find(|d| d.id == tok) {
                        Some(dev) => (
                            format!("{} · {}", t!("input_stage.port", n = port_i + 1), dev.label),
                            TEXT,
                            Some(GOOD),
                        ),
                        None => {
                            let saved = saved_names.get(&tok).cloned().unwrap_or(tok);
                            (
                                format!(
                                    "{} · {saved} ({})",
                                    t!("input_stage.port", n = port_i + 1),
                                    t!("game.input_offline")
                                ),
                                WARN,
                                Some(WARN),
                            )
                        }
                    }
                }
            };
            ui.horizontal(|ui| {
                let sx = ui.spacing().item_spacing.x;
                let show_up = pad_len > 1 && port_i > 0;
                let show_down = pad_len > 1 && port_i + 1 < pad_len;
                let mut btn_area = mini_btn_width(ui, "×") + sx;
                if show_up {
                    btn_area += mini_btn_width(ui, "↑") + sx;
                }
                if show_down {
                    btn_area += mini_btn_width(ui, "↓") + sx;
                }
                let row_w = (ui.available_width() - btn_area).max(60.0);
                let (r, rresp) = ui.allocate_exact_size(vec2(row_w, 24.0), Sense::hover());
                let p = ui.painter();
                p.rect_filled(r, 7.0, theme::FIELD);
                p.rect_stroke(
                    r,
                    7.0,
                    Stroke::new(1.0, theme::line()),
                    egui::StrokeKind::Inside,
                );
                let mut x = r.left() + 8.0;
                if let Some(dc) = dot {
                    fx::dot(p, pos2(x + 3.0, r.center().y), 3.0, dc);
                    x += 12.0;
                } else {
                    Icon::Gamepad.paint(p, pos2(x + 5.0, r.center().y), 12.0, TEXT2);
                    x += 16.0;
                }
                let tr = Rect::from_min_max(
                    pos2(x, r.top()),
                    pos2((r.right() - 6.0).max(x + 12.0), r.bottom()),
                );
                let mut job =
                    egui::text::LayoutJob::simple_singleline(label.clone(), theme::font(11.5), col);
                job.wrap = egui::text::TextWrapping::truncate_at_width(tr.width());
                let g = p.layout_job(job);
                p.with_clip_rect(tr).galley(
                    pos2(tr.left(), r.center().y - g.size().y / 2.0),
                    g,
                    col,
                );
                rresp.on_hover_text(&label);

                if show_up && mini_btn(ui, "↑", TEXT2) {
                    swap_ports = Some((port_i, port_i - 1));
                }
                if show_down && mini_btn(ui, "↓", TEXT2) {
                    swap_ports = Some((port_i, port_i + 1));
                }
                if mini_btn(ui, "×", TEXT3) {
                    remove_port = Some(port_i);
                }
            });
            ui.add_space(2.0);
        }
        if let Some((a, b)) = swap_ports {
            profiles[idx].pads.swap(a, b);
            profiles[idx].mode = InstanceInputMode::Custom;
            changed = true;
        }
        if let Some(rm) = remove_port {
            profiles[idx].pads.remove(rm);
            profiles[idx].mode = InstanceInputMode::Custom;
            changed = true;
        }
        if profiles[idx].pads.len() < MAX_PADS_PER_INSTANCE
            && mini_btn(ui, &format!("+ {}", t!("input_stage.add_pad")), ACCENT_HI)
        {
            profiles[idx].pads.push(PadPortBinding::AnyPad);
            profiles[idx].mode = InstanceInputMode::Custom;
            changed = true;
        }
    });

    // Click-to-assign or drag-and-drop onto this instance card.
    // Only capture clicks over the full card while click-to-assign (`selected.is_some()`)
    // is active; otherwise use `Sense::hover()` so child buttons/slots receive clicks.
    let card_rect = resp.response.rect;
    let top_hi = Rect::from_min_size(
        card_rect.min + vec2(12.0, 1.0),
        vec2((card_rect.width() - 24.0).max(0.0), 1.0),
    );
    ui.painter()
        .rect_filled(top_hi, 0.5, Color32::from_white_alpha(18));
    #[cfg(test)]
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::unique(("stage-card-rect", idx)), card_rect));
    let drop_sense = if selected.is_some() {
        Sense::click()
    } else {
        Sense::hover()
    };
    let mut drop_resp = ui.interact(
        card_rect,
        ui.make_persistent_id(("stage-card-drop", idx)),
        drop_sense,
    );
    if selected.is_some() {
        drop_resp = drop_resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    }
    if let Some(payload) = drop_resp.dnd_release_payload::<StageDevice>() {
        assign_device_to_instance(profiles, idx, &payload);
        let (tok, lbl) = payload.name_entry();
        saved_names.insert(tok, lbl);
        changed = true;
    } else if drop_resp.clicked()
        && let Some(sel) = selected
    {
        assign_device_to_instance(profiles, idx, sel);
        let (tok, lbl) = sel.name_entry();
        saved_names.insert(tok, lbl);
        changed = true;
    }
    if drop_resp.dnd_hover_payload::<StageDevice>().is_some()
        || (selected.is_some() && drop_resp.hovered())
    {
        ui.painter().rect_stroke(
            card_rect,
            12.0,
            Stroke::new(2.0, accent),
            egui::StrokeKind::Inside,
        );
    }

    changed
}

enum SlotAction {
    Click,
    Clear,
}

fn draw_slot_row(
    ui: &mut egui::Ui,
    icon: Icon,
    label: &str,
    color: Color32,
    show_clear: bool,
) -> Option<SlotAction> {
    let mut act = None;
    ui.horizontal(|ui| {
        let clear_w = if show_clear {
            mini_btn_width(ui, "×") + ui.spacing().item_spacing.x
        } else {
            0.0
        };
        let row_w = (ui.available_width() - clear_w).max(60.0);
        let (r, resp) = ui.allocate_exact_size(vec2(row_w, 24.0), Sense::click());
        let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
        let hot = theme::anim(
            ui.ctx(),
            resp.id.with("hot"),
            resp.hovered() || widgets::is_focused(&resp),
        );
        let p = ui.painter();
        p.rect_filled(r, 7.0, theme::mix(theme::FIELD, theme::CARD_HI, hot));
        let top_hi = Rect::from_min_size(
            r.min + vec2(7.0, 1.0),
            vec2((r.width() - 14.0).max(0.0), 1.0),
        );
        p.rect_filled(
            top_hi,
            0.5,
            Color32::from_white_alpha((8.0 + 12.0 * hot) as u8),
        );
        p.rect_stroke(
            r,
            7.0,
            Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), hot)),
            egui::StrokeKind::Inside,
        );
        icon.paint(p, pos2(r.left() + 13.0, r.center().y), 12.5, color);
        let tr = Rect::from_min_max(
            pos2(r.left() + 26.0, r.top()),
            pos2((r.right() - 6.0).max(r.left() + 38.0), r.bottom()),
        );
        let mut job =
            egui::text::LayoutJob::simple_singleline(label.to_string(), theme::font(11.5), color);
        job.wrap = egui::text::TextWrapping::truncate_at_width(tr.width());
        let g = p.layout_job(job);
        p.with_clip_rect(tr)
            .galley(pos2(tr.left(), r.center().y - g.size().y / 2.0), g, color);
        widgets::ring(ui, &resp, 7.0);
        if resp.clicked() {
            act = Some(SlotAction::Click);
        }
        resp.on_hover_text(label);
        if show_clear && mini_btn(ui, "×", TEXT3) {
            act = Some(SlotAction::Clear);
        }
    });
    act
}

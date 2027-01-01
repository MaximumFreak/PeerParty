//! Input Stage right-column player instance cards and device slot rows.

use std::collections::HashMap;

use eframe::egui::{self, Align2, Color32, CornerRadius, Margin, Rect, Sense, Stroke, pos2, vec2};
use peerparty_input::stage::{StageDevice, assign_device_to_instance};
use peerparty_protocol::input_shm::MAX_PADS_PER_INSTANCE;
use peerparty_ui_kit::input_stage::{kbm_label, paint_truncated_text};

use super::state::InputStage;
use super::ui_helpers::{mini_btn, mini_btn_width};
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_input::pad::DeviceInfo;
use peerparty_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding,
};
use peerparty_rt::store::GameOptions;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3, WARN};
use peerparty_ui_kit::{fx, widgets};

pub(super) struct InstanceCardsArgs<'a> {
    pub cards_w: f32,
    pub body_h: f32,
    pub stage: &'a mut InputStage,
    pub o: &'a mut GameOptions,
    pub count: usize,
    pub player_names: &'a [String],
    pub pads: &'a [DeviceInfo],
    pub kbm: &'a [KbmDeviceInfo],
    pub profiles: &'a mut [InstanceInputs],
    pub changed: &'a mut bool,
}

struct InstanceCardArgs<'a> {
    idx: usize,
    width: f32,
    player_name: &'a str,
    profiles: &'a mut [InstanceInputs],
    selected: Option<&'a StageDevice>,
    wizard_focus: bool,
    kbm: &'a [KbmDeviceInfo],
    pads: &'a [DeviceInfo],
    saved_names: &'a mut HashMap<String, String>,
}

pub(super) fn draw_instance_cards_column(ui: &mut egui::Ui, args: InstanceCardsArgs<'_>) {
    let InstanceCardsArgs {
        cards_w,
        body_h,
        stage,
        o,
        count,
        player_names,
        pads,
        kbm,
        profiles,
        changed,
    } = args;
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
                                        let pname: std::borrow::Cow<'_, str> =
                                            match player_names.get(idx) {
                                                Some(s) => std::borrow::Cow::Borrowed(s.as_str()),
                                                None => std::borrow::Cow::Owned(t!(
                                                    "game.input_player",
                                                    n = idx + 1
                                                )),
                                            };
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
                                                    InstanceCardArgs {
                                                        idx,
                                                        width: card_w,
                                                        player_name: &pname,
                                                        profiles,
                                                        selected: stage.selected.as_ref(),
                                                        wizard_focus: wiz_focus,
                                                        kbm,
                                                        pads,
                                                        saved_names: &mut o.split_input_names,
                                                    },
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
fn draw_instance_card(ui: &mut egui::Ui, args: InstanceCardArgs<'_>) -> bool {
    let InstanceCardArgs {
        idx,
        width,
        player_name,
        profiles,
        selected,
        wizard_focus,
        kbm,
        pads,
        saved_names,
    } = args;
    let mut changed = false;
    let accent = crate::input_widgets::player_color(idx);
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

        let Some(profile) = profiles.get_mut(idx) else {
            return;
        };
        changed |= draw_card_header(ui, idx, inner_w, player_name, accent, profile);
        ui.add_space(6.0);

        if profile.mode == InstanceInputMode::WatchOnly {
            ui.label(
                egui::RichText::new(t!("input_stage.watch_only"))
                    .size(12.0)
                    .color(TEXT3),
            );
            return;
        }

        changed |= draw_kbm_slots(ui, profile, accent, kbm, saved_names);
        ui.add_space(5.0);
        changed |= draw_pad_ports(ui, profile, pads, saved_names);
    });

    changed |= handle_card_drop_and_select(
        ui,
        resp.response.rect,
        idx,
        accent,
        profiles,
        selected,
        saved_names,
    );
    changed
}

fn draw_card_header(
    ui: &mut egui::Ui,
    idx: usize,
    inner_w: f32,
    player_name: &str,
    accent: Color32,
    profile: &mut InstanceInputs,
) -> bool {
    let mut changed = false;
    let sx = ui.spacing().item_spacing.x;
    let show_reset = !profile.is_auto();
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
        const PLAYER_LABELS: [&str; 16] = [
            "P1", "P2", "P3", "P4", "P5", "P6", "P7", "P8", "P9", "P10", "P11", "P12", "P13",
            "P14", "P15", "P16",
        ];
        let p_lbl: std::borrow::Cow<'static, str> = PLAYER_LABELS.get(idx).copied().map_or_else(
            || std::borrow::Cow::Owned(format!("P{}", idx + 1)),
            std::borrow::Cow::Borrowed,
        );
        ui.painter().text(
            pr.center(),
            Align2::CENTER_CENTER,
            p_lbl.as_ref(),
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
                *profile = InstanceInputs::auto();
                changed = true;
            }
            let watch = profile.mode == InstanceInputMode::WatchOnly;
            if mini_btn(
                ui,
                t!("input_stage.watch_only"),
                if watch { WARN } else { TEXT3 },
            ) {
                profile.mode = if watch {
                    InstanceInputMode::Custom
                } else {
                    InstanceInputMode::WatchOnly
                };
                changed = true;
            }
        });
    });
    changed
}

fn draw_kbm_slots(
    ui: &mut egui::Ui,
    profile: &mut InstanceInputs,
    accent: Color32,
    kbm: &[KbmDeviceInfo],
    saved_names: &HashMap<String, String>,
) -> bool {
    let mut changed = false;
    if draw_kbm_slot(
        ui,
        KbmKind::Keyboard,
        &mut profile.keyboard,
        accent,
        kbm,
        saved_names,
    ) {
        profile.mode = InstanceInputMode::Custom;
        changed = true;
    }
    ui.add_space(3.0);
    if draw_kbm_slot(
        ui,
        KbmKind::Mouse,
        &mut profile.mouse,
        accent,
        kbm,
        saved_names,
    ) {
        profile.mode = InstanceInputMode::Custom;
        changed = true;
    }
    changed
}

fn draw_kbm_slot(
    ui: &mut egui::Ui,
    kind: KbmKind,
    binding: &mut KbmDeviceBinding,
    accent: Color32,
    kbm: &[KbmDeviceInfo],
    saved_names: &HashMap<String, String>,
) -> bool {
    let (icon, shared_lbl, none_lbl) = match kind {
        KbmKind::Keyboard => (
            Icon::Keyboard,
            t!("input_stage.kb_shared"),
            t!("input_stage.kb_none"),
        ),
        KbmKind::Mouse => (
            Icon::Mouse,
            t!("input_stage.mouse_shared"),
            t!("input_stage.mouse_none"),
        ),
    };
    let (text, col, pinned) = match *binding {
        KbmDeviceBinding::Pinned(key) => (kbm_label(key, kind, kbm, saved_names), accent, true),
        KbmDeviceBinding::Shared => (shared_lbl.to_string(), TEXT2, false),
        KbmDeviceBinding::None => (none_lbl.to_string(), TEXT3, false),
    };
    let Some(act) = draw_slot_row(ui, icon, &text, col, pinned) else {
        return false;
    };
    *binding = match act {
        SlotAction::Click => match *binding {
            KbmDeviceBinding::None => KbmDeviceBinding::Shared,
            KbmDeviceBinding::Shared | KbmDeviceBinding::Pinned(_) => KbmDeviceBinding::None,
        },
        SlotAction::Clear => KbmDeviceBinding::None,
    };
    true
}

fn pad_port_display(
    port_i: usize,
    binding: PadPortBinding,
    pads: &[DeviceInfo],
    saved_names: &HashMap<String, String>,
) -> (String, Color32, Option<Color32>) {
    match binding {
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
                    let saved = saved_names.get(&tok).map_or(tok.as_str(), String::as_str);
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
    }
}

fn draw_pad_ports(
    ui: &mut egui::Ui,
    profile: &mut InstanceInputs,
    pads: &[DeviceInfo],
    saved_names: &HashMap<String, String>,
) -> bool {
    let mut changed = false;
    let mut remove_port: Option<usize> = None;
    let mut swap_ports: Option<(usize, usize)> = None;
    let pad_len = profile.pads.len();
    for (port_i, &binding) in profile.pads.iter().enumerate() {
        let (label, col, dot) = pad_port_display(port_i, binding, pads, saved_names);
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
            paint_truncated_text(p, tr, &label, theme::font(11.5), col);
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
        profile.pads.swap(a, b);
        profile.mode = InstanceInputMode::Custom;
        changed = true;
    }
    if let Some(rm) = remove_port {
        profile.pads.remove(rm);
        profile.mode = InstanceInputMode::Custom;
        changed = true;
    }
    if profile.pads.len() < MAX_PADS_PER_INSTANCE
        && mini_btn(ui, &format!("+ {}", t!("input_stage.add_pad")), ACCENT_HI)
    {
        profile.pads.push(PadPortBinding::AnyPad);
        profile.mode = InstanceInputMode::Custom;
        changed = true;
    }
    changed
}

fn handle_card_drop_and_select(
    ui: &mut egui::Ui,
    card_rect: Rect,
    idx: usize,
    accent: Color32,
    profiles: &mut [InstanceInputs],
    selected: Option<&StageDevice>,
    saved_names: &mut HashMap<String, String>,
) -> bool {
    let mut changed = false;
    fx::paint_top_hairline(ui.painter(), card_rect, 12.0, 18);
    #[cfg(test)]
    ui.ctx()
        .data_mut(|d| d.insert_temp(egui::Id::unique(("stage-card-rect", idx)), card_rect));
    // Only capture clicks over the full card while click-to-assign (`selected.is_some()`)
    // is active; otherwise use `Sense::hover()` so child buttons/slots receive clicks.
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
        fx::paint_top_hairline(p, r, 7.0, (8.0 + 12.0 * hot) as u8);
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
        paint_truncated_text(p, tr, label, theme::font(11.5), color);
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

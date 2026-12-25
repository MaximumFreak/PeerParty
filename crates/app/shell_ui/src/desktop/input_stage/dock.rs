//! Input Stage left hardware dock, Touch-to-Identify pills, live monitor, and drag ghost.

use eframe::egui::{self, Color32, CornerRadius, Margin, Rect, Sense, Stroke, vec2};
use peerparty_input::stage::{StageDevice, assign_device_to_instance, multi_mouse_in};
use peerparty_ui_kit::input_stage::{
    QuickAssignPillDraw, kbm_activity_sub_badge, layout_quick_assign_pills, owner_of_device,
    paint_quick_assign_pill, stage_device_icon_and_label,
};

use super::state::InputStage;
use crate::desktop::widgets;
use crate::input_widgets::{
    DeviceCardBody, device_card_tooltip, draw_device_section_header, kbm_section_meta,
    paint_device_card_body, player_color, stage_device_for_kbm, stage_device_for_pad,
};
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_input::pad::DeviceInfo;
use peerparty_rt::launch_types::InstanceInputs;
use peerparty_rt::store::GameOptions;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT_HI, TEXT, TEXT2, TEXT3};

pub(super) struct HardwareDockArgs<'a> {
    pub dock_w: f32,
    pub body_h: f32,
    pub stage: &'a mut InputStage,
    pub o: &'a mut GameOptions,
    pub count: usize,
    pub pads: &'a [DeviceInfo],
    pub kbm: &'a [KbmDeviceInfo],
    pub profiles: &'a mut [InstanceInputs],
    pub changed: &'a mut bool,
}

struct DockKbmArgs<'a> {
    kind: KbmKind,
    stage: &'a mut InputStage,
    o: &'a mut GameOptions,
    count: usize,
    kbm: &'a [KbmDeviceInfo],
    profiles: &'a mut [InstanceInputs],
    changed: &'a mut bool,
}

struct DockDeviceArgs<'a> {
    icon: Icon,
    label: &'a str,
    badge: &'a str,
    active: bool,
    owner: Option<(usize, Option<usize>)>,
    selected: bool,
    player_count: usize,
    payload: &'a StageDevice,
}

pub(super) fn draw_hardware_dock_column(ui: &mut egui::Ui, args: HardwareDockArgs<'_>) {
    let HardwareDockArgs {
        dock_w,
        body_h,
        stage,
        o,
        count,
        pads,
        kbm,
        profiles,
        changed,
    } = args;
    ui.allocate_ui_with_layout(
        vec2(dock_w, body_h),
        egui::Layout::top_down(egui::Align::Min),
        |ui| {
            egui::Frame::new()
                .fill(theme::BG)
                .stroke(Stroke::new(1.0, theme::line()))
                .corner_radius(CornerRadius::same(12))
                .inner_margin(Margin::same(10))
                .show(ui, |ui| {
                    ui.set_min_width((dock_w - 20.0).max(160.0));
                    ui.set_min_height((body_h - 20.0).max(80.0));
                    ui.label(
                        egui::RichText::new(t!("input_stage.dock_title"))
                            .font(theme::strong(13.5))
                            .color(TEXT),
                    );
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(t!("input_stage.select_hint"))
                                .size(11.0)
                                .color(TEXT3),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    // Keep default ScrollSource on the device dock so dragging device pills
                    // onto player cards never fights vertical list scrolling.
                    egui::ScrollArea::vertical()
                        .id_salt("input-stage-dock")
                        .auto_shrink([false, false])
                        .scroll_bar_visibility(
                            egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded,
                        )
                        .show(ui, |ui| {
                            egui::Frame::new()
                                .inner_margin(Margin {
                                    left: 0,
                                    right: 6,
                                    top: 0,
                                    bottom: 0,
                                })
                                .show(ui, |ui| {
                                    draw_dock_kbm_section(
                                        ui,
                                        DockKbmArgs {
                                            kind: KbmKind::Keyboard,
                                            stage,
                                            o,
                                            count,
                                            kbm,
                                            profiles,
                                            changed,
                                        },
                                    );
                                    ui.add_space(8.0);
                                    draw_dock_kbm_section(
                                        ui,
                                        DockKbmArgs {
                                            kind: KbmKind::Mouse,
                                            stage,
                                            o,
                                            count,
                                            kbm,
                                            profiles,
                                            changed,
                                        },
                                    );
                                    ui.add_space(8.0);
                                    draw_device_section_header(
                                        ui,
                                        None,
                                        t!("input_stage.sec_controllers"),
                                        None,
                                    );
                                    if pads.is_empty() {
                                        ui.label(
                                            egui::RichText::new(t!("input_stage.none"))
                                                .size(11.5)
                                                .color(TEXT3),
                                        );
                                    } else {
                                        for dev in pads {
                                            let Some(sd) = stage_device_for_pad(dev) else {
                                                continue;
                                            };
                                            let owner = owner_of_device(profiles, &sd);
                                            if let Some(assign_to) = draw_dock_device(
                                                ui,
                                                DockDeviceArgs {
                                                    icon: Icon::Gamepad,
                                                    label: &dev.label,
                                                    badge: &dev.badge,
                                                    active: dev.active,
                                                    owner,
                                                    selected: stage.selected.as_ref() == Some(&sd),
                                                    player_count: count,
                                                    payload: &sd,
                                                },
                                            ) {
                                                if let Some(target) = assign_to {
                                                    assign_device_to_instance(
                                                        profiles, target, &sd,
                                                    );
                                                    o.remember_input_name(&dev.id, &dev.label);
                                                    stage.selected = None;
                                                    *changed = true;
                                                } else {
                                                    stage.selected =
                                                        if stage.selected.as_ref() == Some(&sd) {
                                                            None
                                                        } else {
                                                            Some(sd)
                                                        };
                                                }
                                            }
                                        }
                                    }
                                });
                        });
                });
        },
    );
}

fn draw_dock_kbm_section(ui: &mut egui::Ui, args: DockKbmArgs<'_>) {
    let DockKbmArgs {
        kind,
        stage,
        o,
        count,
        kbm,
        profiles,
        changed,
    } = args;
    let (icon, title) = kbm_section_meta(kind);
    draw_device_section_header(ui, None, title, None);
    let devs: Vec<&KbmDeviceInfo> = kbm.iter().filter(|d| d.kind == kind).collect();
    if devs.is_empty() {
        ui.label(
            egui::RichText::new(t!("input_stage.none"))
                .size(11.5)
                .color(TEXT3),
        );
        return;
    }
    for dev in devs {
        let sd = stage_device_for_kbm(dev);
        let owner = owner_of_device(profiles, &sd);
        let sub_badge = kbm_activity_sub_badge(dev);
        if let Some(assign_to) = draw_dock_device(
            ui,
            DockDeviceArgs {
                icon,
                label: &dev.label,
                badge: &sub_badge,
                active: dev.active,
                owner,
                selected: stage.selected.as_ref() == Some(&sd),
                player_count: count,
                payload: &sd,
            },
        ) {
            if let Some(target) = assign_to {
                assign_device_to_instance(profiles, target, &sd);
                let (tok, lbl) = sd.name_entry();
                o.remember_input_name(&tok, &lbl);
                stage.selected = None;
                *changed = true;
            } else {
                stage.selected = if stage.selected.as_ref() == Some(&sd) {
                    None
                } else {
                    Some(sd)
                };
            }
        }
    }
}

pub(super) fn draw_live_monitor_drawer(
    ui: &mut egui::Ui,
    profiles: &[InstanceInputs],
    kbm: &[KbmDeviceInfo],
    pads: &[DeviceInfo],
) {
    ui.add_space(8.0);
    let cursor_mode = if multi_mouse_in(profiles) {
        t!("input_stage.cursor_multi")
    } else {
        t!("input_stage.cursor_hw")
    };
    let mon_out = egui::Frame::new()
        .fill(theme::FIELD)
        .stroke(Stroke::new(1.0, theme::line()))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(12, 8))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    egui::RichText::new(t!("input_stage.monitor"))
                        .font(theme::strong(12.0))
                        .color(TEXT),
                );
                peerparty_ui_kit::shell_chrome::top_bar_divider_h(ui, 14.0);
                ui.label(egui::RichText::new(cursor_mode).size(11.5).color(ACCENT_HI));
                peerparty_ui_kit::shell_chrome::top_bar_divider_h(ui, 14.0);
                let kb_n = kbm.iter().filter(|d| d.kind == KbmKind::Keyboard).count();
                let ms_n = kbm.iter().filter(|d| d.kind == KbmKind::Mouse).count();
                let counts = format!(
                    "{} · {} · {}",
                    t!("game.input_kb_count", n = kb_n),
                    t!("game.input_mouse_count", n = ms_n),
                    t!("game.input_pad_count", n = pads.len()),
                );
                ui.label(egui::RichText::new(counts).size(11.5).color(TEXT2));
            });
            ui.add_space(4.0);
            widgets::vscroll()
                .id_salt("input-stage-monitor-tokens")
                .max_height(52.0)
                .show(ui, |ui| {
                    ui.horizontal_wrapped(|ui| {
                        for (i, prof) in profiles.iter().enumerate() {
                            let col = player_color(i);
                            ui.label(
                                egui::RichText::new(format!("P{}: {}", i + 1, prof.to_token()))
                                    .size(11.0)
                                    .color(col),
                            );
                            ui.add_space(8.0);
                        }
                    });
                });
        });
    let mr = mon_out.response.rect;
    let mhi = Rect::from_min_size(
        mr.min + vec2(10.0, 1.0),
        vec2((mr.width() - 20.0).max(0.0), 1.0),
    );
    ui.painter()
        .rect_filled(mhi, 0.5, Color32::from_white_alpha(16));
}

pub(super) fn draw_drag_ghost_pill(ctx: &egui::Context) {
    if let Some(drag_dev) = egui::DragAndDrop::payload::<StageDevice>(ctx)
        && let Some(pos) = ctx.pointer_hover_pos()
    {
        let (icon, label) = stage_device_icon_and_label(drag_dev.as_ref());
        egui::Area::new(egui::Id::unique("input-stage-drag-ghost"))
            .order(egui::Order::Tooltip)
            .constrain(true)
            .interactable(false)
            .fixed_pos(pos + vec2(14.0, 14.0))
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(theme::CARD_HI)
                    .stroke(Stroke::new(1.2, ACCENT_HI))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            let (ir, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
                            icon.paint(ui.painter(), ir.center(), 13.0, ACCENT_HI);
                            ui.label(
                                egui::RichText::new(label)
                                    .font(theme::strong(12.0))
                                    .color(TEXT),
                            );
                        });
                    });
            });
    }
}

/// Renders one live device pill on the Left Dock with Touch-to-Identify glow, owner badge,
/// drag-and-drop payload, and 1-click quick-assign `P1..PN` pills.
/// Returns `Some(Some(target))` if a quick-assign player pill was clicked, `Some(None)` if
/// the device itself was clicked (toggle select), or `None` otherwise.
fn draw_dock_device(ui: &mut egui::Ui, args: DockDeviceArgs<'_>) -> Option<Option<usize>> {
    let DockDeviceArgs {
        icon,
        label,
        badge,
        active,
        owner,
        selected,
        player_count,
        payload,
    } = args;
    let mut result = None;
    let w = ui.available_width();
    let row_h = 48.0;
    let id = ui.make_persistent_id(("stage-dev", payload.name_entry().0));
    let (rect, resp) = ui.allocate_exact_size(vec2(w, row_h), Sense::click_and_drag());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    if resp.dragged() {
        egui::DragAndDrop::set_payload(ui.ctx(), payload.clone());
    }
    let hot = theme::anim(
        ui.ctx(),
        id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp) || selected,
    );

    // Quick-assign P1..PN mini-buttons at bottom-right.
    let pills = layout_quick_assign_pills(rect, player_count, true);

    let sub = if active {
        format!("● {} · {badge}", t!("input_stage.active"))
    } else {
        badge.to_string()
    };
    paint_device_card_body(
        ui,
        rect,
        &DeviceCardBody {
            icon,
            label,
            sub_text: &sub,
            active,
            owner,
            selected,
            dimmed: false,
            hot,
            pills_left: pills.pills_left,
            show_grip: false,
            pulse_active_dot: false,
            active_border_w: 1.4,
        },
    );

    let mut pill_clicked = false;
    for (i, pr) in pills.rects {
        let presp = ui
            .interact(pr, id.with(("p", i)), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand);
        let pcol = player_color(i);
        let is_owner = owner.is_some_and(|(o, _)| o == i);
        let phot = theme::anim(
            ui.ctx(),
            id.with(("phot", i)),
            presp.hovered() || widgets::is_focused(&presp),
        );
        paint_quick_assign_pill(
            ui.painter(),
            pr,
            QuickAssignPillDraw {
                player_idx: i,
                player_col: pcol,
                is_owner,
                hot: phot,
                font_size: pills.pill_font,
                radius: 4.0,
                stroke_owner: false,
            },
        );
        widgets::ring(ui, &presp, 4.0);
        if presp.clicked() {
            result = Some(Some(i));
            pill_clicked = true;
        }
        presp.on_hover_text(t!("game.input_player", n = i + 1));
    }

    widgets::ring(ui, &resp, 9.0);
    if !pill_clicked && resp.clicked() {
        result = Some(None);
    }
    resp.on_hover_text(device_card_tooltip(label, badge));
    ui.add_space(4.0);
    result
}

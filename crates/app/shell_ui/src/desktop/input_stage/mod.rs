//! The visual "Input Stage" modal: live hardware dock (Keyboards, Mice, Controllers) with
//! Touch-to-Identify activity glow, color-coded instance cards supporting completely
//! independent Keyboard & Mouse assignment (including splitting a keyboard and mouse across
//! different instances), stacked 0..=8 controller ports per instance, quick presets, a
//! "Press to Assign All" guided wizard, and an expandable Live Input Monitor.

mod cards;
mod dock;
mod state;

use std::collections::HashMap;
use std::time::Duration;

use eframe::egui::{self, Color32, CornerRadius, Margin, Rect, Sense, Stroke, pos2, vec2};

use super::{fx, widgets};
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_input::pad::DeviceInfo;
use peerparty_layout::PLAYER_COLORS;
use peerparty_rt::launch_types::{InstanceInputs, SplitScreen};
use peerparty_rt::store::GameOptions;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2};

#[cfg(test)]
use peerparty_input::stage::{
    StageDevice, assign_device_to_instance, multi_mouse_in, unassign_device_from_instance,
};
use peerparty_input::stage::{
    apply_preset_pads_only, apply_preset_split_kbm, apply_preset_two_pads,
};
pub use state::{InputStage, profile_chips};

use cards::draw_instance_cards_column;
use dock::{draw_drag_ghost_pill, draw_hardware_dock_column, draw_live_monitor_drawer};
use state::{StagePhase, WizardState, step_guided_wizard};

/// Renders the Input Stage modal over the launcher window. Returns `(closed, changed)`.
pub fn show_modal(
    ctx: &egui::Context,
    stage: &mut InputStage,
    o: &mut GameOptions,
    player_names: &[String],
    pads: &[DeviceInfo],
    active_pad: Option<&DeviceInfo>,
    kbm: &[KbmDeviceInfo],
) -> (bool, bool) {
    let count = usize::from(o.players.clamp(2, SplitScreen::MAX_INSTANCES as u8)).max(stage.count);
    let mut profiles: Vec<InstanceInputs> = (0..count).map(|i| o.split_profile(i)).collect();
    let mut changed = false;
    let mut closed = false;

    // Poll smoothly while modal is open so Touch-to-Identify activity glows in real time.
    ctx.request_repaint_after(Duration::from_millis(50));

    let closing = stage.is_closing();
    let esc_pressed = !closing && ctx.input(|i| i.key_pressed(egui::Key::Escape));
    if esc_pressed {
        if stage.wizard.is_some() {
            stage.wizard = None;
        } else if stage.selected.is_some() {
            stage.selected = None;
        } else {
            closed = true;
        }
    }
    let mut wizard_ui_acted = esc_pressed;
    let mut wizard_banner_hovered = false;

    let ease = match stage.phase {
        StagePhase::Closing { at } => {
            if theme::effects() {
                let t = (at.elapsed().as_secs_f32() / 0.11).clamp(0.0, 1.0);
                if t >= 1.0 {
                    ctx.request_repaint();
                    return (true, false);
                }
                ctx.request_repaint();
                (1.0 - t).powi(3)
            } else {
                ctx.request_repaint();
                return (true, false);
            }
        }
        StagePhase::Open { opened_at } => {
            if theme::effects() {
                let t = (opened_at.elapsed().as_secs_f32() / 0.14).clamp(0.0, 1.0);
                if t < 1.0 {
                    ctx.request_repaint();
                }
                1.0 - (1.0 - t).powi(3)
            } else {
                1.0
            }
        }
    };

    let screen = ctx.content_rect();
    // Dimmed backdrop covering the launcher window.
    let backdrop = egui::Area::new(egui::Id::unique("input-stage-backdrop"))
        .order(egui::Order::Middle)
        .interactable(!closing)
        .fixed_pos(screen.min)
        .show(ctx, |ui| {
            let (rect, resp) = ui.allocate_exact_size(screen.size(), Sense::click());
            ui.painter()
                .rect_filled(rect, 0.0, Color32::from_black_alpha((175.0 * ease) as u8));
            if resp.clicked() {
                closed = true;
            }
        });
    let _ = backdrop;

    let modal_w = (screen.width() - 32.0).clamp(320.0, 1080.0);
    let modal_h = (screen.height() - 32.0).clamp(320.0, 720.0);
    let y_glide = if theme::effects() {
        (1.0 - ease) * if closing { 6.0 } else { 8.0 }
    } else {
        0.0
    };
    let modal_rect =
        Rect::from_center_size(screen.center() + vec2(0.0, y_glide), vec2(modal_w, modal_h));

    egui::Area::new(egui::Id::unique("input-stage-modal"))
        .order(egui::Order::Foreground)
        .interactable(!closing)
        .fixed_pos(modal_rect.min)
        .show(ctx, |ui| {
            ui.multiply_opacity(ease);
            let p = ui.painter();
            fx::shadow(p, modal_rect, 16.0, 36, 12, 160);
            ui.set_clip_rect(modal_rect);
            let p = ui.painter();
            p.rect_filled(modal_rect, 16.0, theme::SURFACE);
            let top_hi = Rect::from_min_size(
                modal_rect.min + vec2(16.0, 1.0),
                vec2((modal_rect.width() - 32.0).max(0.0), 1.0),
            );
            p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(28));
            p.rect_stroke(
                modal_rect,
                16.0,
                Stroke::new(1.0, theme::line_strong()),
                egui::StrokeKind::Inside,
            );

            let frame = egui::Frame::new().inner_margin(Margin::same(18));
            ui.scope_builder(egui::UiBuilder::new().max_rect(modal_rect), |ui| {
                frame.show(ui, |ui| {
                    peerparty_ui_kit::nav::scope_trapped(ui, "modal-input-stage", |ui| {
                        draw_modal_header_and_presets(
                            ui,
                            stage,
                            state::ModalHeaderArgs {
                                opts: o,
                                count,
                                kbm,
                                profiles: &mut profiles,
                                changed: &mut changed,
                                closed: &mut closed,
                                wizard_ui_acted: &mut wizard_ui_acted,
                            },
                        );
                        wizard_banner_hovered = draw_wizard_or_selection_banner(
                            ui,
                            ctx,
                            stage,
                            count,
                            kbm,
                            &mut wizard_ui_acted,
                        );

                        ui.add_space(8.0);

                        // Reserve space for optional live monitor drawer at the bottom without
                        // ever pushing the body or drawer past the modal's bottom edge.
                        let avail_h = ui.available_height();
                        let monitor_reserve = if stage.show_monitor { 114.0 } else { 0.0 };
                        let body_h = (avail_h - monitor_reserve).max(120.0).min(avail_h);

                        ui.allocate_ui_with_layout(
                            vec2(ui.available_width(), body_h),
                            egui::Layout::left_to_right(egui::Align::Min),
                            |ui| {
                                let gap_cols = 12.0;
                                let total_w = ui.available_width();
                                let dock_w = (total_w * 0.34)
                                    .clamp(160.0, 300.0)
                                    .min(((total_w - gap_cols) * 0.45).max(120.0));
                                let cards_w = (total_w - dock_w - gap_cols).max(120.0);
                                ui.spacing_mut().item_spacing.x = 0.0;
                                draw_hardware_dock_column(
                                    ui,
                                    dock::HardwareDockArgs {
                                        dock_w,
                                        body_h,
                                        stage,
                                        o,
                                        count,
                                        pads,
                                        kbm,
                                        profiles: &mut profiles,
                                        changed: &mut changed,
                                    },
                                );
                                ui.add_space(gap_cols);
                                draw_instance_cards_column(
                                    ui,
                                    cards::InstanceCardsArgs {
                                        cards_w,
                                        body_h,
                                        stage,
                                        o,
                                        count,
                                        player_names,
                                        pads,
                                        kbm,
                                        profiles: &mut profiles,
                                        changed: &mut changed,
                                    },
                                );
                            },
                        );

                        if stage.show_monitor {
                            draw_live_monitor_drawer(ui, &profiles, kbm, pads);
                        }
                    });
                });
            });
        });

    // Floating drag-and-drop ghost pill under the cursor while dragging a device.
    draw_drag_ghost_pill(ctx);

    // Step the "Press to Assign All" guided wizard after modal controls so clicking
    // Next/Cancel or pressing Escape never accidentally pins that mouse/keyboard.
    if !closing {
        step_guided_wizard(
            stage,
            state::GuidedWizardStepArgs {
                o,
                kbm,
                active_pad,
                wizard_ui_acted,
                wizard_banner_hovered,
                closed,
                profiles: &mut profiles,
                changed: &mut changed,
            },
        );
    }

    if changed {
        for (i, prof) in profiles.iter().enumerate() {
            o.set_split_profile(i, prof);
        }
    }
    if closed && !closing && theme::effects() {
        stage.begin_close();
        ctx.request_repaint();
        return (false, changed);
    }
    (closed, changed)
}

fn draw_modal_header_and_presets(
    ui: &mut egui::Ui,
    stage: &mut InputStage,
    args: state::ModalHeaderArgs<'_>,
) {
    let state::ModalHeaderArgs {
        opts: o,
        count,
        kbm,
        profiles,
        changed,
        closed,
        wizard_ui_acted,
    } = args;
    let full_title = format!("{} — {}", t!("input_stage.title"), stage.game_name);
    let spacing_x = ui.spacing().item_spacing.x;
    let right_btns_w = button_width(ui, true, t!("input_stage.done"))
        + button_width(ui, true, t!("input_stage.monitor"))
        + spacing_x * 2.0
        + 8.0;
    let title_w = (ui.available_width() - 32.0 - 6.0 - spacing_x * 2.0 - right_btns_w).max(140.0);
    ui.horizontal(|ui| {
        let (ir, _) = ui.allocate_exact_size(vec2(32.0, 32.0), Sense::hover());
        ui.painter()
            .rect_filled(ir, 9.0, ACCENT.gamma_multiply(0.16));
        Icon::Sliders.paint(ui.painter(), ir.center(), 16.0, ACCENT_HI);
        ui.add_space(6.0);
        ui.vertical(|ui| {
            ui.set_width(title_w);
            ui.set_max_width(title_w);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(&full_title)
                        .font(theme::strong(17.0))
                        .color(TEXT),
                )
                .truncate(),
            )
            .on_hover_text(&full_title);
            ui.add(
                egui::Label::new(
                    egui::RichText::new(t!("input_stage.sub"))
                        .size(12.0)
                        .color(TEXT2),
                )
                .wrap(),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let done_resp = widgets::button(
                ui,
                Some(Icon::Check),
                t!("input_stage.done"),
                widgets::Kind::Primary,
            );
            if std::mem::take(&mut stage.focus_first) && widgets::nav_mode() {
                done_resp.request_focus();
            }
            if done_resp.clicked() {
                *closed = true;
            }
            if widgets::button(
                ui,
                Some(Icon::Info),
                t!("input_stage.monitor"),
                if stage.show_monitor {
                    widgets::Kind::Secondary
                } else {
                    widgets::Kind::Ghost
                },
            )
            .clicked()
            {
                stage.show_monitor = !stage.show_monitor;
            }
        });
    });

    ui.add_space(10.0);

    ui.horizontal_wrapped(|ui| {
        if widgets::button(
            ui,
            Some(Icon::Bolt),
            t!("input_stage.preset_auto"),
            widgets::Kind::Secondary,
        )
        .clicked()
        {
            *profiles = vec![InstanceInputs::auto(); count];
            *changed = true;
        }
        if widgets::button(
            ui,
            Some(Icon::Keyboard),
            t!("input_stage.preset_split_kbm"),
            widgets::Kind::Secondary,
        )
        .clicked()
        {
            *profiles = apply_preset_split_kbm(count, kbm);
            for dev in kbm {
                let prefix = if dev.kind == KbmKind::Keyboard {
                    "kb"
                } else {
                    "mouse"
                };
                o.remember_input_name(&format!("{prefix}:{:016x}", dev.key), &dev.label);
            }
            *changed = true;
        }
        if widgets::button(
            ui,
            Some(Icon::Gamepad),
            t!("input_stage.preset_two_pads"),
            widgets::Kind::Secondary,
        )
        .clicked()
        {
            *profiles = apply_preset_two_pads(count);
            *changed = true;
        }
        if widgets::button(
            ui,
            Some(Icon::Gamepad),
            t!("input_stage.preset_pads_only"),
            widgets::Kind::Secondary,
        )
        .clicked()
        {
            *profiles = apply_preset_pads_only(count);
            *changed = true;
        }
        ui.add_space(8.0);
        let wiz_on = stage.wizard.is_some();
        if widgets::button(
            ui,
            Some(Icon::Search),
            t!("input_stage.wizard"),
            if wiz_on {
                widgets::Kind::Primary
            } else {
                widgets::Kind::Secondary
            },
        )
        .clicked()
        {
            *wizard_ui_acted = true;
            if wiz_on {
                stage.wizard = None;
            } else {
                let seen: HashMap<u64, bool> = kbm.iter().map(|d| (d.key, d.active)).collect();
                stage.wizard = Some(WizardState {
                    slot: 0,
                    kbm_seen_active: seen,
                    last_pad_id: None,
                    pad_armed: false,
                });
                stage.selected = None;
            }
        }
    });
}

fn draw_wizard_or_selection_banner(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    stage: &mut InputStage,
    count: usize,
    kbm: &[KbmDeviceInfo],
    wizard_ui_acted: &mut bool,
) -> bool {
    let mut wizard_banner_hovered = false;
    if let Some(wiz) = stage.wizard.as_mut() {
        ui.add_space(8.0);
        let slot = wiz.slot;
        let col = PLAYER_COLORS[slot % PLAYER_COLORS.len()];
        let banner = egui::Frame::new()
            .fill(col.gamma_multiply(0.14))
            .stroke(Stroke::new(1.2, col.gamma_multiply(0.75)))
            .corner_radius(CornerRadius::same(10))
            .inner_margin(Margin::symmetric(12, 8));
        let mut advance = false;
        let mut finish = false;
        let is_last = slot + 1 >= count;
        let next_lbl = if is_last {
            t!("input_stage.wizard_done")
        } else {
            t!("input_stage.wizard_next")
        };
        let banner_resp = banner.show(ui, |ui| {
            let sx = ui.spacing().item_spacing.x;
            let btns_w = button_width(ui, false, t!("game.input_cancel"))
                + button_width(ui, false, next_lbl)
                + sx * 2.0
                + 8.0;
            let prompt_w = (ui.available_width() - 12.0 - sx - btns_w).max(120.0);
            ui.horizontal(|ui| {
                let pulse =
                    ((ctx.input(|i| i.time) * 5.0).sin() as f32 * 0.5 + 0.5).clamp(0.4, 1.0);
                let (dr, _) = ui.allocate_exact_size(vec2(12.0, 12.0), Sense::hover());
                fx::dot(ui.painter(), dr.center(), 4.5, col.gamma_multiply(pulse));
                ui.vertical(|ui| {
                    ui.set_width(prompt_w);
                    ui.set_max_width(prompt_w);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(t!("input_stage.wizard_prompt", n = slot + 1))
                                .font(theme::strong(13.0))
                                .color(TEXT),
                        )
                        .wrap(),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::button(ui, None, t!("game.input_cancel"), widgets::Kind::Ghost)
                        .clicked()
                    {
                        finish = true;
                    }
                    if widgets::button(ui, None, next_lbl, widgets::Kind::Primary).clicked() {
                        if is_last {
                            finish = true;
                        } else {
                            advance = true;
                        }
                    }
                });
            });
        });
        wizard_banner_hovered = banner_resp.response.contains_pointer();
        if finish {
            *wizard_ui_acted = true;
            stage.wizard = None;
        } else if advance {
            *wizard_ui_acted = true;
            wiz.slot += 1;
            wiz.kbm_seen_active = kbm.iter().map(|d| (d.key, d.active)).collect();
            wiz.last_pad_id = None;
            wiz.pad_armed = false;
        }
    } else if let Some(sel) = stage.selected.clone() {
        ui.add_space(6.0);
        let mut clear_sel = false;
        egui::Frame::new()
            .fill(ACCENT.gamma_multiply(0.14))
            .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.6)))
            .corner_radius(CornerRadius::same(9))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                let cancel_w =
                    mini_btn_width(ui, t!("game.input_cancel")) + ui.spacing().item_spacing.x + 8.0;
                let text_w = (ui.available_width() - cancel_w).max(120.0);
                ui.horizontal(|ui| {
                    ui.vertical(|ui| {
                        ui.set_width(text_w);
                        ui.set_max_width(text_w);
                        let (_, lbl) = sel.name_entry();
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(format!(
                                    "{lbl} — {}",
                                    t!("input_stage.select_hint")
                                ))
                                .size(12.0)
                                .color(TEXT),
                            )
                            .wrap(),
                        );
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if mini_btn(ui, t!("game.input_cancel"), TEXT2) {
                            clear_sel = true;
                        }
                    });
                });
            });
        if clear_sel {
            stage.selected = None;
        }
    }
    wizard_banner_hovered
}

fn button_width(ui: &egui::Ui, has_icon: bool, label: &str) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), theme::strong(14.0), TEXT);
    let icon_w = if has_icon {
        if label.is_empty() { 16.0 } else { 24.0 }
    } else {
        0.0
    };
    galley.size().x + icon_w + if label.is_empty() { 18.0 } else { 30.0 }
}

pub(super) fn mini_btn_width(ui: &egui::Ui, label: &str) -> f32 {
    ui.painter()
        .layout_no_wrap(label.to_string(), theme::strong(11.0), TEXT)
        .size()
        .x
        + 12.0
}

pub(super) fn mini_btn(ui: &mut egui::Ui, label: &str, color: Color32) -> bool {
    let gal =
        ui.painter()
            .layout_no_wrap(label.to_string(), theme::strong(11.0), Color32::PLACEHOLDER);
    let (r, resp) = ui.allocate_exact_size(vec2(gal.size().x + 12.0, 22.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    ui.painter()
        .rect_filled(r, 6.0, Color32::from_white_alpha((8.0 + 12.0 * hot) as u8));
    ui.painter().galley(
        pos2(
            r.center().x - gal.size().x / 2.0,
            r.center().y - gal.size().y / 2.0,
        ),
        gal,
        theme::mix(color, TEXT, hot),
    );
    widgets::ring(ui, &resp, 6.0);
    resp.clicked()
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use eframe::egui::Pos2;
    use peerparty_input::pad::DevicePin;
    use peerparty_rt::launch_types::{InstanceInputMode, KbmDeviceBinding, PadPortBinding};

    #[test]
    fn split_kb_and_mouse_across_different_instances_and_stack_pads() {
        let mut profiles = vec![InstanceInputs::auto(), InstanceInputs::auto()];
        let kb1 = StageDevice::Keyboard {
            key: 0x1111,
            label: "KB 1".into(),
        };
        let ms1 = StageDevice::Mouse {
            key: 0x2222,
            label: "Mouse 1".into(),
        };
        let pad1 = StageDevice::Pad {
            pin: DevicePin::XInput(0),
            token: "xinput:0".into(),
            label: "Xbox #1".into(),
        };
        let pad2 = StageDevice::Pad {
            pin: DevicePin::Wgi(0x5555),
            token: "wgi:0000000000005555".into(),
            label: "Xbox #5".into(),
        };

        // Assign Keyboard #1 to P1 and Mouse #1 to P2 (split pair!).
        assign_device_to_instance(&mut profiles, 0, &kb1);
        assign_device_to_instance(&mut profiles, 1, &ms1);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::Pinned(0x1111));
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::Shared);
        assert_eq!(profiles[1].mouse, KbmDeviceBinding::Pinned(0x2222));
        assert_eq!(profiles[1].keyboard, KbmDeviceBinding::Shared);

        // Stack two controllers (including >4 Xbox WGI overflow pad) onto P1.
        assign_device_to_instance(&mut profiles, 0, &pad1);
        assign_device_to_instance(&mut profiles, 0, &pad2);
        assert_eq!(
            profiles[0].pads,
            vec![
                PadPortBinding::Pinned(DevicePin::XInput(0)),
                PadPortBinding::Pinned(DevicePin::Wgi(0x5555))
            ]
        );

        // Reassigning KB #1 to P2 deduplicates it from P1 cleanly without touching P1's pads.
        assign_device_to_instance(&mut profiles, 1, &kb1);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::None);
        assert_eq!(profiles[1].keyboard, KbmDeviceBinding::Pinned(0x1111));
        assert_eq!(profiles[0].pads.len(), 2);
    }

    #[test]
    fn unassign_device_removes_target_without_touching_other_slots() {
        let mut profiles = vec![InstanceInputs::auto(), InstanceInputs::auto()];
        let kb1 = StageDevice::Keyboard {
            key: 0x1111,
            label: "KB 1".into(),
        };
        let ms1 = StageDevice::Mouse {
            key: 0x2222,
            label: "Mouse 1".into(),
        };
        let pad1 = StageDevice::Pad {
            pin: DevicePin::XInput(0),
            token: "xinput:0".into(),
            label: "Xbox #1".into(),
        };
        let pad2 = StageDevice::Pad {
            pin: DevicePin::XInput(1),
            token: "xinput:1".into(),
            label: "Xbox #2".into(),
        };

        // Assign KB + Mouse + 2 pads to P1, then unassign each one cleanly.
        assign_device_to_instance(&mut profiles, 0, &kb1);
        assign_device_to_instance(&mut profiles, 0, &ms1);
        assign_device_to_instance(&mut profiles, 0, &pad1);
        assign_device_to_instance(&mut profiles, 0, &pad2);

        unassign_device_from_instance(&mut profiles, 0, &kb1);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::None);
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::Pinned(0x2222));
        assert_eq!(profiles[0].pads.len(), 2);

        unassign_device_from_instance(&mut profiles, 0, &ms1);
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::None);
        assert_eq!(profiles[0].pads.len(), 2);

        unassign_device_from_instance(&mut profiles, 0, &pad1);
        assert_eq!(
            profiles[0].pads,
            vec![PadPortBinding::Pinned(DevicePin::XInput(1))]
        );

        // Removing the last pinned device resets P1 back to Auto cleanly.
        unassign_device_from_instance(&mut profiles, 0, &pad2);
        assert!(profiles[0].is_auto());

        // Single pad on a fresh Auto slot also resets to Auto when unassigned.
        assign_device_to_instance(&mut profiles, 1, &pad1);
        assert_eq!(
            profiles[1].pads,
            vec![PadPortBinding::Pinned(DevicePin::XInput(0))]
        );
        unassign_device_from_instance(&mut profiles, 1, &pad1);
        assert!(profiles[1].is_auto());

        // Out-of-bounds target is a safe no-op.
        unassign_device_from_instance(&mut profiles, 99, &kb1);
    }

    #[test]
    fn unassign_device_preserves_watch_only_and_restores_auto_for_kbm() {
        let kb1 = StageDevice::Keyboard {
            key: 0x1111,
            label: "KB 1".into(),
        };
        let ms1 = StageDevice::Mouse {
            key: 0x2222,
            label: "Mouse 1".into(),
        };

        // Pinning then unpinning a keyboard or mouse on a fresh Auto slot restores Auto cleanly.
        let mut profiles = vec![InstanceInputs::auto(), InstanceInputs::auto()];
        assign_device_to_instance(&mut profiles, 0, &kb1);
        unassign_device_from_instance(&mut profiles, 0, &kb1);
        assert!(
            profiles[0].is_auto(),
            "unpinning sole keyboard on Auto slot should restore Auto"
        );

        assign_device_to_instance(&mut profiles, 1, &ms1);
        unassign_device_from_instance(&mut profiles, 1, &ms1);
        assert!(
            profiles[1].is_auto(),
            "unpinning sole mouse on Auto slot should restore Auto"
        );

        // WatchOnly mode must be preserved when unassigning or deduplicating a pinned device.
        profiles[0] = InstanceInputs {
            keyboard: KbmDeviceBinding::Pinned(0x1111),
            mouse: KbmDeviceBinding::Pinned(0x2222),
            pads: Vec::new(),
            mode: InstanceInputMode::WatchOnly,
        };
        unassign_device_from_instance(&mut profiles, 0, &kb1);
        assert_eq!(profiles[0].mode, InstanceInputMode::WatchOnly);
        assert_eq!(profiles[0].keyboard, KbmDeviceBinding::None);

        assign_device_to_instance(&mut profiles, 1, &ms1);
        assert_eq!(
            profiles[0].mode,
            InstanceInputMode::WatchOnly,
            "deduplicating from WatchOnly must not reset it to Auto"
        );
        assert_eq!(profiles[0].mouse, KbmDeviceBinding::None);
    }

    #[test]
    fn presets_build_expected_profiles() {
        let kbm = vec![
            KbmDeviceInfo {
                key: 0x1,
                token: "kb:0000000000000001".into(),
                kind: KbmKind::Keyboard,
                label: "KB A".into(),
                badge: "USB".into(),
                active: false,
                last_activity: String::new(),
            },
            KbmDeviceInfo {
                key: 0x2,
                token: "kb:0000000000000002".into(),
                kind: KbmKind::Keyboard,
                label: "KB B".into(),
                badge: "USB".into(),
                active: false,
                last_activity: String::new(),
            },
            KbmDeviceInfo {
                key: 0x3,
                token: "mouse:0000000000000003".into(),
                kind: KbmKind::Mouse,
                label: "Mouse A".into(),
                badge: "USB".into(),
                active: false,
                last_activity: String::new(),
            },
            KbmDeviceInfo {
                key: 0x4,
                token: "mouse:0000000000000004".into(),
                kind: KbmKind::Mouse,
                label: "Mouse B".into(),
                badge: "USB".into(),
                active: false,
                last_activity: String::new(),
            },
        ];
        let split = apply_preset_split_kbm(2, &kbm);
        assert_eq!(split[0].keyboard, KbmDeviceBinding::Pinned(0x1));
        assert_eq!(split[0].mouse, KbmDeviceBinding::Pinned(0x3));
        assert_eq!(split[1].keyboard, KbmDeviceBinding::Pinned(0x2));
        assert_eq!(split[1].mouse, KbmDeviceBinding::Pinned(0x4));
        assert!(multi_mouse_in(&split));

        let two = apply_preset_two_pads(2);
        assert_eq!(two[0].pads.len(), 2);
        assert_eq!(two[1].pads.len(), 2);
        assert!(!multi_mouse_in(&two));

        let pads_only = apply_preset_pads_only(2);
        assert_eq!(pads_only[0].keyboard, KbmDeviceBinding::None);
        assert_eq!(pads_only[0].mouse, KbmDeviceBinding::None);
        assert_eq!(pads_only[0].pads, vec![PadPortBinding::AnyPad]);
    }

    #[test]
    fn input_stage_modal_renders_cleanly_with_split_kbm_and_multi_pad() {
        let ctx = egui::Context::default();
        let mut stage = InputStage {
            game_key: "test".into(),
            game_name: "Starlight Co-op".into(),
            selected: None,
            wizard: None,
            show_monitor: true,
            count: 2,
            phase: StagePhase::Open {
                opened_at: Instant::now(),
            },
            focus_first: false,
            pad_scroll_vel: 0.0,
        };
        let mut o = GameOptions {
            players: 2,
            split_screen: true,
            ..Default::default()
        };
        o.set_split_profile(
            0,
            &InstanceInputs {
                keyboard: KbmDeviceBinding::Pinned(0x1111),
                mouse: KbmDeviceBinding::None,
                pads: vec![
                    PadPortBinding::Pinned(DevicePin::XInput(0)),
                    PadPortBinding::Pinned(DevicePin::Wgi(0x5555)),
                ],
                mode: InstanceInputMode::Custom,
            },
        );
        o.set_split_profile(
            1,
            &InstanceInputs {
                keyboard: KbmDeviceBinding::None,
                mouse: KbmDeviceBinding::Pinned(0x2222),
                pads: Vec::new(),
                mode: InstanceInputMode::Custom,
            },
        );
        let pads = vec![
            DeviceInfo {
                id: "xinput:0".into(),
                label: "Xbox Controller #1".into(),
                badge: "XInput #1".into(),
                kind: peerparty_input::pad::DeviceKind::Gamepad,
                style: peerparty_input::pad::Style::Xbox,
                active: true,
            },
            DeviceInfo {
                id: "wgi:0000000000005555".into(),
                label: "Xbox Controller #5".into(),
                badge: "Xbox #5".into(),
                kind: peerparty_input::pad::DeviceKind::Gamepad,
                style: peerparty_input::pad::Style::Xbox,
                active: false,
            },
        ];
        let kbm = vec![
            KbmDeviceInfo {
                key: 0x1111,
                token: "kb:0000000000001111".into(),
                kind: KbmKind::Keyboard,
                label: "Keyboard #1".into(),
                badge: "USB".into(),
                active: true,
                last_activity: "W".into(),
            },
            KbmDeviceInfo {
                key: 0x2222,
                token: "mouse:0000000000002222".into(),
                kind: KbmKind::Mouse,
                label: "Mouse #1".into(),
                badge: "USB".into(),
                active: false,
                last_activity: String::new(),
            },
        ];
        let names = vec!["Alice".to_string(), "Bob".to_string()];
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |_ui| {
            let (closed, changed) = show_modal(
                &ctx,
                &mut stage,
                &mut o,
                &names,
                &pads,
                Some(&pads[0]),
                &kbm,
            );
            assert!(!closed);
            assert!(!changed);
        });
        assert!(!out.shapes.is_empty());
        out.textures_delta.clear();
    }

    #[test]
    fn four_player_input_stage_keeps_all_four_cards_inside_modal() {
        let ctx = egui::Context::default();
        let mut stage = InputStage {
            game_key: "test4".into(),
            game_name: "Starlight Co-op".into(),
            selected: None,
            wizard: None,
            show_monitor: false,
            count: 4,
            phase: StagePhase::Open {
                opened_at: Instant::now(),
            },
            focus_first: false,
            pad_scroll_vel: 0.0,
        };
        let mut o = GameOptions {
            players: 4,
            split_screen: true,
            ..Default::default()
        };
        let names: Vec<String> = (1..=4).map(|i| format!("Player {i}")).collect();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let modal_w = (screen.width() - 32.0).clamp(320.0, 1080.0);
        let modal_h = (screen.height() - 32.0).clamp(320.0, 720.0);
        let modal_rect = Rect::from_center_size(screen.center(), vec2(modal_w, modal_h));
        for _ in 0..2 {
            let raw = egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            };
            let mut out = ctx.run_ui(raw, |_ui| {
                show_modal(&ctx, &mut stage, &mut o, &names, &[], None, &[]);
            });
            out.textures_delta.clear();
        }
        let rects: Vec<Rect> = (0..4)
            .map(|i| {
                ctx.data(|d| d.get_temp::<Rect>(egui::Id::unique(("stage-card-rect", i))))
                    .expect("card rect recorded")
            })
            .collect();
        for (i, r) in rects.iter().enumerate() {
            assert!(
                r.min.x >= modal_rect.min.x,
                "P{} left edge clipped: {r:?} vs {modal_rect:?}",
                i + 1
            );
            assert!(
                r.max.x <= modal_rect.max.x,
                "P{} right edge overflows modal: {r:?} vs {modal_rect:?}",
                i + 1
            );
            assert!(
                r.width() >= 180.0 && r.width() <= 400.0,
                "P{} unexpected card width: {r:?}",
                i + 1
            );
        }
        assert!(
            rects[0].max.x < rects[1].min.x,
            "P1 and P2 should sit side-by-side without overlapping: {:?} vs {:?}",
            rects[0],
            rects[1]
        );
        assert!(
            rects[2].max.x < rects[3].min.x,
            "P3 and P4 should sit side-by-side without overlapping: {:?} vs {:?}",
            rects[2],
            rects[3]
        );
        assert!(
            rects[0].max.y < rects[2].min.y,
            "Row 2 should sit below Row 1: {:?} vs {:?}",
            rects[0],
            rects[2]
        );
    }
}

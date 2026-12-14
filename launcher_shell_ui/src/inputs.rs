use eframe::egui::{
    self, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2,
};

use super::chrome::take_panel_focus;
use super::{DragPhase, InputDrag, ShellAction, ShellSessionView, ShellUi};
use peerparty_launcher_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_launcher_input::pad::DevicePin;
use peerparty_launcher_input::stage::{StageDevice, apply_preset_pads_only, multi_mouse_in};
use peerparty_launcher_layout::PLAYER_COLORS;
use peerparty_launcher_rt::launch_types::InstanceInputs;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
#[cfg(test)]
pub(super) use peerparty_launcher_ui_kit::input_stage::layout_pane_chips;
use peerparty_launcher_ui_kit::input_stage::{
    DeviceCardFrame, QuickAssignLayout, QuickAssignPillDraw, draw_drag_grip,
    kbm_activity_sub_badge, layout_quick_assign_pills, paint_device_card_frame, paint_owner_badge,
    paint_quick_assign_pill, paint_truncated_text,
};
pub(super) use peerparty_launcher_ui_kit::input_stage::{
    next_unassigned_pane, owner_of_device, step_target_pane,
};
use peerparty_launcher_ui_kit::shell_chrome;
use peerparty_launcher_ui_kit::theme::{self, ACCENT, ACCENT_HI, GOOD, R_MD, TEXT, TEXT2, TEXT3};
use peerparty_launcher_ui_kit::widgets;

struct SidebarDevice<'a> {
    icon: Icon,
    label: &'a str,
    badge: &'a str,
    active: bool,
    owner: Option<(usize, Option<usize>)>,
    dev: &'a StageDevice,
}

#[derive(Clone, Copy)]
struct SidebarPointer {
    cursor: Pos2,
    pressed_now: bool,
}

struct SidebarCardState {
    selected: bool,
    dragging_this: bool,
    pointer_over_pill: bool,
    pill_hit: bool,
}

impl<A: crate::embedded::EmbeddedApp> ShellUi<A> {
    pub(super) fn draw_inputs_panel(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        cursor: Pos2,
        pressed_now: bool,
        actions: &mut Vec<ShellAction>,
    ) {
        let count = view.total_players.max(view.player_count).max(1);
        let profiles = effective_profiles(view, count);
        let ptr = SidebarPointer {
            cursor,
            pressed_now,
        };
        let kbs: Vec<&KbmDeviceInfo> = view
            .kbm_devices
            .iter()
            .filter(|d| d.kind == KbmKind::Keyboard)
            .collect();
        let mice: Vec<&KbmDeviceInfo> = view
            .kbm_devices
            .iter()
            .filter(|d| d.kind == KbmKind::Mouse)
            .collect();
        let has_any_device = !kbs.is_empty() || !mice.is_empty() || !view.pad_devices.is_empty();
        self.inputs_tab.any_active = view.kbm_devices.iter().any(|d| d.active)
            || view.pad_devices.iter().any(|d| d.active)
            || view.players.iter().any(|p| p.pad_pressed);
        self.inputs_tab.focused_device = None;

        ui.label(
            RichText::new(t!("shell.inputs_title"))
                .font(theme::strong(16.0))
                .color(TEXT),
        );
        ui.add(
            egui::Label::new(
                RichText::new(t!("shell.inputs_sub"))
                    .font(theme::font(11.5))
                    .color(TEXT3),
            )
            .wrap(),
        );
        ui.add_space(8.0);

        self.draw_inputs_toolbar(ui, view, count, has_any_device, &profiles, actions);
        self.draw_inputs_selected_banner(ui);

        ui.add_space(10.0);

        self.draw_kbm_sidebar_section(ui, KbmKind::Keyboard, &kbs, count, &profiles, ptr, actions);

        ui.add_space(8.0);

        self.draw_kbm_sidebar_section(ui, KbmKind::Mouse, &mice, count, &profiles, ptr, actions);

        ui.add_space(8.0);

        // --- Controllers ---
        draw_inputs_section_header(
            ui,
            Icon::Gamepad,
            t!("input_stage.sec_controllers"),
            view.pad_devices.len(),
        );
        if view.pad_devices.is_empty() {
            ui.label(
                RichText::new(t!("input_stage.none"))
                    .font(theme::font(11.5))
                    .color(TEXT3),
            );
        } else {
            for dev in &view.pad_devices {
                let Some(pin) = DevicePin::parse(&dev.id) else {
                    continue;
                };
                let sd = StageDevice::Pad {
                    pin,
                    token: dev.id.clone(),
                    label: dev.label.clone(),
                };
                let item = SidebarDevice {
                    icon: Icon::Gamepad,
                    label: &dev.label,
                    badge: &dev.badge,
                    active: dev.active,
                    owner: owner_of_device(&profiles, &sd),
                    dev: &sd,
                };
                self.draw_sidebar_device_card(ui, &item, count, &profiles, ptr, actions);
            }
        }
    }

    fn draw_inputs_toolbar(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        count: usize,
        has_any_device: bool,
        profiles: &[InstanceInputs],
        actions: &mut Vec<ShellAction>,
    ) {
        // Compact quick-action toolbar: Auto, Pads Only, KB/M On/Off + multi-cursor badge.
        ui.push_id("inputs-toolbar", |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = vec2(5.0, 5.0);
                let auto_r =
                    shell_chrome::pill_button_resp(ui, t!("input_stage.preset_auto"), false);
                if view.inputs_ready && !has_any_device {
                    take_panel_focus(&auto_r, &mut self.focus_panel, true);
                }
                if auto_r.clicked() {
                    actions.push(ShellAction::ApplyLivePreset(vec![
                        InstanceInputs::auto();
                        count
                    ]));
                    self.show_toast(
                        t!(
                            "shell.inputs_toast_preset",
                            preset = t!("input_stage.preset_auto")
                        ),
                        ACCENT_HI,
                    );
                }
                if shell_chrome::pill_button(ui, t!("input_stage.preset_pads_only"), false) {
                    actions.push(ShellAction::ApplyLivePreset(apply_preset_pads_only(count)));
                    self.show_toast(
                        t!(
                            "shell.inputs_toast_preset",
                            preset = t!("input_stage.preset_pads_only")
                        ),
                        ACCENT_HI,
                    );
                }
                if shell_chrome::pill_button(
                    ui,
                    if view.kbm_off {
                        t!("shell.kbm_off")
                    } else {
                        t!("shell.kbm_on")
                    },
                    !view.kbm_off,
                ) {
                    actions.push(ShellAction::ToggleKbmOff);
                }
                if multi_mouse_in(profiles) {
                    let lbl = t!("input_stage.cursor_multi");
                    let gal = ui.painter().layout_no_wrap(
                        lbl.to_string(),
                        theme::strong(10.5),
                        ACCENT_HI,
                    );
                    let (r, _) =
                        ui.allocate_exact_size(gal.size() + vec2(12.0, 8.0), Sense::hover());
                    ui.painter()
                        .rect_filled(r, 6.0, ACCENT.gamma_multiply(0.16));
                    ui.painter().rect_stroke(
                        r,
                        6.0,
                        Stroke::new(1.0, ACCENT.gamma_multiply(0.45)),
                        StrokeKind::Inside,
                    );
                    ui.painter()
                        .galley(r.center() - gal.size() * 0.5, gal, ACCENT_HI);
                }
            });
        });
    }

    fn draw_inputs_selected_banner(&mut self, ui: &mut egui::Ui) {
        // Selected / controller-picked device banner (unconditional push_id so parent auto-IDs stay stable).
        ui.push_id("inputs-selected-banner", |ui| {
            if let Some(sel) = self.inputs_tab.selected_device.clone() {
                ui.add_space(8.0);
                let (_, dev_lbl) = sel.name_entry();
                let banner_txt = if self.inputs_tab.pad_target_pane.is_some() {
                    t!("shell.inputs_pad_banner", dev = dev_lbl)
                } else {
                    t!("shell.inputs_select_banner", dev = dev_lbl)
                };
                let mut cancel = false;
                egui::Frame::new()
                    .fill(ACCENT.gamma_multiply(0.14))
                    .stroke(Stroke::new(1.0, ACCENT.gamma_multiply(0.65)))
                    .corner_radius(CornerRadius::same(R_MD))
                    .inner_margin(egui::Margin::symmetric(10, 7))
                    .show(ui, |ui| {
                        widgets::action_row(
                            ui,
                            |ui| {
                                if shell_chrome::pill_button(ui, t!("common.cancel"), false) {
                                    cancel = true;
                                }
                            },
                            |ui| {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(banner_txt)
                                            .font(theme::strong(11.5))
                                            .color(TEXT),
                                    )
                                    .wrap(),
                                );
                            },
                        );
                    });
                if cancel {
                    self.inputs_tab.selected_device = None;
                    self.inputs_tab.pad_target_pane = None;
                    self.cache.dirty = true;
                }
            }
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_kbm_sidebar_section(
        &mut self,
        ui: &mut egui::Ui,
        kind: KbmKind,
        devs: &[&KbmDeviceInfo],
        count: usize,
        profiles: &[InstanceInputs],
        ptr: SidebarPointer,
        actions: &mut Vec<ShellAction>,
    ) {
        let (icon, title) = match kind {
            KbmKind::Keyboard => (Icon::Keyboard, t!("input_stage.sec_keyboards")),
            KbmKind::Mouse => (Icon::Mouse, t!("input_stage.sec_mice")),
        };
        draw_inputs_section_header(ui, icon, title, devs.len());
        if devs.is_empty() {
            ui.label(
                RichText::new(t!("input_stage.none"))
                    .font(theme::font(11.5))
                    .color(TEXT3),
            );
            return;
        }
        for dev in devs {
            let sd = match kind {
                KbmKind::Keyboard => StageDevice::Keyboard {
                    key: dev.key,
                    label: dev.label.clone(),
                },
                KbmKind::Mouse => StageDevice::Mouse {
                    key: dev.key,
                    label: dev.label.clone(),
                },
            };
            let sub = kbm_activity_sub_badge(dev);
            let item = SidebarDevice {
                icon,
                label: &dev.label,
                badge: &sub,
                active: dev.active,
                owner: owner_of_device(profiles, &sd),
                dev: &sd,
            };
            self.draw_sidebar_device_card(ui, &item, count, profiles, ptr, actions);
        }
    }

    fn draw_sidebar_device_card(
        &mut self,
        ui: &mut egui::Ui,
        item: &SidebarDevice<'_>,
        player_count: usize,
        profiles: &[InstanceInputs],
        ptr: SidebarPointer,
        actions: &mut Vec<ShellAction>,
    ) {
        let w = ui.available_width();
        let row_h = if player_count > 8 { 64.0 } else { 52.0 };
        let (tok, _) = item.dev.name_entry();
        let id = ui.make_persistent_id(("shell-inputs-dev", &tok));
        let (rect, _) = ui.allocate_exact_size(vec2(w, row_h), Sense::hover());

        // Compute quick-assign P1..PN mini-button geometry up front so card-body clicks never
        // overlap or compete with the P1..PN pills under the pointer.
        let pills = layout_quick_assign_pills(rect, player_count, false);
        let pointer_free = self.pointer.visible && !egui::Popup::is_any_open(ui.ctx());
        let pointer_over_pill = pointer_free
            && pills
                .rects
                .iter()
                .any(|&(_, pr)| ui.clip_rect().intersect(pr).contains(ptr.cursor));

        let card_sense = if pointer_over_pill {
            Sense::hover()
        } else {
            Sense::click()
        };
        let resp = ui.interact(rect, id, card_sense);
        take_panel_focus(&resp, &mut self.focus_panel, false);
        let resp = if pointer_over_pill {
            resp
        } else {
            resp.on_hover_cursor(egui::CursorIcon::Grab)
        };
        let focused = widgets::is_focused(&resp);
        if focused {
            self.inputs_tab.focused_device = Some(item.dev.clone());
        }
        let selected = self.inputs_tab.selected_device.as_ref() == Some(item.dev);
        let dragging_this = self
            .inputs_tab
            .input_drag
            .as_ref()
            .is_some_and(|d| d.is_active() && d.device == *item.dev);
        let hot = theme::anim(
            ui.ctx(),
            id.with("hot"),
            resp.hovered() || focused || selected,
        );

        paint_sidebar_device_card(
            ui,
            rect,
            item,
            pills.pills_left,
            selected,
            dragging_this,
            hot,
        );

        let pill_hit =
            self.draw_sidebar_quick_assign_pills(ui, id, &tok, item, &pills, ptr, actions);

        let state = SidebarCardState {
            selected,
            dragging_this,
            pointer_over_pill,
            pill_hit,
        };
        self.handle_sidebar_card_interaction(
            ui,
            rect,
            resp,
            item,
            &state,
            player_count,
            profiles,
            ptr,
        );
        ui.add_space(5.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sidebar_quick_assign_pills(
        &mut self,
        ui: &mut egui::Ui,
        id: egui::Id,
        tok: &str,
        item: &SidebarDevice<'_>,
        pills: &QuickAssignLayout,
        ptr: SidebarPointer,
        actions: &mut Vec<ShellAction>,
    ) -> bool {
        // P1..PN mini-buttons are strictly mouse-only (`Sense::hover()`, never focusable)
        // so D-pad / Left Stick / keyboard navigation steps cleanly from device card to device card.
        let mut pill_hit = false;
        let pointer_free = self.pointer.visible && !egui::Popup::is_any_open(ui.ctx());
        for &(i, pr) in &pills.rects {
            #[cfg(test)]
            ui.ctx()
                .data_mut(|d| d.insert_temp(egui::Id::unique(("shell-inputs-pill", tok, i)), pr));
            #[cfg(not(test))]
            let _ = tok;
            let presp = ui
                .interact(pr, id.with(("p", i)), Sense::hover())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let phov = pointer_free && ui.clip_rect().intersect(pr).contains(ptr.cursor);
            let pcol = PLAYER_COLORS[i % PLAYER_COLORS.len()];
            let is_owner = item.owner.is_some_and(|(o, _)| o == i);
            let phot = theme::anim(ui.ctx(), id.with(("phot", i)), phov);
            paint_quick_assign_pill(
                ui.painter(),
                pr,
                QuickAssignPillDraw {
                    player_idx: i,
                    player_col: pcol,
                    is_owner,
                    hot: phot,
                    font_size: pills.pill_font,
                    radius: 4.5,
                    stroke_owner: true,
                },
            );
            if ptr.pressed_now && phov {
                pill_hit = true;
                self.inputs_tab.selected_device = None;
                self.inputs_tab.pad_target_pane = None;
                self.cache.dirty = true;
                if is_owner {
                    actions.push(ShellAction::UnassignInputDevice {
                        target: i,
                        device: item.dev.clone(),
                    });
                    self.show_toast(
                        t!("shell.inputs_toast_unassigned", dev = item.label, n = i + 1),
                        ACCENT_HI,
                    );
                } else {
                    let moved = item.owner.is_some_and(|(o, _)| o != i);
                    actions.push(ShellAction::AssignInputDevice {
                        target: i,
                        device: item.dev.clone(),
                    });
                    self.spawn_drop_ripple(i, None);
                    let msg = if moved {
                        t!("shell.inputs_toast_moved", dev = item.label, n = i + 1)
                    } else {
                        t!("shell.inputs_toast_assigned", dev = item.label, n = i + 1)
                    };
                    self.show_toast(msg, pcol);
                }
            }
            presp.on_hover_text(t!("game.input_player", n = i + 1));
        }
        pill_hit
    }

    #[allow(clippy::too_many_arguments)]
    fn handle_sidebar_card_interaction(
        &mut self,
        ui: &mut egui::Ui,
        rect: Rect,
        resp: egui::Response,
        item: &SidebarDevice<'_>,
        state: &SidebarCardState,
        player_count: usize,
        profiles: &[InstanceInputs],
        ptr: SidebarPointer,
    ) {
        // Arm smooth drag-and-drop when pressing on the visible card body (outside P1..PN pills).
        if ptr.pressed_now
            && self.pointer.visible
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.clip_rect().intersect(rect).contains(ptr.cursor)
            && !state.pointer_over_pill
            && self.inputs_tab.input_drag.is_none()
        {
            self.inputs_tab.input_drag = Some(InputDrag {
                device: item.dev.clone(),
                from_pane: None,
                origin: rect.center(),
                start_pos: ptr.cursor,
                ghost_pos: rect.center(),
                phase: DragPhase::Pending,
            });
            self.cache.dirty = true;
        }

        // Card body click / controller A: pick up device.
        if !state.pill_hit && resp.clicked() && !state.dragging_this {
            if self.input.last_nav_was_pad || widgets::nav_mode() {
                let target = next_unassigned_pane(
                    profiles,
                    item.dev,
                    player_count,
                    &self.inputs_tab.pane_rects,
                );
                self.inputs_tab.selected_device = Some(item.dev.clone());
                self.inputs_tab.pad_target_pane = Some(target);
                ui.ctx().memory_mut(|m| {
                    if let Some(fid) = m.focused() {
                        m.surrender_focus(fid);
                    }
                });
            } else {
                self.inputs_tab.pad_target_pane = None;
                self.inputs_tab.selected_device = if state.selected {
                    None
                } else {
                    Some(item.dev.clone())
                };
            }
            self.cache.dirty = true;
        }

        widgets::ring(ui, &resp, 9.0);
        resp.on_hover_text(if item.badge.is_empty() {
            item.label.to_string()
        } else {
            format!("{}\n{}", item.label, item.badge)
        });
    }
}

fn paint_sidebar_device_card(
    ui: &egui::Ui,
    rect: Rect,
    item: &SidebarDevice<'_>,
    pills_left: f32,
    selected: bool,
    dragging_this: bool,
    hot: f32,
) {
    let p = ui.painter();
    paint_device_card_frame(
        p,
        rect,
        DeviceCardFrame {
            active: item.active,
            selected,
            dimmed: dragging_this,
            hot,
            active_border_w: 1.5,
        },
    );

    // Subtle 6-dot drag grip on the far left that brightens on hover.
    let grip_col = theme::mix(TEXT3.gamma_multiply(0.55), TEXT, hot);
    draw_drag_grip(p, pos2(rect.left() + 10.0, rect.center().y), grip_col);

    // Device icon + Touch-to-Identify live green pulse dot.
    let icon_c = pos2(rect.left() + 28.0, rect.top() + 17.0);
    item.icon.paint(
        p,
        icon_c,
        14.0,
        if item.active {
            GOOD
        } else if selected {
            ACCENT_HI
        } else {
            TEXT2
        },
    );
    if item.active {
        let pulse =
            ((ui.ctx().input(|i| i.time) * 7.0).sin() as f32 * 0.25 + 0.75).clamp(0.45, 1.0);
        peerparty_launcher_ui_kit::fx::dot(
            p,
            pos2(rect.left() + 36.0, rect.top() + 10.0),
            3.2 * pulse,
            GOOD,
        );
    }

    // Color-coded owner pill on top-right (`P1`, `P1·2`, or `Free`).
    let orect = paint_owner_badge(p, rect, item.owner, &PLAYER_COLORS);

    // Actual hardware device name (truncated cleanly).
    let name_rect = Rect::from_min_max(
        pos2(rect.left() + 44.0, rect.top() + 5.0),
        pos2(
            (orect.left() - 6.0).max(rect.left() + 64.0),
            rect.top() + 25.0,
        ),
    );
    paint_truncated_text(p, name_rect, item.label, theme::strong(12.0), TEXT);

    // Bottom-left badge + live activity readout.
    let sub_text = if item.active {
        if item.badge.is_empty() {
            format!("● {}", t!("input_stage.active"))
        } else {
            format!("● {}", item.badge)
        }
    } else {
        item.badge.to_string()
    };
    let sub_col = if item.active { GOOD } else { TEXT3 };
    let sub_right = (pills_left - 6.0).max(rect.left() + 44.0);
    if sub_right > rect.left() + 54.0 {
        let sub_rect = Rect::from_min_max(
            pos2(rect.left() + 44.0, rect.bottom() - 22.0),
            pos2(sub_right, rect.bottom() - 4.0),
        );
        paint_truncated_text(p, sub_rect, &sub_text, theme::font(10.5), sub_col);
    }
}

pub(super) struct PaneChip {
    pub(super) icon: Icon,
    pub(super) label: String,
    pub(super) active: bool,
    pub(super) accent: Color32,
    pub(super) pinned_dev: Option<StageDevice>,
}

pub(super) fn effective_profiles(view: &ShellSessionView, count: usize) -> Vec<InstanceInputs> {
    let mut out = view.profiles.clone();
    out.resize_with(count, InstanceInputs::auto);
    out
}

fn draw_inputs_section_header(ui: &mut egui::Ui, icon: Icon, label: &str, count: usize) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let (ir, _) = ui.allocate_exact_size(vec2(14.0, 14.0), Sense::hover());
        icon.paint(ui.painter(), ir.center(), 12.5, TEXT3);
        ui.label(
            RichText::new(label.to_uppercase())
                .font(theme::strong(10.5))
                .color(TEXT3),
        );
        let badge = format!("{count}");
        let gal = ui
            .painter()
            .layout_no_wrap(badge, theme::strong(9.5), TEXT2);
        let (br, _) = ui.allocate_exact_size(vec2(gal.size().x + 8.0, 15.0), Sense::hover());
        ui.painter()
            .rect_filled(br, 4.0, Color32::from_white_alpha(12));
        ui.painter()
            .galley(br.center() - gal.size() * 0.5, gal, TEXT2);
    });
    ui.add_space(4.0);
}

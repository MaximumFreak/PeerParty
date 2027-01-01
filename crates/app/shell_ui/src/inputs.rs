use eframe::egui::{self, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, vec2};

use super::input_widgets::{
    DeviceCardBody, device_card_tooltip, draw_device_section_header, kbm_section_meta,
    paint_device_card_body, player_color, stage_device_for_kbm, stage_device_for_pad,
};
use super::inputs_stage_chips::{assign_toast_msg, effective_profiles};
use super::state::take_panel_focus;
use super::{DragPhase, InputDrag, ShellAction, ShellSessionView, ShellUi};
use peerparty_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_input::stage::{StageDevice, apply_preset_pads_only, multi_mouse_in};
use peerparty_rt::launch_types::InstanceInputs;
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
#[cfg(test)]
pub(super) use peerparty_ui_kit::input_stage::layout_pane_chips;
use peerparty_ui_kit::input_stage::{
    QuickAssignLayout, QuickAssignPillDraw, kbm_activity_sub_badge, layout_quick_assign_pills,
    paint_quick_assign_pill,
};
pub(super) use peerparty_ui_kit::input_stage::{
    next_unassigned_pane, owner_of_device, step_target_pane,
};
use peerparty_ui_kit::shell_chrome;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, R_MD, TEXT, TEXT3};
use peerparty_ui_kit::widgets;

struct SidebarDevice<'a> {
    icon: Icon,
    label: &'a str,
    badge: &'a str,
    active: bool,
    owner: Option<(usize, Option<usize>)>,
    dev: &'a StageDevice,
}

struct KbmSidebarArgs<'a> {
    kind: KbmKind,
    devs: &'a [&'a KbmDeviceInfo],
    count: usize,
    profiles: &'a [InstanceInputs],
    ptr: SidebarPointer,
}

struct QuickAssignPillArgs<'a> {
    id: egui::Id,
    tok: &'a str,
    item: &'a SidebarDevice<'a>,
    pills: &'a QuickAssignLayout,
    ptr: SidebarPointer,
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

struct SidebarCardInteractionArgs<'a> {
    rect: Rect,
    resp: egui::Response,
    item: &'a SidebarDevice<'a>,
    state: &'a SidebarCardState,
    player_count: usize,
    profiles: &'a [InstanceInputs],
    ptr: SidebarPointer,
}

impl ShellUi {
    pub(super) fn draw_inputs_panel(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        cursor: Pos2,
        pressed_now: bool,
        actions: &mut Vec<ShellAction>,
    ) {
        let count = view
            .session
            .total_players
            .max(view.session.player_count)
            .max(1);
        let profiles = effective_profiles(view, count);
        let ptr = SidebarPointer {
            cursor,
            pressed_now,
        };
        let kbs: Vec<&KbmDeviceInfo> = view
            .input
            .kbm_devices
            .iter()
            .filter(|d| d.kind == KbmKind::Keyboard)
            .collect();
        let mice: Vec<&KbmDeviceInfo> = view
            .input
            .kbm_devices
            .iter()
            .filter(|d| d.kind == KbmKind::Mouse)
            .collect();
        let has_any_device =
            !kbs.is_empty() || !mice.is_empty() || !view.input.pad_devices.is_empty();
        self.inputs_tab.any_active = view.input.kbm_devices.iter().any(|d| d.active)
            || view.input.pad_devices.iter().any(|d| d.active)
            || view.session.players.iter().any(|p| p.pad_pressed);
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

        self.draw_kbm_sidebar_section(
            ui,
            KbmSidebarArgs {
                kind: KbmKind::Keyboard,
                devs: &kbs,
                count,
                profiles: &profiles,
                ptr,
            },
            actions,
        );

        ui.add_space(8.0);

        self.draw_kbm_sidebar_section(
            ui,
            KbmSidebarArgs {
                kind: KbmKind::Mouse,
                devs: &mice,
                count,
                profiles: &profiles,
                ptr,
            },
            actions,
        );

        ui.add_space(8.0);

        // --- Controllers ---
        draw_device_section_header(
            ui,
            Some(Icon::Gamepad),
            t!("input_stage.sec_controllers"),
            Some(view.input.pad_devices.len()),
        );
        if view.input.pad_devices.is_empty() {
            ui.label(
                RichText::new(t!("input_stage.none"))
                    .font(theme::font(11.5))
                    .color(TEXT3),
            );
        } else {
            for dev in &view.input.pad_devices {
                let Some(sd) = stage_device_for_pad(dev) else {
                    continue;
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
                if view.input.inputs_ready && !has_any_device {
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
                    if view.input.kbm_off {
                        t!("shell.kbm_off")
                    } else {
                        t!("shell.kbm_on")
                    },
                    !view.input.kbm_off,
                ) {
                    actions.push(ShellAction::ToggleKbmOff);
                }
                if multi_mouse_in(profiles) {
                    type MultiMouseBadgeCache =
                        Option<((u32, &'static str, u64), std::sync::Arc<egui::Galley>)>;
                    let cache_id = egui::Id::unique("inputs-multi-mouse-badge-galley");
                    let key = (
                        ui.ctx().pixels_per_point().to_bits(),
                        peerparty_rt::i18n::code(),
                        theme::font_gen(),
                    );
                    let cached = ui.ctx().data_mut(|d| {
                        let slot = d
                            .get_temp_mut_or_insert_with::<MultiMouseBadgeCache>(cache_id, || None);
                        slot.as_ref()
                            .filter(|(k, _)| *k == key)
                            .map(|(_, g)| std::sync::Arc::clone(g))
                    });
                    let gal = match cached {
                        Some(g) => g,
                        None => {
                            let lbl = t!("input_stage.cursor_multi");
                            let g = ui.painter().layout_no_wrap(
                                lbl.to_string(),
                                theme::strong(10.5),
                                egui::Color32::PLACEHOLDER,
                            );
                            let ins = std::sync::Arc::clone(&g);
                            ui.ctx().data_mut(|d| {
                                let slot = d.get_temp_mut_or_insert_with::<MultiMouseBadgeCache>(
                                    cache_id,
                                    || None,
                                );
                                *slot = Some((key, ins));
                            });
                            g
                        }
                    };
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
            if let Some(sel) = self.inputs_tab.selected_device.as_ref() {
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

    fn draw_kbm_sidebar_section(
        &mut self,
        ui: &mut egui::Ui,
        args: KbmSidebarArgs<'_>,
        actions: &mut Vec<ShellAction>,
    ) {
        let KbmSidebarArgs {
            kind,
            devs,
            count,
            profiles,
            ptr,
        } = args;
        let (icon, title) = kbm_section_meta(kind);
        draw_device_section_header(ui, Some(icon), title, Some(devs.len()));
        if devs.is_empty() {
            ui.label(
                RichText::new(t!("input_stage.none"))
                    .font(theme::font(11.5))
                    .color(TEXT3),
            );
            return;
        }
        for dev in devs {
            let sd = stage_device_for_kbm(dev);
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

        let pill_hit = self.draw_sidebar_quick_assign_pills(
            ui,
            QuickAssignPillArgs {
                id,
                tok: &tok,
                item,
                pills: &pills,
                ptr,
            },
            actions,
        );

        let state = SidebarCardState {
            selected,
            dragging_this,
            pointer_over_pill,
            pill_hit,
        };
        self.handle_sidebar_card_interaction(
            ui,
            SidebarCardInteractionArgs {
                rect,
                resp,
                item,
                state: &state,
                player_count,
                profiles,
                ptr,
            },
        );
        ui.add_space(5.0);
    }

    fn draw_sidebar_quick_assign_pills(
        &mut self,
        ui: &mut egui::Ui,
        args: QuickAssignPillArgs<'_>,
        actions: &mut Vec<ShellAction>,
    ) -> bool {
        let QuickAssignPillArgs {
            id,
            tok,
            item,
            pills,
            ptr,
        } = args;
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
            let pcol = player_color(i);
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
                    let msg = assign_toast_msg(item.label, i, moved);
                    self.show_toast(msg, pcol);
                }
            }
            presp.on_hover_text(t!("game.input_player", n = i + 1));
        }
        pill_hit
    }

    fn handle_sidebar_card_interaction(
        &mut self,
        ui: &mut egui::Ui,
        args: SidebarCardInteractionArgs<'_>,
    ) {
        let SidebarCardInteractionArgs {
            rect,
            resp,
            item,
            state,
            player_count,
            profiles,
            ptr,
        } = args;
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
            if self.input.last_nav_was_pad || widgets::nav_mode(ui.ctx()) {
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
        resp.on_hover_text(device_card_tooltip(item.label, item.badge));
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
    let sub_text = if item.active {
        if item.badge.is_empty() {
            std::borrow::Cow::Owned(format!("● {}", t!("input_stage.active")))
        } else {
            std::borrow::Cow::Owned(format!("● {}", item.badge))
        }
    } else {
        std::borrow::Cow::Borrowed(item.badge)
    };
    paint_device_card_body(
        ui,
        rect,
        &DeviceCardBody {
            icon: item.icon,
            label: item.label,
            sub_text: &sub_text,
            active: item.active,
            owner: item.owner,
            selected,
            dimmed: dragging_this,
            hot,
            pills_left,
            show_grip: true,
            pulse_active_dot: true,
            active_border_w: 1.5,
        },
    );
}

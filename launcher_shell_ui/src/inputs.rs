use eframe::egui::{
    self, Align2, Color32, CornerRadius, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, pos2,
    vec2,
};

use super::chrome::take_panel_focus;
use super::{DragPhase, InputDrag, ShellAction, ShellSessionView, ShellUi};
use peerparty_launcher_input::input_hub::{KbmDeviceInfo, KbmKind};
use peerparty_launcher_input::pad::{self, DevicePin};
use peerparty_launcher_input::stage::{StageDevice, apply_preset_pads_only, multi_mouse_in};
use peerparty_launcher_layout::PLAYER_COLORS;
use peerparty_launcher_rt::launch_types::{
    InstanceInputMode, InstanceInputs, KbmDeviceBinding, PadPortBinding,
};
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::shell_chrome;
use peerparty_launcher_ui_kit::theme::{
    self, ACCENT, ACCENT_HI, CARD, CARD_HI, GOOD, R_MD, TEXT, TEXT2, TEXT3,
};
use peerparty_launcher_ui_kit::widgets;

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
                if multi_mouse_in(&profiles) {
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

        ui.add_space(10.0);

        // --- Keyboards ---
        draw_inputs_section_header(
            ui,
            Icon::Keyboard,
            t!("input_stage.sec_keyboards"),
            kbs.len(),
        );
        if kbs.is_empty() {
            ui.label(
                RichText::new(t!("input_stage.none"))
                    .font(theme::font(11.5))
                    .color(TEXT3),
            );
        } else {
            for dev in &kbs {
                let sd = StageDevice::Keyboard {
                    key: dev.key,
                    label: dev.label.clone(),
                };
                let owner = owner_of_device(&profiles, &sd);
                let sub = if dev.active && !dev.last_activity.is_empty() {
                    format!("{} · {}", dev.last_activity, dev.badge)
                } else {
                    dev.badge.clone()
                };
                self.draw_sidebar_device_card(
                    ui,
                    Icon::Keyboard,
                    &dev.label,
                    &sub,
                    dev.active,
                    owner,
                    count,
                    &profiles,
                    &sd,
                    cursor,
                    pressed_now,
                    actions,
                );
            }
        }

        ui.add_space(8.0);

        // --- Mice ---
        draw_inputs_section_header(ui, Icon::Mouse, t!("input_stage.sec_mice"), mice.len());
        if mice.is_empty() {
            ui.label(
                RichText::new(t!("input_stage.none"))
                    .font(theme::font(11.5))
                    .color(TEXT3),
            );
        } else {
            for dev in &mice {
                let sd = StageDevice::Mouse {
                    key: dev.key,
                    label: dev.label.clone(),
                };
                let owner = owner_of_device(&profiles, &sd);
                let sub = if dev.active && !dev.last_activity.is_empty() {
                    format!("{} · {}", dev.last_activity, dev.badge)
                } else {
                    dev.badge.clone()
                };
                self.draw_sidebar_device_card(
                    ui,
                    Icon::Mouse,
                    &dev.label,
                    &sub,
                    dev.active,
                    owner,
                    count,
                    &profiles,
                    &sd,
                    cursor,
                    pressed_now,
                    actions,
                );
            }
        }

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
                let owner = owner_of_device(&profiles, &sd);
                self.draw_sidebar_device_card(
                    ui,
                    Icon::Gamepad,
                    &dev.label,
                    &dev.badge,
                    dev.active,
                    owner,
                    count,
                    &profiles,
                    &sd,
                    cursor,
                    pressed_now,
                    actions,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_sidebar_device_card(
        &mut self,
        ui: &mut egui::Ui,
        icon: Icon,
        label: &str,
        badge: &str,
        active: bool,
        owner: Option<(usize, Option<usize>)>,
        player_count: usize,
        profiles: &[InstanceInputs],
        dev: &StageDevice,
        cursor: Pos2,
        pressed_now: bool,
        actions: &mut Vec<ShellAction>,
    ) {
        let w = ui.available_width();
        let rows = if player_count > 8 { 2 } else { 1 };
        let row_h = if rows > 1 { 64.0 } else { 52.0 };
        let (tok, _) = dev.name_entry();
        let id = ui.make_persistent_id(("shell-inputs-dev", &tok));
        let (rect, _) = ui.allocate_exact_size(vec2(w, row_h), Sense::hover());

        // Compute quick-assign P1..PN mini-button geometry up front so card-body clicks never
        // overlap or compete with the P1..PN pills under the pointer.
        let (pill_w, pill_gap, pill_font) = if player_count <= 4 {
            (24.0, 3.0, 9.5)
        } else if player_count <= 6 {
            (21.0, 2.5, 9.0)
        } else {
            (20.0, 2.0, 8.5)
        };
        let pill_h = 16.0;
        let per_row = player_count.div_ceil(rows).max(1);
        let pills_total_w = per_row as f32 * pill_w + (per_row.saturating_sub(1)) as f32 * pill_gap;
        let pills_left = rect.right() - 8.0 - pills_total_w;
        let mut pill_rects: Vec<(usize, Rect)> = Vec::with_capacity(player_count);
        let mut pointer_over_pill = false;
        for r in 0..rows {
            let row_start = r * per_row;
            let row_end = (row_start + per_row).min(player_count);
            let row_y = rect.bottom() - pill_h - 5.0 - ((rows - 1 - r) as f32) * (pill_h + 2.0);
            let mut px = rect.right() - 8.0;
            for i in (row_start..row_end).rev() {
                px -= pill_w;
                let pr = Rect::from_min_size(pos2(px, row_y), vec2(pill_w, pill_h));
                if self.pointer.visible
                    && !egui::Popup::is_any_open(ui.ctx())
                    && ui.clip_rect().intersect(pr).contains(cursor)
                {
                    pointer_over_pill = true;
                }
                pill_rects.push((i, pr));
                px -= pill_gap;
            }
        }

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
            self.inputs_tab.focused_device = Some(dev.clone());
        }
        let selected = self.inputs_tab.selected_device.as_ref() == Some(dev);
        let dragging_this = self
            .inputs_tab
            .input_drag
            .as_ref()
            .is_some_and(|d| d.is_active() && d.device == *dev);
        let hot = theme::anim(
            ui.ctx(),
            id.with("hot"),
            resp.hovered() || focused || selected,
        );

        let p = ui.painter();
        if active {
            peerparty_launcher_ui_kit::fx::glow(p, rect, 9.0, GOOD.gamma_multiply(0.28), 10.0);
        } else if selected {
            peerparty_launcher_ui_kit::fx::glow(p, rect, 9.0, ACCENT.gamma_multiply(0.26), 9.0);
        }
        let bg = if dragging_this {
            CARD.gamma_multiply(0.55)
        } else if selected {
            ACCENT.gamma_multiply(0.20)
        } else {
            theme::mix(CARD, CARD_HI, hot)
        };
        let border = if active {
            GOOD
        } else if selected {
            ACCENT_HI
        } else {
            theme::mix(theme::line(), theme::line_strong(), hot)
        };
        p.rect_filled(rect, 9.0, bg);
        let top_hi = Rect::from_min_size(
            rect.min + vec2(9.0, 1.0),
            vec2((rect.width() - 18.0).max(0.0), 1.0),
        );
        p.rect_filled(
            top_hi,
            0.5,
            Color32::from_white_alpha((10.0 + 14.0 * hot) as u8),
        );
        p.rect_stroke(
            rect,
            9.0,
            Stroke::new(if active || selected { 1.5 } else { 1.0 }, border),
            StrokeKind::Inside,
        );

        // Subtle 6-dot drag grip on the far left that brightens on hover.
        let grip_col = theme::mix(TEXT3.gamma_multiply(0.55), TEXT, hot);
        draw_drag_grip(p, pos2(rect.left() + 10.0, rect.center().y), grip_col);

        // Device icon + Touch-to-Identify live green pulse dot.
        let icon_c = pos2(rect.left() + 28.0, rect.top() + 17.0);
        icon.paint(
            p,
            icon_c,
            14.0,
            if active {
                GOOD
            } else if selected {
                ACCENT_HI
            } else {
                TEXT2
            },
        );
        if active {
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
        let (owner_text, owner_col) = match owner {
            Some((idx, Some(port))) => (
                format!("P{}·{}", idx + 1, port + 1),
                PLAYER_COLORS[idx % PLAYER_COLORS.len()],
            ),
            Some((idx, None)) => (
                format!("P{}", idx + 1),
                PLAYER_COLORS[idx % PLAYER_COLORS.len()],
            ),
            None => (t!("input_stage.free").to_string(), TEXT3),
        };
        let ogal = p.layout_no_wrap(owner_text, theme::strong(10.5), owner_col);
        let ow = ogal.size().x + 10.0;
        let orect = Rect::from_min_size(
            pos2(rect.right() - ow - 8.0, rect.top() + 7.0),
            vec2(ow, 17.0),
        );
        p.rect_filled(orect, 5.0, owner_col.gamma_multiply(0.16));
        p.galley(
            pos2(orect.left() + 5.0, orect.center().y - ogal.size().y * 0.5),
            ogal,
            owner_col,
        );

        // Actual hardware device name (truncated cleanly).
        let name_rect = Rect::from_min_max(
            pos2(rect.left() + 44.0, rect.top() + 5.0),
            pos2(
                (orect.left() - 6.0).max(rect.left() + 64.0),
                rect.top() + 25.0,
            ),
        );
        let mut njob =
            egui::text::LayoutJob::simple_singleline(label.to_string(), theme::strong(12.0), TEXT);
        njob.wrap = egui::text::TextWrapping::truncate_at_width(name_rect.width());
        let ngal = p.layout_job(njob);
        p.with_clip_rect(name_rect).galley(
            pos2(name_rect.left(), name_rect.center().y - ngal.size().y * 0.5),
            ngal,
            TEXT,
        );

        // Bottom-left badge + live activity readout.
        let sub_text = if active {
            if badge.is_empty() {
                format!("● {}", t!("input_stage.active"))
            } else {
                format!("● {badge}")
            }
        } else {
            badge.to_string()
        };
        let sub_col = if active { GOOD } else { TEXT3 };
        let sub_right = (pills_left - 6.0).max(rect.left() + 44.0);
        if sub_right > rect.left() + 54.0 {
            let sub_rect = Rect::from_min_max(
                pos2(rect.left() + 44.0, rect.bottom() - 22.0),
                pos2(sub_right, rect.bottom() - 4.0),
            );
            let mut sjob =
                egui::text::LayoutJob::simple_singleline(sub_text, theme::font(10.5), sub_col);
            sjob.wrap = egui::text::TextWrapping::truncate_at_width(sub_rect.width());
            let sgal = p.layout_job(sjob);
            p.with_clip_rect(sub_rect).galley(
                pos2(sub_rect.left(), sub_rect.center().y - sgal.size().y * 0.5),
                sgal,
                sub_col,
            );
        }

        // P1..PN mini-buttons are strictly mouse-only (`Sense::hover()`, never focusable)
        // so D-pad / Left Stick / keyboard navigation steps cleanly from device card to device card.
        let mut pill_hit = false;
        let pointer_free = self.pointer.visible && !egui::Popup::is_any_open(ui.ctx());
        for (i, pr) in pill_rects {
            #[cfg(test)]
            ui.ctx()
                .data_mut(|d| d.insert_temp(egui::Id::unique(("shell-inputs-pill", &tok, i)), pr));
            let presp = ui
                .interact(pr, id.with(("p", i)), Sense::hover())
                .on_hover_cursor(egui::CursorIcon::PointingHand);
            let phov = pointer_free && ui.clip_rect().intersect(pr).contains(cursor);
            let pcol = PLAYER_COLORS[i % PLAYER_COLORS.len()];
            let is_owner = owner.is_some_and(|(o, _)| o == i);
            let phot = theme::anim(ui.ctx(), id.with(("phot", i)), phov);
            let fill = if is_owner {
                pcol.gamma_multiply(0.36 + 0.12 * phot)
            } else {
                theme::mix(
                    Color32::from_white_alpha(12),
                    pcol.gamma_multiply(0.26),
                    phot,
                )
            };
            ui.painter().rect_filled(pr, 4.5, fill);
            if is_owner {
                ui.painter().rect_stroke(
                    pr,
                    4.5,
                    Stroke::new(1.0, pcol.gamma_multiply(0.75)),
                    StrokeKind::Inside,
                );
            }
            ui.painter().text(
                pr.center(),
                Align2::CENTER_CENTER,
                format!("P{}", i + 1),
                theme::strong(pill_font),
                if is_owner {
                    pcol
                } else {
                    theme::mix(TEXT3, pcol, phot)
                },
            );
            if pressed_now && phov {
                pill_hit = true;
                self.inputs_tab.selected_device = None;
                self.inputs_tab.pad_target_pane = None;
                self.cache.dirty = true;
                if is_owner {
                    actions.push(ShellAction::UnassignInputDevice {
                        target: i,
                        device: dev.clone(),
                    });
                    self.show_toast(
                        t!("shell.inputs_toast_unassigned", dev = label, n = i + 1),
                        ACCENT_HI,
                    );
                } else {
                    let moved = owner.is_some_and(|(o, _)| o != i);
                    actions.push(ShellAction::AssignInputDevice {
                        target: i,
                        device: dev.clone(),
                    });
                    self.spawn_drop_ripple(i, None);
                    let msg = if moved {
                        t!("shell.inputs_toast_moved", dev = label, n = i + 1)
                    } else {
                        t!("shell.inputs_toast_assigned", dev = label, n = i + 1)
                    };
                    self.show_toast(msg, pcol);
                }
            }
            presp.on_hover_text(t!("game.input_player", n = i + 1));
        }

        // Arm smooth drag-and-drop when pressing on the visible card body (outside P1..PN pills).
        if pressed_now
            && self.pointer.visible
            && !egui::Popup::is_any_open(ui.ctx())
            && ui.clip_rect().intersect(rect).contains(cursor)
            && !pointer_over_pill
            && self.inputs_tab.input_drag.is_none()
        {
            self.inputs_tab.input_drag = Some(InputDrag {
                device: dev.clone(),
                from_pane: None,
                origin: rect.center(),
                start_pos: cursor,
                ghost_pos: rect.center(),
                phase: DragPhase::Pending,
            });
            self.cache.dirty = true;
        }

        // Card body click / controller A: pick up device.
        if !pill_hit && resp.clicked() && !dragging_this {
            if self.input.last_nav_was_pad || widgets::nav_mode() {
                let target =
                    next_unassigned_pane(profiles, dev, player_count, &self.inputs_tab.pane_rects);
                self.inputs_tab.selected_device = Some(dev.clone());
                self.inputs_tab.pad_target_pane = Some(target);
                ui.ctx().memory_mut(|m| {
                    if let Some(fid) = m.focused() {
                        m.surrender_focus(fid);
                    }
                });
            } else {
                self.inputs_tab.pad_target_pane = None;
                self.inputs_tab.selected_device = if selected { None } else { Some(dev.clone()) };
            }
            self.cache.dirty = true;
        }

        widgets::ring(ui, &resp, 9.0);
        resp.on_hover_text(if badge.is_empty() {
            label.to_string()
        } else {
            format!("{label}\n{badge}")
        });
        ui.add_space(5.0);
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

pub(super) fn owner_of_device(
    profiles: &[InstanceInputs],
    dev: &StageDevice,
) -> Option<(usize, Option<usize>)> {
    match dev {
        StageDevice::Keyboard { key, .. } => profiles
            .iter()
            .position(|p| p.keyboard == KbmDeviceBinding::Pinned(*key))
            .map(|i| (i, None)),
        StageDevice::Mouse { key, .. } => profiles
            .iter()
            .position(|p| p.mouse == KbmDeviceBinding::Pinned(*key))
            .map(|i| (i, None)),
        StageDevice::Pad { pin, .. } => {
            for (i, p) in profiles.iter().enumerate() {
                if let Some(port) = p
                    .pads
                    .iter()
                    .position(|b| *b == PadPortBinding::Pinned(*pin))
                {
                    return Some((i, Some(port)));
                }
            }
            None
        }
    }
}

pub(super) fn next_unassigned_pane(
    profiles: &[InstanceInputs],
    dev: &StageDevice,
    count: usize,
    pane_rects: &[(usize, Rect)],
) -> usize {
    let total = count.max(1);
    let cur_owner = owner_of_device(profiles, dev).map(|(i, _)| i);
    let candidates: Vec<usize> = if !pane_rects.is_empty() {
        pane_rects.iter().map(|&(i, _)| i).collect()
    } else {
        (0..total).collect()
    };
    for &i in &candidates {
        if cur_owner == Some(i) {
            continue;
        }
        let Some(p) = profiles.get(i) else { return i };
        if p.mode == InstanceInputMode::WatchOnly {
            continue;
        }
        let free_for_kind = match dev {
            StageDevice::Keyboard { .. } => !matches!(p.keyboard, KbmDeviceBinding::Pinned(_)),
            StageDevice::Mouse { .. } => !matches!(p.mouse, KbmDeviceBinding::Pinned(_)),
            StageDevice::Pad { .. } => !p
                .pads
                .iter()
                .any(|b| matches!(b, PadPortBinding::Pinned(_))),
        };
        if free_for_kind {
            return i;
        }
    }
    if let Some(o) = cur_owner
        && let Some(pos) = candidates.iter().position(|&i| i == o)
    {
        return candidates[(pos + 1) % candidates.len()];
    }
    candidates.first().copied().unwrap_or(0)
}

pub(super) fn step_target_pane(
    current: usize,
    dir: u32,
    pane_rects: &[(usize, Rect)],
    count: usize,
) -> usize {
    let total = count.max(1);
    if pane_rects.len() == 1 {
        return pane_rects[0].0;
    }
    if pane_rects.len() >= 2 {
        let cur_idx = if pane_rects.iter().any(|(i, _)| *i == current) {
            current
        } else {
            pane_rects[0].0
        };
        if let Some((_, cur_r)) = pane_rects.iter().find(|(i, _)| *i == cur_idx) {
            let c = cur_r.center();
            let want_vec = if dir & pad::RIGHT != 0 {
                vec2(1.0, 0.0)
            } else if dir & pad::LEFT != 0 {
                vec2(-1.0, 0.0)
            } else if dir & pad::DOWN != 0 {
                vec2(0.0, 1.0)
            } else {
                vec2(0.0, -1.0)
            };
            let mut best: Option<(usize, f32)> = None;
            for &(idx, r) in pane_rects {
                if idx == cur_idx {
                    continue;
                }
                let d = r.center() - c;
                let primary = d.x * want_vec.x + d.y * want_vec.y;
                if primary <= 4.0 {
                    continue;
                }
                let cross = (d.x * want_vec.y - d.y * want_vec.x).abs();
                let score = primary + cross * 2.2;
                if best.is_none_or(|(_, b)| score < b) {
                    best = Some((idx, score));
                }
            }
            if let Some((idx, _)) = best {
                return idx;
            }
            if let Some(pos) = pane_rects.iter().position(|(i, _)| *i == cur_idx) {
                let next_pos = if dir & (pad::RIGHT | pad::DOWN) != 0 {
                    (pos + 1) % pane_rects.len()
                } else {
                    (pos + pane_rects.len() - 1) % pane_rects.len()
                };
                return pane_rects[next_pos].0;
            }
        }
    }
    if dir & (pad::RIGHT | pad::DOWN) != 0 {
        (current + 1) % total
    } else {
        (current + total - 1) % total
    }
}

pub(super) fn kbm_info_for(key: u64, kind: KbmKind, kbm: &[KbmDeviceInfo]) -> (String, bool) {
    if let Some(dev) = kbm.iter().find(|d| d.key == key && d.kind == kind) {
        return (dev.label.clone(), dev.active);
    }
    let short = &format!("{key:016x}")[..4];
    let fallback = match kind {
        KbmKind::Keyboard => format!("Keyboard #{short}"),
        KbmKind::Mouse => format!("Mouse #{short}"),
    };
    (fallback, false)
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

pub(super) fn draw_drag_grip(p: &egui::Painter, center: Pos2, color: Color32) {
    let dx = 2.4;
    let dy = 3.8;
    for row in [-1.0, 0.0, 1.0] {
        for col in [-0.5, 0.5] {
            p.circle_filled(center + vec2(col * dx * 2.0, row * dy), 1.15, color);
        }
    }
}

pub(super) fn draw_dashed_pill(p: &egui::Painter, rect: Rect, radius: f32, color: Color32) {
    let bg = Color32::from_rgba_unmultiplied(18, 24, 36, 120);
    p.rect_filled(rect, radius, bg);
    let st = Stroke::new(1.1, color);
    let dash = 6.0;
    let gap = 4.0;
    let step = dash + gap;
    let mut x = rect.left() + radius;
    while x < rect.right() - radius {
        let x2 = (x + dash).min(rect.right() - radius);
        p.line_segment([pos2(x, rect.top()), pos2(x2, rect.top())], st);
        p.line_segment([pos2(x, rect.bottom()), pos2(x2, rect.bottom())], st);
        x += step;
    }
    let mut y = rect.top() + radius;
    while y < rect.bottom() - radius {
        let y2 = (y + dash).min(rect.bottom() - radius);
        p.line_segment([pos2(rect.left(), y), pos2(rect.left(), y2)], st);
        p.line_segment([pos2(rect.right(), y), pos2(rect.right(), y2)], st);
        y += step;
    }
}

pub(super) fn draw_drag_ghost_card(
    p: &egui::Painter,
    center: Pos2,
    dev: &StageDevice,
    badge: Option<(&str, Color32)>,
    show_glow: bool,
    scale: f32,
    alpha: f32,
) {
    let (icon, label) = match dev {
        StageDevice::Keyboard { label, .. } => (Icon::Keyboard, label.as_str()),
        StageDevice::Mouse { label, .. } => (Icon::Mouse, label.as_str()),
        StageDevice::Pad { label, .. } => (Icon::Gamepad, label.as_str()),
    };
    let accent = badge.map_or(ACCENT_HI, |(_, c)| c);
    let text_col = TEXT.gamma_multiply(alpha);
    let ngal = p.layout_no_wrap(label.to_string(), theme::strong(12.0), text_col);
    let badge_gal = badge.map(|(txt, c)| {
        (
            p.layout_no_wrap(
                txt.to_string(),
                theme::strong(11.0),
                Color32::WHITE.gamma_multiply(alpha),
            ),
            c,
        )
    });
    let badge_w = badge_gal.as_ref().map_or(0.0, |(g, _)| g.size().x + 18.0);
    let w = (36.0 + ngal.size().x.min(180.0) + badge_w + 14.0) * scale;
    let h = 34.0 * scale;
    let rect = Rect::from_center_size(center, vec2(w, h));
    if show_glow {
        peerparty_launcher_ui_kit::fx::shadow(p, rect, 10.0, 26, 8, (150.0 * alpha) as u8);
        peerparty_launcher_ui_kit::fx::glow(
            p,
            rect,
            10.0,
            accent.gamma_multiply(0.28 * alpha),
            12.0,
        );
    }
    p.rect_filled(rect, 10.0, CARD_HI.gamma_multiply(alpha));
    p.rect_stroke(
        rect,
        10.0,
        Stroke::new(1.5, accent.gamma_multiply(0.9 * alpha)),
        StrokeKind::Inside,
    );
    icon.paint(
        p,
        pos2(rect.left() + 18.0 * scale, rect.center().y),
        14.0 * scale,
        accent.gamma_multiply(alpha),
    );
    let text_clip = Rect::from_min_max(
        pos2(rect.left() + 32.0 * scale, rect.top()),
        pos2(
            (rect.right() - badge_w - 8.0).max(rect.left() + 48.0),
            rect.bottom(),
        ),
    );
    p.with_clip_rect(text_clip).galley(
        pos2(text_clip.left(), rect.center().y - ngal.size().y * 0.5),
        ngal,
        text_col,
    );
    if let Some((bgal, bcol)) = badge_gal {
        let bw = bgal.size().x + 12.0;
        let br = Rect::from_min_size(
            pos2(rect.right() - bw - 6.0, rect.center().y - 10.0),
            vec2(bw, 20.0),
        );
        p.rect_filled(br, 6.0, bcol.gamma_multiply(alpha));
        p.galley(
            br.center() - bgal.size() * 0.5,
            bgal,
            Color32::WHITE.gamma_multiply(alpha),
        );
    }
}

/// Arranges dimmed-pane device chips into centered horizontal wrapped rows when the pane
/// is wide enough (`avail_w >= 320.0`) and at least two chips fit side-by-side comfortably;
/// otherwise falls back to a centered vertical stack (1 chip per row).
pub(super) fn layout_pane_chips(widths: &[f32], avail_w: f32, gap: f32) -> Vec<Vec<(usize, f32)>> {
    if widths.is_empty() {
        return Vec::new();
    }
    let use_horizontal =
        avail_w >= 320.0 && widths.len() >= 2 && widths[0] + gap + widths[1] <= avail_w;
    if !use_horizontal {
        return widths
            .iter()
            .enumerate()
            .map(|(idx, &w)| vec![(idx, w.min(avail_w))])
            .collect();
    }
    let mut rows: Vec<Vec<(usize, f32)>> = Vec::new();
    let mut cur: Vec<(usize, f32)> = Vec::new();
    let mut cur_w = 0.0f32;
    for (idx, &raw_w) in widths.iter().enumerate() {
        let w = raw_w.min(avail_w);
        let needed = if cur.is_empty() { w } else { cur_w + gap + w };
        if !cur.is_empty() && needed > avail_w {
            rows.push(cur);
            cur = vec![(idx, w)];
            cur_w = w;
        } else {
            cur.push((idx, w));
            cur_w = needed;
        }
    }
    if !cur.is_empty() {
        rows.push(cur);
    }
    rows
}

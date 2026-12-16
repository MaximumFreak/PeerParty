//! Per-player split-screen input assignment: live hardware summary, multi-KB/M suggestion
//! banner, press-to-detect binding row, connected-device dropdown picker, and Input Stage
//! launch button.

use eframe::egui::{self, Color32, Rect, Sense, pos2, vec2};

use crate::desktop::{App, fx, input_stage, widgets};
use peerparty_launcher_input::input_hub::{self, KbmDeviceInfo, KbmKind};
use peerparty_launcher_input::pad::DeviceInfo;
use peerparty_launcher_rt::store::GameOptions;
use peerparty_launcher_rt::t;
use peerparty_launcher_ui_kit::icons::Icon;
use peerparty_launcher_ui_kit::theme::{self, ACCENT, ACCENT_HI, TEXT, TEXT2, TEXT3};

struct DeviceSnapshot<'a> {
    pads: &'a [DeviceInfo],
    kbm: &'a [KbmDeviceInfo],
}

#[derive(Clone, Copy)]
struct PlayerSlot<'a> {
    key: &'a str,
    index: usize,
    count: usize,
}

struct DeviceDisplayInfo {
    icon: Option<Icon>,
    dot: Option<Color32>,
    label: String,
    badge: String,
    is_offline: bool,
    parsed: peerparty_launcher_rt::launch_types::SlotInput,
}

impl App {
    /// Per-player split-screen input assignment: simple `Auto` by default, with a live
    /// connected-device picker (controllers, extended >4 Xbox pads, racing wheels, flight
    /// sticks), one-click press-to-detect binding, smart multi-KB/M opt-in suggestion,
    /// and a "Configure…" button opening the full visual Input Stage.
    pub(super) fn player_devices(&mut self, ui: &mut egui::Ui, key: &str, o: &mut GameOptions) {
        if self
            .nav
            .binding_input
            .as_ref()
            .is_some_and(|(bk, _, _)| bk != key)
        {
            self.nav.binding_input = None;
        }
        input_hub::ensure_kbm_monitor();
        let devices = self.nav.pads.devices();
        let active_dev = devices.iter().find(|d| d.active).cloned();
        let kbm_ctx = ui.ctx().clone();
        let kbm_devs = input_hub::list_kbm_devices_with_wake(move || kbm_ctx.request_repaint());
        let kb_count = kbm_devs
            .iter()
            .filter(|d| d.kind == KbmKind::Keyboard)
            .count();
        let mouse_count = kbm_devs.iter().filter(|d| d.kind == KbmKind::Mouse).count();
        let count = usize::from(o.players.clamp(
            2,
            peerparty_launcher_rt::launch_types::SplitScreen::MAX_INSTANCES as u8,
        ));
        let game_name = self
            .lib
            .game(key)
            .map_or_else(|| key.to_string(), |g| g.name.clone());
        let snap = DeviceSnapshot {
            pads: &devices,
            kbm: &kbm_devs,
        };

        let mut open_stage = self.player_devices_header(ui);
        player_devices_hardware_pill(ui, &snap, kb_count, mouse_count);

        // Smart Opt-In Suggestion Banner: only shown when every player is still on `Auto`
        // AND >= 2 physical keyboards or >= 2 physical mice are connected. Never auto-splits.
        let all_auto = (0..count).all(|k| o.split_profile(k).is_auto());
        if all_auto && (kb_count >= 2 || mouse_count >= 2) && player_devices_multi_kbm_banner(ui) {
            open_stage = true;
        }
        if open_stage {
            self.nav.binding_input = None;
            ui.ctx().memory_mut(|m| {
                if let Some(id) = m.focused() {
                    self.nav.saved_focus = Some(id);
                    m.surrender_focus(id);
                }
            });
            self.modals.input_stage = Some(input_stage::InputStage::open(
                key.to_string(),
                game_name,
                count,
            ));
        }

        ui.add_space(4.0);
        for k in 0..count {
            ui.add_space(4.0);
            let listening = self
                .nav
                .binding_input
                .as_ref()
                .is_some_and(|(bk, slot, _)| bk == key && *slot == k);
            if listening {
                self.player_device_listening_row(ui, k, active_dev.as_ref(), o);
                continue;
            }
            let slot = PlayerSlot {
                key,
                index: k,
                count,
            };
            self.player_device_picker_row(ui, slot, &snap, o);
        }
    }

    /// Header row 1: title + info tooltip on left, Configure… button on right.
    fn player_devices_header(&mut self, ui: &mut egui::Ui) -> bool {
        let mut open_stage = false;
        let cgal = ui.painter().layout_no_wrap(
            t!("game.input_configure").to_string(),
            theme::strong(11.5),
            ACCENT_HI,
        );
        let cfg_w = cgal.size().x + 28.0;
        let title_max_w =
            (ui.available_width() - cfg_w - 18.0 - ui.spacing().item_spacing.x * 3.0).max(80.0);
        let title_nat_w = ui
            .painter()
            .layout_no_wrap(
                t!("game.player_inputs").to_string(),
                theme::font(13.5),
                TEXT,
            )
            .size()
            .x
            + 2.0;
        let title_w = title_nat_w.min(title_max_w);
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                vec2(title_w, 22.0),
                egui::Layout::left_to_right(egui::Align::Center),
                |ui| {
                    ui.set_max_width(title_w);
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(t!("game.player_inputs"))
                                .size(13.5)
                                .color(TEXT),
                        )
                        .truncate(),
                    );
                },
            );
            let (ir, iresp) = ui.allocate_exact_size(vec2(18.0, 18.0), Sense::hover());
            let ihot = theme::anim(ui.ctx(), iresp.id.with("hot"), iresp.hovered());
            Icon::Info.paint(
                ui.painter(),
                ir.center(),
                13.0,
                theme::mix(TEXT3, ACCENT_HI, ihot),
            );
            iresp.on_hover_text(t!("game.inputs_note"));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                // "Configure…" opens the visual Input Stage (multi-KB/M, split pairs, multi-pad).
                let (cr, cresp) = ui.allocate_exact_size(vec2(cfg_w, 22.0), Sense::click());
                let cresp = cresp.on_hover_cursor(egui::CursorIcon::PointingHand);
                let chot = theme::anim(
                    ui.ctx(),
                    cresp.id.with("hot"),
                    cresp.hovered() || widgets::is_focused(&cresp),
                );
                let cpress = theme::anim(
                    ui.ctx(),
                    cresp.id.with("down"),
                    cresp.is_pointer_button_down_on(),
                );
                let p = ui.painter();
                p.rect_filled(
                    cr,
                    7.0,
                    ACCENT.gamma_multiply(0.12 + 0.14 * chot + 0.08 * cpress),
                );
                let chi = Rect::from_min_size(
                    cr.min + vec2(7.0, 1.0),
                    vec2((cr.width() - 14.0).max(0.0), 1.0),
                );
                p.rect_filled(
                    chi,
                    0.5,
                    Color32::from_white_alpha((22.0 + 18.0 * chot) as u8),
                );
                p.rect_stroke(
                    cr,
                    7.0,
                    egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.35 + 0.35 * chot)),
                    egui::StrokeKind::Inside,
                );
                let cy = cr.center().y + 0.5 * cpress;
                Icon::Sliders.paint(p, pos2(cr.left() + 11.0, cy), 11.0, ACCENT_HI);
                p.galley(
                    pos2(cr.left() + 20.0, cy - cgal.size().y / 2.0),
                    cgal,
                    ACCENT_HI,
                );
                if std::mem::take(&mut self.nav.focus_configure) && widgets::nav_mode() {
                    cresp.request_focus();
                }
                widgets::ring(ui, &cresp, 7.0);
                if cresp.clicked() {
                    open_stage = true;
                }
            });
        });
        open_stage
    }

    fn player_device_listening_row(
        &mut self,
        ui: &mut egui::Ui,
        k: usize,
        active_dev: Option<&DeviceInfo>,
        o: &mut GameOptions,
    ) {
        let armed = self.nav.binding_input.as_ref().is_some_and(|(_, _, a)| *a);
        let keys_idle = ui.ctx().input(|i| i.keys_down.is_empty());
        if !armed {
            if active_dev.is_none()
                && keys_idle
                && let Some((_, _, a)) = self.nav.binding_input.as_mut()
            {
                *a = true;
            }
        } else if let Some(dev) = active_dev {
            o.set_split_device(k, &dev.id, Some(&dev.label));
            self.nav.binding_input = None;
        } else {
            let esc = ui.ctx().input(|i| i.key_pressed(egui::Key::Escape));
            let any_key = ui.ctx().input(|i| {
                i.events.iter().any(|e| {
                    matches!(
                        e,
                        egui::Event::Key {
                            pressed: true,
                            repeat: false,
                            key,
                            ..
                        } if *key != egui::Key::Escape
                    )
                })
            });
            if esc {
                self.nav.binding_input = None;
            } else if any_key {
                o.set_split_device(k, "kbm", None);
                self.nav.binding_input = None;
            }
        }
        ui.horizontal(|ui| {
            ui.add_sized(
                vec2(64.0, 32.0),
                egui::Label::new(
                    egui::RichText::new(t!("game.input_player", n = k + 1))
                        .size(13.0)
                        .color(TEXT),
                ),
            );
            let cancel_gal = ui.painter().layout_no_wrap(
                t!("game.input_cancel").to_string(),
                theme::font(12.0),
                TEXT2,
            );
            let cancel_w = (cancel_gal.size().x + 20.0).max(56.0);
            let pill_w = (ui.available_width() - cancel_w - ui.spacing().item_spacing.x).max(80.0);
            let (rect, presp) = ui.allocate_exact_size(vec2(pill_w, 32.0), Sense::hover());
            let p = ui.painter();
            fx::glow(p, rect, 9.0, ACCENT.gamma_multiply(0.25), 8.0);
            p.rect_filled(rect, 9.0, ACCENT.gamma_multiply(0.14));
            p.rect_stroke(
                rect,
                9.0,
                egui::Stroke::new(1.2, ACCENT),
                egui::StrokeKind::Inside,
            );
            let pulse =
                ((ui.ctx().input(|i| i.time) * 5.0).sin() as f32 * 0.5 + 0.5).clamp(0.35, 1.0);
            fx::dot(
                p,
                pos2(rect.left() + 14.0, rect.center().y),
                3.5,
                ACCENT_HI.gamma_multiply(pulse),
            );
            let text_rect = Rect::from_min_max(
                pos2(rect.left() + 26.0, rect.top()),
                pos2((rect.right() - 8.0).max(rect.left() + 46.0), rect.bottom()),
            );
            let mut job = egui::text::LayoutJob::simple_singleline(
                t!("game.input_listening").to_string(),
                theme::strong(12.5),
                TEXT,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(text_rect.width().max(20.0));
            let g = p.layout_job(job);
            p.with_clip_rect(text_rect).galley(
                pos2(text_rect.left(), rect.center().y - g.size().y / 2.0),
                g,
                TEXT,
            );
            presp.on_hover_text(t!("game.input_listening"));
            let (cr, cresp) = ui.allocate_exact_size(vec2(cancel_w, 32.0), Sense::click());
            let cresp = cresp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let chot = theme::anim(
                ui.ctx(),
                cresp.id.with("hot"),
                cresp.hovered() || widgets::is_focused(&cresp),
            );
            let cp = ui.painter();
            cp.rect_filled(cr, 9.0, theme::mix(theme::FIELD, theme::CARD_HI, chot));
            cp.rect_stroke(
                cr,
                9.0,
                egui::Stroke::new(1.0, theme::mix(theme::line(), theme::line_strong(), chot)),
                egui::StrokeKind::Inside,
            );
            cp.text(
                cr.center(),
                egui::Align2::CENTER_CENTER,
                t!("game.input_cancel"),
                theme::font(12.0),
                theme::mix(TEXT2, TEXT, chot),
            );
            widgets::ring(ui, &cresp, 9.0);
            if cresp.clicked() {
                self.nav.binding_input = None;
            }
        });
    }

    fn player_device_picker_row(
        &mut self,
        ui: &mut egui::Ui,
        slot: PlayerSlot<'_>,
        snap: &DeviceSnapshot<'_>,
        o: &mut GameOptions,
    ) {
        let cur = o.split_input(slot.index);
        let info = resolve_device_display(&cur, o, snap);

        ui.horizontal(|ui| {
            ui.add_sized(
                vec2(64.0, 32.0),
                egui::Label::new(
                    egui::RichText::new(t!("game.input_player", n = slot.index + 1))
                        .size(13.0)
                        .color(TEXT2),
                ),
            );
            let detect_w = 32.0;
            let picker_w =
                (ui.available_width() - detect_w - ui.spacing().item_spacing.x).max(100.0);
            let (rect, resp) = ui.allocate_exact_size(vec2(picker_w, 32.0), Sense::click());
            let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let id = ui.make_persistent_id(("split-device-picker", slot.key, slot.index));
            let popup_id = id.with("popup");
            if resp.clicked() {
                egui::Popup::toggle_id(ui.ctx(), popup_id);
            }
            let hot_bool = resp.hovered()
                || widgets::is_focused(&resp)
                || egui::Popup::is_id_open(ui.ctx(), popup_id);
            let hot = theme::anim(ui.ctx(), id.with("hot"), hot_bool);
            let p = ui.painter();
            p.rect_filled(rect, 9.0, theme::mix(theme::FIELD, theme::CARD_HI, hot));
            let top_hi = Rect::from_min_size(
                rect.min + vec2(9.0, 1.0),
                vec2((rect.width() - 18.0).max(0.0), 1.0),
            );
            p.rect_filled(
                top_hi,
                0.5,
                Color32::from_white_alpha((10.0 + 12.0 * hot) as u8),
            );
            let border = if info.is_offline {
                theme::WARN.gamma_multiply(0.45 + 0.25 * hot)
            } else {
                theme::mix(theme::line(), theme::line_strong(), hot)
            };
            p.rect_stroke(
                rect,
                9.0,
                egui::Stroke::new(1.0, border),
                egui::StrokeKind::Inside,
            );
            let mut left_x = rect.left() + 10.0;
            if let Some(ic) = info.icon {
                let col = if info.parsed == peerparty_launcher_rt::launch_types::SlotInput::Auto {
                    ACCENT_HI
                } else {
                    TEXT2
                };
                ic.paint(p, pos2(left_x + 6.0, rect.center().y), 13.5, col);
                left_x += 20.0;
            } else if let Some(col) = info.dot {
                fx::dot(p, pos2(left_x + 5.0, rect.center().y), 3.5, col);
                left_x += 16.0;
            }
            // Right side: down chevron + optional mini badge.
            let mut right_x = rect.right() - 14.0;
            let cv = pos2(right_x, rect.center().y);
            let st = egui::Stroke::new(1.5, theme::mix(TEXT3, TEXT, hot));
            p.line_segment([cv + vec2(-3.5, -1.5), cv + vec2(0.0, 2.0)], st);
            p.line_segment([cv + vec2(0.0, 2.0), cv + vec2(3.5, -1.5)], st);
            right_x -= 12.0;
            if !info.badge.is_empty() {
                let bcol = if info.is_offline { theme::WARN } else { TEXT3 };
                let bgal = p.layout_no_wrap(info.badge, theme::font(11.0), bcol);
                let bw = bgal.size().x + 10.0;
                if right_x - bw > left_x + 48.0 {
                    let br = Rect::from_min_size(
                        pos2(right_x - bw, rect.center().y - 9.0),
                        vec2(bw, 18.0),
                    );
                    p.rect_filled(
                        br,
                        5.0,
                        if info.is_offline {
                            theme::WARN.gamma_multiply(0.14)
                        } else {
                            Color32::from_white_alpha(10)
                        },
                    );
                    p.galley(
                        pos2(br.left() + 5.0, br.center().y - bgal.size().y / 2.0),
                        bgal,
                        bcol,
                    );
                    right_x -= bw + 6.0;
                }
            }
            let text_rect = Rect::from_min_max(
                pos2(left_x, rect.top()),
                pos2(right_x.max(left_x + 12.0), rect.bottom()),
            );
            let mut job = egui::text::LayoutJob::simple_singleline(
                info.label.clone(),
                theme::font(13.0),
                TEXT,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(text_rect.width());
            let g = p.layout_job(job);
            let truncated = g.elided
                || matches!(
                    info.parsed,
                    peerparty_launcher_rt::launch_types::SlotInput::Custom(_)
                );
            p.with_clip_rect(text_rect).galley(
                pos2(text_rect.left(), rect.center().y - g.size().y / 2.0),
                g,
                TEXT,
            );
            widgets::ring(ui, &resp, 9.0);
            let resp = if truncated {
                resp.on_hover_text(&info.label)
            } else {
                resp
            };

            // Dropdown popup with quick modes, live connected devices, and Detect.
            let max_pop_w =
                (ui.ctx().content_rect().right() - resp.rect.left() - 8.0).max(picker_w);
            let pop_w = picker_w.max(264.0).min(max_pop_w);
            egui::Popup::from_response(&resp)
                .id(popup_id)
                .open_memory(None)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .width(pop_w)
                .show(|ui| {
                    ui.set_min_width(pop_w - 8.0);
                    self.player_device_popup(ui, slot, &cur, snap.pads, o);
                });

            // Compact live-detect target button beside the dropdown.
            let (dr, dresp) = ui.allocate_exact_size(vec2(detect_w, 32.0), Sense::click());
            let dresp = dresp.on_hover_cursor(egui::CursorIcon::PointingHand);
            let dhot = theme::anim(
                ui.ctx(),
                dresp.id.with("hot"),
                dresp.hovered() || widgets::is_focused(&dresp),
            );
            let dp = ui.painter();
            dp.rect_filled(dr, 9.0, theme::mix(theme::FIELD, theme::CARD_HI, dhot));
            let top_hi = Rect::from_min_size(
                dr.min + vec2(9.0, 1.0),
                vec2((dr.width() - 18.0).max(0.0), 1.0),
            );
            dp.rect_filled(
                top_hi,
                0.5,
                Color32::from_white_alpha((10.0 + 12.0 * dhot) as u8),
            );
            dp.rect_stroke(
                dr,
                9.0,
                egui::Stroke::new(
                    1.0,
                    theme::mix(theme::line(), ACCENT.gamma_multiply(0.65), dhot),
                ),
                egui::StrokeKind::Inside,
            );
            let col = theme::mix(TEXT2, ACCENT_HI, dhot);
            let c = dr.center();
            dp.circle_stroke(c, 5.5, egui::Stroke::new(1.4, col));
            dp.circle_filled(c, 2.0, col);
            widgets::ring(ui, &dresp, 9.0);
            if dresp.on_hover_text(t!("game.input_detect_tip")).clicked() {
                self.nav.binding_input = Some((slot.key.to_string(), slot.index, false));
            }
        });
    }

    fn player_device_popup(
        &mut self,
        ui: &mut egui::Ui,
        slot: PlayerSlot<'_>,
        cur: &str,
        devices: &[DeviceInfo],
        o: &mut GameOptions,
    ) {
        let mut quick = |token: &str, icon: Icon, label: &str, sub: &str| {
            let selected = cur == token;
            if device_menu_row(ui, Some(icon), None, label, "", selected, None)
                .on_hover_text(sub)
                .clicked()
            {
                o.set_split_device(slot.index, token, None);
                ui.close();
            }
        };
        quick(
            "auto",
            Icon::Bolt,
            t!("game.input_auto"),
            t!("game.input_auto_sub"),
        );
        quick(
            "kbm",
            Icon::Keyboard,
            t!("game.input_kbm"),
            t!("game.input_kbm_sub"),
        );
        quick(
            "pad",
            Icon::Gamepad,
            t!("game.input_any_pad"),
            t!("game.input_any_pad_sub"),
        );
        widgets::divider(ui);
        ui.label(
            egui::RichText::new(t!("game.input_connected"))
                .size(11.5)
                .color(TEXT3),
        );
        if devices.is_empty() {
            ui.add_space(2.0);
            ui.label(
                egui::RichText::new(t!("game.input_none_found"))
                    .size(12.5)
                    .color(TEXT3),
            );
            ui.add_space(2.0);
        } else {
            widgets::vscroll().max_height(220.0).show(ui, |ui| {
                for dev in devices {
                    let owns_dev = |s: usize| {
                        o.split_input(s) == dev.id
                            || o.split_profile(s).pads.iter().any(|p| {
                                matches!(p, peerparty_launcher_rt::launch_types::PadPortBinding::Pinned(pin) if pin.to_token() == dev.id)
                            })
                    };
                    let selected = owns_dev(slot.index);
                    let other_owner = (0..slot.count)
                        .find(|&j| j != slot.index && owns_dev(j))
                        .map(|j| t!("game.input_assigned_to", n = j + 1));
                    let dot = if dev.active {
                        theme::GOOD
                    } else {
                        theme::GOOD.gamma_multiply(0.55)
                    };
                    if device_menu_row(
                        ui,
                        None,
                        Some(dot),
                        &dev.label,
                        &dev.badge,
                        selected,
                        other_owner.as_deref(),
                    )
                    .clicked()
                    {
                        o.set_split_device(slot.index, &dev.id, Some(&dev.label));
                        ui.close();
                    }
                }
            });
        }
        widgets::divider(ui);
        if device_menu_row(
            ui,
            Some(Icon::Search),
            None,
            t!("game.input_detect"),
            "",
            false,
            None,
        )
        .clicked()
        {
            self.nav.binding_input = Some((slot.key.to_string(), slot.index, false));
            ui.close();
        }
    }
}

/// Header row 2: compact live hardware pill (pads + KB + mice) on its own row so it
/// never collides with the title or clips the right edge of the narrow game panel.
fn player_devices_hardware_pill(
    ui: &mut egui::Ui,
    snap: &DeviceSnapshot<'_>,
    kb_count: usize,
    mouse_count: usize,
) {
    ui.add_space(4.0);
    let any_act = snap.pads.iter().any(|d| d.active) || snap.kbm.iter().any(|d| d.active);
    let mut parts: Vec<String> = Vec::new();
    if !snap.pads.is_empty() {
        parts.push(t!("game.input_count", n = snap.pads.len()));
    }
    if kb_count > 1 {
        parts.push(t!("game.input_kb_count", n = kb_count));
    }
    if mouse_count > 1 {
        parts.push(t!("game.input_mouse_count", n = mouse_count));
    }
    let (dot_col, pill_text, tip) = if parts.is_empty() {
        (
            TEXT3,
            t!("game.input_none_found").to_string(),
            String::new(),
        )
    } else {
        let mut tip_lines: Vec<String> = snap
            .pads
            .iter()
            .map(|d| format!("{} ({})", d.label, d.badge))
            .collect();
        tip_lines.extend(
            snap.kbm
                .iter()
                .map(|d| format!("{} ({})", d.label, d.badge)),
        );
        (
            if any_act {
                theme::GOOD
            } else {
                theme::GOOD.gamma_multiply(0.75)
            },
            parts.join(" · "),
            tip_lines.join("\n"),
        )
    };
    let tcol = if parts.is_empty() { TEXT3 } else { TEXT2 };
    let max_pill_w = ui.available_width();
    let mut job = egui::text::LayoutJob::simple_singleline(pill_text, theme::font(11.0), tcol);
    job.wrap = egui::text::TextWrapping::truncate_at_width((max_pill_w - 22.0).max(40.0));
    let galley = ui.painter().layout_job(job);
    let pw = (galley.size().x + 22.0).min(max_pill_w);
    let (pr, presp) = ui.allocate_exact_size(vec2(pw, 20.0), Sense::hover());
    let p = ui.painter();
    p.rect_filled(pr, 10.0, theme::FIELD);
    let phi = Rect::from_min_size(
        pr.min + vec2(8.0, 1.0),
        vec2((pr.width() - 16.0).max(0.0), 1.0),
    );
    p.rect_filled(phi, 0.5, Color32::from_white_alpha(14));
    p.rect_stroke(
        pr,
        10.0,
        egui::Stroke::new(1.0, theme::line()),
        egui::StrokeKind::Inside,
    );
    fx::dot(p, pos2(pr.left() + 8.0, pr.center().y), 3.0, dot_col);
    p.with_clip_rect(pr.shrink2(vec2(4.0, 0.0))).galley(
        pos2(pr.left() + 15.0, pr.center().y - galley.size().y / 2.0),
        galley,
        tcol,
    );
    if !tip.is_empty() {
        presp.on_hover_text(tip);
    }
}

fn player_devices_multi_kbm_banner(ui: &mut egui::Ui) -> bool {
    let mut open_stage = false;
    ui.add_space(6.0);
    let ban_out = egui::Frame::new()
        .fill(ACCENT.gamma_multiply(0.10))
        .stroke(egui::Stroke::new(1.0, ACCENT.gamma_multiply(0.32)))
        .corner_radius(egui::CornerRadius::same(9))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let (ir, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
                Icon::Keyboard.paint(ui.painter(), ir.center(), 13.0, ACCENT_HI);
                ui.add(
                    egui::Label::new(
                        egui::RichText::new(t!("game.input_multi_banner"))
                            .size(11.5)
                            .color(TEXT2),
                    )
                    .wrap(),
                );
            });
            ui.add_space(6.0);
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if widgets::button(
                    ui,
                    None,
                    t!("game.input_configure"),
                    widgets::Kind::Secondary,
                )
                .clicked()
                {
                    open_stage = true;
                }
            });
        });
    let br = ban_out.response.rect;
    let bhi = Rect::from_min_size(
        br.min + vec2(9.0, 1.0),
        vec2((br.width() - 18.0).max(0.0), 1.0),
    );
    ui.painter()
        .rect_filled(bhi, 0.5, Color32::from_white_alpha(20));
    open_stage
}

fn resolve_device_display(
    cur: &str,
    o: &GameOptions,
    snap: &DeviceSnapshot<'_>,
) -> DeviceDisplayInfo {
    let parsed = peerparty_launcher_rt::launch_types::SlotInput::named(cur).unwrap_or_default();
    let (icon, dot, label, badge, is_offline) = match parsed {
        peerparty_launcher_rt::launch_types::SlotInput::Auto => (
            Some(Icon::Bolt),
            None,
            t!("game.input_auto").to_string(),
            String::new(),
            false,
        ),
        peerparty_launcher_rt::launch_types::SlotInput::KeyboardMouse => (
            Some(Icon::Keyboard),
            None,
            t!("game.input_kbm").to_string(),
            String::new(),
            false,
        ),
        peerparty_launcher_rt::launch_types::SlotInput::Controller => (
            Some(Icon::Gamepad),
            None,
            t!("game.input_any_pad").to_string(),
            String::new(),
            false,
        ),
        peerparty_launcher_rt::launch_types::SlotInput::Device(_) => {
            match snap.pads.iter().find(|d| d.id == cur) {
                Some(dev) => {
                    let col = if dev.active {
                        theme::GOOD
                    } else {
                        theme::GOOD.gamma_multiply(0.75)
                    };
                    (None, Some(col), dev.label.clone(), dev.badge.clone(), false)
                }
                None => {
                    let saved = o
                        .split_input_names
                        .get(cur)
                        .cloned()
                        .unwrap_or_else(|| cur.to_string());
                    (
                        None,
                        Some(theme::WARN),
                        saved,
                        t!("game.input_offline").to_string(),
                        true,
                    )
                }
            }
        }
        peerparty_launcher_rt::launch_types::SlotInput::Custom(ref prof) => {
            let chips = input_stage::profile_chips(prof, &o.split_input_names, snap.pads, snap.kbm);
            let icon = chips.first().map_or(Icon::Sliders, |c| c.0);
            let label = chips
                .into_iter()
                .map(|c| c.1)
                .collect::<Vec<_>>()
                .join(" + ");
            (Some(icon), None, label, String::new(), false)
        }
    };
    DeviceDisplayInfo {
        icon,
        dot,
        label,
        badge,
        is_offline,
        parsed,
    }
}

/// One row in the split-screen device picker popup: optional icon or status dot, label,
/// optional badge and current-owner pill (`P2`), plus checkmark when selected.
fn device_menu_row(
    ui: &mut egui::Ui,
    icon: Option<Icon>,
    dot: Option<Color32>,
    label: &str,
    badge: &str,
    selected: bool,
    owner: Option<&str>,
) -> egui::Response {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 30.0), Sense::click());
    let resp = resp.on_hover_cursor(egui::CursorIcon::PointingHand);
    let hot = theme::anim(
        ui.ctx(),
        resp.id.with("hot"),
        resp.hovered() || widgets::is_focused(&resp),
    );
    let sel = theme::anim(ui.ctx(), resp.id.with("sel"), selected);
    let press = theme::anim(
        ui.ctx(),
        resp.id.with("down"),
        resp.is_pointer_button_down_on(),
    );
    let p = ui.painter();
    if sel > 0.01 {
        p.rect_filled(
            rect,
            7.0,
            ACCENT.gamma_multiply((0.18 + 0.08 * hot + 0.06 * press) * sel),
        );
        let top_hi = Rect::from_min_size(
            rect.min + vec2(7.0, 1.0),
            vec2((rect.width() - 14.0).max(0.0), 1.0),
        );
        p.rect_filled(top_hi, 0.5, Color32::from_white_alpha((26.0 * sel) as u8));
        p.rect_stroke(
            rect,
            7.0,
            egui::Stroke::new(1.0, ACCENT_HI.gamma_multiply((0.36 + 0.20 * hot) * sel)),
            egui::StrokeKind::Inside,
        );
    } else if hot > 0.01 || press > 0.01 {
        p.rect_filled(
            rect,
            7.0,
            Color32::from_white_alpha((14.0 * hot + 10.0 * press) as u8),
        );
    }
    let cy = rect.center().y + 0.6 * press;
    let mut left_x = rect.left() + 8.0;
    if let Some(ic) = icon {
        ic.paint(
            p,
            pos2(left_x + 6.0, cy),
            13.5,
            if selected {
                ACCENT_HI
            } else {
                theme::mix(TEXT2, TEXT, hot)
            },
        );
        left_x += 20.0;
    } else if let Some(col) = dot {
        fx::dot(p, pos2(left_x + 5.0, cy), 3.5, col);
        left_x += 16.0;
    }
    let mut right_x = rect.right() - 8.0;
    if selected {
        Icon::Check.paint(p, pos2(right_x - 6.0, cy), 13.0, ACCENT_HI);
        right_x -= 18.0;
    }
    if let Some(own) = owner {
        let g = p.layout_no_wrap(own.to_string(), theme::strong(10.5), ACCENT_HI);
        let bw = g.size().x + 10.0;
        let br = Rect::from_min_size(pos2(right_x - bw, cy - 8.5), vec2(bw, 17.0));
        p.rect_filled(br, 5.0, ACCENT.gamma_multiply(0.18));
        p.galley(
            pos2(br.left() + 5.0, br.center().y - g.size().y / 2.0),
            g,
            ACCENT_HI,
        );
        right_x -= bw + 5.0;
    }
    if !badge.is_empty() {
        let g = p.layout_no_wrap(badge.to_string(), theme::font(11.0), TEXT3);
        let bw = g.size().x + 10.0;
        if right_x - bw > left_x + 48.0 {
            let br = Rect::from_min_size(pos2(right_x - bw, cy - 8.5), vec2(bw, 17.0));
            p.rect_filled(br, 5.0, Color32::from_white_alpha(10));
            p.galley(
                pos2(br.left() + 5.0, br.center().y - g.size().y / 2.0),
                g,
                TEXT3,
            );
            right_x -= bw + 5.0;
        }
    }
    let fg = theme::mix(theme::mix(TEXT2, TEXT, hot.max(0.75)), Color32::WHITE, sel);
    let text_rect = Rect::from_min_max(
        pos2(left_x, rect.top()),
        pos2(right_x.max(left_x + 16.0), rect.bottom()),
    );
    let font = if selected {
        theme::strong(13.0)
    } else {
        theme::font(13.0)
    };
    let mut job = egui::text::LayoutJob::simple_singleline(label.to_string(), font, fg);
    job.wrap = egui::text::TextWrapping::truncate_at_width(text_rect.width());
    let g = p.layout_job(job);
    let elided = g.elided;
    p.with_clip_rect(text_rect)
        .galley(pos2(text_rect.left(), cy - g.size().y / 2.0), g, fg);
    widgets::ring(ui, &resp, 7.0);
    if elided {
        resp.on_hover_text(label)
    } else {
        resp
    }
}

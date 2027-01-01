//! Live Companion Screen virtual Display 2 card for the Unified Shell (`Players` tab).
//!
//! Displays a 1-click Start/Stop toggle, crisp scannable QR code (`peerparty_sys::qr`),
//! 6-character manual PIN, Copy URL button, HTTP vs HTTPS (WebGPU/WebCodecs/Gamepad)
//! toggle, VR latency/quality preset switcher, remote input forwarding switch, quick
//! "Move P2 here" pane assignment buttons, and live glass-to-glass streaming telemetry.

use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Sense, Vec2, vec2};

use crate::{ShellAction, ShellCompanionView, ShellSessionView, ShellUi};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::theme::{self, ACCENT, ACCENT_HI, GOOD, TEXT, TEXT2, TEXT3, WARN};
use peerparty_ui_kit::widgets::{self, Kind};

impl ShellUi {
    /// Draws the interactive Companion Screen card inside the in-game `Players` panel
    /// (only shown for multi-player split-screen sessions).
    pub(super) fn draw_companion_screen_section(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        actions: &mut Vec<ShellAction>,
    ) {
        if self.single_copy || view.session.total_players < 2 {
            return;
        }
        let c = &view.chrome.companion;
        ui.push_id("companion-screen-card", |ui| {
            widgets::card(ui, |ui| {
                ui.set_width(ui.available_width());
                draw_header_row(ui, c, actions);
                if !c.active {
                    ui.add_space(4.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(t!("companion.card_sub"))
                                .size(12.0)
                                .color(TEXT3),
                        )
                        .wrap(),
                    );
                    return;
                }

                widgets::divider(ui);
                if c.connected {
                    draw_connected_banner(ui, c, actions);
                    ui.add_space(8.0);
                }

                // QR code + Pairing PIN + URL controls side by side
                draw_pairing_body(ui, c, actions);
                ui.add_space(8.0);
                widgets::divider(ui);

                // Quick pane routing ("Display 2: Streaming P2" + Move P1..PN pills)
                draw_pane_routing_row(ui, view, c, actions);
                ui.add_space(6.0);

                // Streaming quality preset + HTTPS/HTTP + Remote input switches
                draw_controls_row(ui, c, actions);
            });
        });
        ui.add_space(10.0);
    }
}

fn draw_header_row(ui: &mut egui::Ui, c: &ShellCompanionView, actions: &mut Vec<ShellAction>) {
    ui.horizontal(|ui| {
        ui.label(
            RichText::new(t!("companion.title"))
                .font(theme::strong(14.0))
                .color(TEXT),
        );
        if let Some(m) = c.monitor_index {
            pill_badge(
                ui,
                &t!("companion.display_badge", n = m + 1),
                ACCENT_HI,
                Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 44),
            );
        }
        if c.active {
            if c.connected {
                pill_badge(
                    ui,
                    t!("companion.status_connected"),
                    GOOD,
                    Color32::from_rgba_unmultiplied(GOOD.r(), GOOD.g(), GOOD.b(), 36),
                );
            } else {
                pill_badge(
                    ui,
                    t!("companion.status_waiting"),
                    WARN,
                    Color32::from_rgba_unmultiplied(WARN.r(), WARN.g(), WARN.b(), 32),
                );
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut active = c.active;
            if widgets::switch(ui, &mut active).changed() {
                actions.push(ShellAction::ToggleCompanion(active));
            }
        });
    });
}

fn draw_connected_banner(
    ui: &mut egui::Ui,
    c: &ShellCompanionView,
    actions: &mut Vec<ShellAction>,
) {
    let dev = if c.device_name.is_empty() {
        t!("companion.device_generic")
    } else {
        c.device_name.as_str()
    };
    let mbps = c.wire_kbps as f32 / 1000.0;
    let metrics = format!(
        "{}×{} @{}Hz · {:.1} ms RTT · {:.0} fps · {:.1} Mbps",
        c.viewport.0, c.viewport.1, c.refresh_hz, c.rtt_ms, c.fps, mbps
    );
    let renderer = if c.renderer.is_empty() {
        "Browser GPU"
    } else {
        c.renderer.as_str()
    };
    let enc_cap = if c.encoder.is_empty() {
        0
    } else {
        c.encoder.len() + 3
    };
    let mut pipeline = String::with_capacity(renderer.len() + 4 + c.codec.len() + enc_cap);
    pipeline.push_str(renderer);
    pipeline.push_str(" · ");
    pipeline.push_str(&c.codec);
    if !c.encoder.is_empty() {
        pipeline.push_str(" (");
        pipeline.push_str(&c.encoder);
        pipeline.push(')');
    }
    egui::Frame::new()
        .fill(Color32::from_rgba_unmultiplied(
            GOOD.r(),
            GOOD.g(),
            GOOD.b(),
            20,
        ))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(dev).font(theme::strong(13.0)).color(TEXT));
                        if c.has_remote_gamepad {
                            pill_badge(
                                ui,
                                t!("companion.remote_pad_badge"),
                                GOOD,
                                Color32::from_rgba_unmultiplied(GOOD.r(), GOOD.g(), GOOD.b(), 40),
                            );
                        }
                    });
                    ui.label(RichText::new(metrics).size(11.5).color(TEXT2));
                    ui.label(RichText::new(pipeline).size(11.0).color(TEXT3));
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if widgets::button(ui, None, t!("companion.disconnect"), Kind::Secondary)
                        .clicked()
                    {
                        actions.push(ShellAction::DisconnectCompanion);
                    }
                });
            });
        });
}

fn draw_pairing_body(ui: &mut egui::Ui, c: &ShellCompanionView, actions: &mut Vec<ShellAction>) {
    ui.horizontal_top(|ui| {
        paint_qr_code(ui, &c.qr_url, 132.0);
        ui.add_space(10.0);
        ui.vertical(|ui| {
            ui.add(
                egui::Label::new(
                    RichText::new(t!("companion.scan_hint"))
                        .size(12.0)
                        .color(TEXT2),
                )
                .wrap(),
            );
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(t!("companion.pin_label"))
                        .size(12.0)
                        .color(TEXT3),
                );
                pill_badge(
                    ui,
                    &c.pin,
                    ACCENT_HI,
                    Color32::from_rgba_unmultiplied(ACCENT.r(), ACCENT.g(), ACCENT.b(), 52),
                );
            });
            ui.add_space(4.0);
            // Display short host URL (without full secret token cluttering narrow widths).
            let short_url = c.qr_url.split('#').next().unwrap_or(&c.qr_url);
            ui.add(
                egui::Label::new(RichText::new(short_url).size(11.5).color(TEXT3).monospace())
                    .wrap(),
            );
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                if widgets::button(
                    ui,
                    Some(Icon::Copy),
                    t!("companion.copy_url"),
                    Kind::Secondary,
                )
                .clicked()
                {
                    ui.ctx().copy_text(c.qr_url.clone());
                    actions.push(ShellAction::CopyCompanionUrl(c.qr_url.clone()));
                }
                let proto_lbl = if c.prefer_https {
                    t!("companion.mode_https")
                } else {
                    t!("companion.mode_http")
                };
                if widgets::button(ui, None, proto_lbl, Kind::Secondary)
                    .on_hover_text(t!("companion.mode_tip"))
                    .clicked()
                {
                    actions.push(ShellAction::SetCompanionHttps(!c.prefer_https));
                }
            });
        });
    });
}

fn draw_pane_routing_row(
    ui: &mut egui::Ui,
    view: &ShellSessionView,
    c: &ShellCompanionView,
    actions: &mut Vec<ShellAction>,
) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(t!("companion.send_player"))
                .size(12.0)
                .color(TEXT2),
        );
        let count = view.session.players.len().max(view.session.total_players);
        for i in 0..count {
            let assigned = c.assigned_panes.contains(&i);
            let label = format!("P{}", i + 1);
            let kind = if assigned {
                Kind::Primary
            } else {
                Kind::Secondary
            };
            if widgets::button(ui, None, &label, kind).clicked() {
                if assigned {
                    actions.push(ShellAction::MovePaneFromCompanion(i));
                } else {
                    actions.push(ShellAction::MovePaneToCompanion(i));
                }
            }
        }
    });
}

fn draw_controls_row(ui: &mut egui::Ui, c: &ShellCompanionView, actions: &mut Vec<ShellAction>) {
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(t!("companion.quality_label"))
                .size(12.0)
                .color(TEXT2),
        );
        for (wire, label) in [
            ("ultra_low_latency", t!("companion.quality_low_latency")),
            ("balanced", t!("companion.quality_balanced")),
            ("crisp", t!("companion.quality_crisp")),
        ] {
            let active = c.preset == wire;
            let kind = if active {
                Kind::Primary
            } else {
                Kind::Secondary
            };
            if widgets::button(ui, None, label, kind).clicked() && !active {
                actions.push(ShellAction::SetCompanionQuality(wire.to_string()));
            }
        }
    });
    ui.add_space(6.0);
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.label(
                RichText::new(t!("companion.remote_input"))
                    .size(12.5)
                    .color(TEXT),
            );
            ui.label(
                RichText::new(t!("companion.remote_input_sub"))
                    .size(11.0)
                    .color(TEXT3),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut on = c.input_enabled;
            if widgets::switch(ui, &mut on).changed() {
                actions.push(ShellAction::SetCompanionInputEnabled(on));
            }
        });
    });
}

fn pill_badge(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    egui::Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(99))
        .inner_margin(egui::Margin::symmetric(8, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).font(theme::strong(11.0)).color(fg));
        });
}

/// Paints a crisp scannable QR code with a standard 4-module white quiet zone.
pub(crate) fn paint_qr_code(ui: &mut egui::Ui, text: &str, target_size: f32) {
    let Some(qr) = peerparty_sys::qr::QrCode::encode(text.as_bytes()) else {
        return;
    };
    let n = qr.size();
    let q = 4usize;
    let total = n + q * 2;
    let cell = (target_size / total as f32).floor().max(2.0);
    let side = cell * total as f32;
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(6), Color32::WHITE);
    for y in 0..n {
        for x in 0..n {
            if qr.get(x, y) {
                let min = rect.min + vec2((x + q) as f32 * cell, (y + q) as f32 * cell);
                p.rect_filled(
                    Rect::from_min_size(min, Vec2::splat(cell)),
                    CornerRadius::ZERO,
                    Color32::BLACK,
                );
            }
        }
    }
}

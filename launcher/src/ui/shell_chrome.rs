//! Unified Shell Chrome re-exports from `peerparty_launcher_ui_kit::shell_chrome`
//! plus the Windows launching-session shell preview that coordinates with `ShellUi`.

pub use peerparty_launcher_ui_kit::shell_chrome::*;

#[cfg(windows)]
use eframe::egui::{
    self, Color32, CornerRadius, Margin, Rect, RichText, Sense, Stroke, StrokeKind, pos2, vec2,
};

#[cfg(windows)]
use crate::host::pad::Style;
#[cfg(windows)]
use crate::t;
#[cfg(windows)]
use crate::ui::fx;
#[cfg(windows)]
use crate::ui::icons::Icon;
#[cfg(windows)]
use crate::ui::theme::{self, ACCENT, ACCENT_HI, CARD_HI, GOOD, TEXT, TEXT2, TEXT3};
#[cfg(windows)]
use crate::ui::widgets;

/// to the default split-screen preset for `player_count`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn launching_slots_from_args(
    args: &[String],
    player_count: usize,
) -> Vec<peerparty_protocol::session::PaneSlot> {
    let count = player_count.max(1);
    let layout_arg = args
        .windows(2)
        .find(|w| w[0] == "--layout")
        .map(|w| w[1].as_str())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--layout=")));
    let preset = layout_arg
        .and_then(crate::launch::SplitScreen::layout_named)
        .unwrap_or(match count {
            1 => peerparty_protocol::session::LayoutPreset::Single,
            2 => peerparty_protocol::session::LayoutPreset::Horizontal,
            3 => peerparty_protocol::session::LayoutPreset::TopTwo,
            _ => peerparty_protocol::session::LayoutPreset::Grid2x2,
        });
    let monitors = match &preset {
        peerparty_protocol::session::LayoutPreset::MultiMonitor => count,
        peerparty_protocol::session::LayoutPreset::Slots(s) => s
            .iter()
            .map(|slot| usize::from(slot.monitor) + 1)
            .max()
            .unwrap_or(1),
        _ => 1,
    };
    preset.to_slots_for(count, monitors)
}

/// Whether `--stagger` in `args` leaves copies 1..N queued until copy 0 is ready
/// (true by default for 2+ players unless `--stagger 0` / `--stagger=0` is passed).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn launching_is_staggered(args: &[String], player_count: usize) -> bool {
    if player_count <= 1 {
        return false;
    }
    let stagger_arg = args
        .windows(2)
        .find(|w| w[0] == "--stagger")
        .map(|w| w[1].as_str())
        .or_else(|| args.iter().find_map(|a| a.strip_prefix("--stagger=")));
    !matches!(stagger_arg.map(str::trim), Some("0"))
}

/// Renders the seamless "Launching Session" view inside the desktop GPU shell window
/// while split-screen hooks extract and game copies boot — matching `ShellUi`'s `Session`
/// tab pixel-for-pixel so the transition into the live compositor has zero vanish or flash.
/// Returns `(cancelled, chrome_action, drag_rect)`.
#[cfg(windows)]
#[allow(clippy::too_many_arguments)]
pub fn draw_launching_shell(
    ui: &mut egui::Ui,
    screen: egui::Vec2,
    game_name: &str,
    player_count: usize,
    slots: &[peerparty_protocol::session::PaneSlot],
    staggered: bool,
    lib_count: usize,
    maximized: bool,
    show_window_controls: bool,
) -> (bool, Option<WindowChromeAction>, Option<Rect>) {
    let mut cancelled = false;
    let mut chrome_action = None;
    let mut titlebar_drag_rect = None;
    let bg_p = ui.ctx().layer_painter(egui::LayerId::background());
    bg_p.rect_filled(
        Rect::from_min_size(egui::Pos2::ZERO, screen),
        0.0,
        theme::BG,
    );

    // 1. Identical 52px unified top bar with Library / Players / Settings pinned
    // on the left in their exact idle positions and live session tabs to their right.
    let lib_badge = (lib_count > 0).then(|| lib_count.to_string());
    egui::Area::new(egui::Id::unique("launching-top-bar"))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .fixed_pos(egui::Pos2::ZERO)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(vec2(screen.x, TOP_BAR_H));
            ui.set_max_size(vec2(screen.x, TOP_BAR_H));
            let bar_rect = Rect::from_min_size(egui::Pos2::ZERO, vec2(screen.x, TOP_BAR_H));
            top_bar_backdrop(ui, bar_rect, 248);
            egui::Frame::new()
                .inner_margin(Margin::symmetric(16, 0))
                .show(ui, |ui| {
                    ui.set_min_height(TOP_BAR_H);
                    ui.horizontal_centered(|ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        brand_header(ui, "PeerParty", true);
                        ui.add_space(10.0);
                        // Dedicated salt so the active Players pill starts settled on Players instead
                        // of sliding from Library on the reused launcher `egui::Context` and snapping
                        // when `ShellUi` takes over.
                        let mut tab_strip = TabStrip::begin(ui, "launching-top-tabs");
                        for (idx, (icon, label)) in [
                            (Icon::Library, t!("nav.library")),
                            (Icon::People, t!("nav.together")),
                            (Icon::Settings, t!("nav.settings")),
                            (Icon::Grid, t!("shell.tab_layout")),
                            (Icon::Gamepad, t!("shell.tab_inputs")),
                            (Icon::Bolt, t!("shell.tab_performance")),
                        ]
                        .into_iter()
                        .enumerate()
                        {
                            if idx == 3 {
                                top_bar_divider(ui);
                            }
                            let badge = if idx == 0 { lib_badge.as_deref() } else { None };
                            let _ = tab_pill_in_strip(
                                ui,
                                &mut tab_strip,
                                Some(icon),
                                label,
                                badge,
                                false,
                                idx == 1,
                            );
                        }
                        tab_strip.finish(ui);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if show_window_controls {
                                ui.spacing_mut().item_spacing.x = 4.0;
                                chrome_action = window_controls(ui, maximized);
                                ui.add_space(6.0);
                            } else {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                // Mirror `ShellUi`'s right-side Resume CTA slot at full visual parity
                                // so neither the button contrast nor the status pill jumps on handoff.
                                let _ = resume_button(ui, t!("shell.resume"));
                            }
                            if let Some(pill) = fit_session_status(
                                ui,
                                game_name,
                                player_count,
                                0.0,
                                ui.available_width(),
                            ) {
                                status_pill(ui, &pill, Some(GOOD), false);
                            }
                            if show_window_controls {
                                let mut drag_rect = ui.available_rect_before_wrap();
                                drag_rect.min.y = bar_rect.min.y;
                                drag_rect.max.y = bar_rect.max.y;
                                if drag_rect.width() > 4.0 {
                                    titlebar_drag_rect = Some(drag_rect);
                                }
                            }
                        });
                    });
                });
        });

    // 2. Framed Live Stage preview on the left (exact `compute_stage_rect` + dark split-screen
    // placeholder panes + bottom status pill matching `ShellUi`'s `Players` tab).
    let stage = crate::host::shell_ui::compute_stage_rect(
        screen,
        crate::host::shell_ui::ShellTab::Players,
        1.0,
    );
    let count = player_count.max(1);
    let fallback_slots;
    let preview_slots = if slots.is_empty() {
        fallback_slots = launching_slots_from_args(&[], count);
        fallback_slots.as_slice()
    } else {
        slots
    };
    if stage.width() > 60.0 && stage.height() > 40.0 {
        for (i, slot) in preview_slots.iter().enumerate() {
            if slot.monitor != 0 {
                continue;
            }
            let mapped = crate::host::shell_ui::map_slot_to_stage(slot, stage);
            if mapped.width() < 24.0 || mapped.height() < 16.0 {
                continue;
            }
            let card = mapped.shrink(2.0);
            let fill = Color32::from_rgba_unmultiplied(16, 20, 30, 238);
            bg_p.rect_filled(card, 6.0, fill);
            bg_p.rect_stroke(
                card,
                6.0,
                Stroke::new(1.0, theme::line()),
                StrokeKind::Inside,
            );
            let waiting = staggered && i > 0;
            let (lbl, col) = if waiting {
                (t!("shell.pane_waiting", n = i + 1), TEXT3)
            } else {
                (t!("shell.pane_starting", n = i + 1), TEXT2)
            };
            let max_w = (card.width() - 16.0).max(20.0);
            let mut font_px = (card.height() * 0.065).clamp(10.0, 15.0);
            let mut gal = bg_p.layout_no_wrap(lbl.clone(), theme::strong(font_px), col);
            if gal.size().x > max_w {
                font_px = (font_px * (max_w / gal.size().x.max(1.0))).clamp(9.0, 15.0);
                gal = bg_p.layout(lbl, theme::strong(font_px), col, max_w);
            }
            let clipped = bg_p.with_clip_rect(card);
            clipped.galley(card.center() - gal.size() * 0.5, gal, col);
        }
    }
    bg_p.rect_stroke(
        stage.expand(4.0),
        CornerRadius::same(13),
        Stroke::new(3.0, ACCENT.gamma_multiply(0.18)),
        StrokeKind::Outside,
    );
    bg_p.rect_stroke(
        stage.expand(1.5),
        CornerRadius::same(10),
        Stroke::new(1.8, ACCENT.gamma_multiply(0.62)),
        StrokeKind::Outside,
    );
    if stage.width() > 180.0 {
        let pill_bg = Color32::from_rgba_unmultiplied(18, 22, 32, 238);
        let lbl = t!(
            "shell.starting_players",
            game = game_name,
            live = 0,
            total = count
        );
        let gal = bg_p.layout_no_wrap(lbl, theme::strong(12.5), TEXT);
        let pr = Rect::from_center_size(
            pos2(stage.center().x, stage.bottom() - 28.0),
            gal.size() + vec2(28.0, 16.0),
        );
        fx::shadow(&bg_p, pr, 10.0, 18, 6, 110);
        bg_p.rect_filled(pr, 10.0, pill_bg);
        let top_hi = Rect::from_min_size(
            pr.min + vec2(10.0, 1.0),
            vec2((pr.width() - 20.0).max(0.0), 1.0),
        );
        bg_p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
        bg_p.rect_stroke(pr, 10.0, Stroke::new(1.2, ACCENT), StrokeKind::Inside);
        bg_p.galley(pr.center() - gal.size() * 0.5, gal, TEXT);
    }

    // 3. Matching right-side Players panel (identical width, outer ScrollArea, spacing,
    // player rows, and bottom action row as `ShellUi::draw_players_panel`).
    let pad = (screen.x * 0.022).clamp(16.0, 32.0);
    let panel_w = (screen.x * 0.48).clamp(440.0, 680.0);
    let panel_rect = Rect::from_min_max(
        pos2(screen.x - panel_w - pad, TOP_BAR_H + 16.0),
        pos2(screen.x - pad, screen.y - BOTTOM_BAR_H - 14.0),
    );
    egui::Area::new(egui::Id::unique("launching-side-panel"))
        .order(egui::Order::Middle)
        .fade_in(false)
        .fixed_pos(panel_rect.min)
        .show(ui.ctx(), |ui| {
            ui.set_min_size(panel_rect.size());
            ui.set_max_size(panel_rect.size());
            fx::shadow(ui.painter(), panel_rect, 14.0, 24, 8, 110);
            egui::Frame::new()
                .fill(Color32::from_rgba_unmultiplied(
                    theme::SURFACE.r(),
                    theme::SURFACE.g(),
                    theme::SURFACE.b(),
                    246,
                ))
                .stroke(Stroke::new(1.0, theme::line_strong()))
                .corner_radius(CornerRadius::same(14))
                .inner_margin(Margin::same(16))
                .show(ui, |ui| {
                    let top_hi = Rect::from_min_size(
                        panel_rect.min + vec2(14.0, 1.0),
                        vec2((panel_rect.width() - 28.0).max(0.0), 1.0),
                    );
                    ui.painter()
                        .rect_filled(top_hi, 0.5, Color32::from_white_alpha(26));
                    super::widgets::vscroll()
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(t!("together.title"))
                                    .font(theme::strong(18.0))
                                    .color(TEXT),
                            );
                            ui.label(
                                RichText::new(t!("shell.launching_panel_sub"))
                                    .font(theme::font(11.5))
                                    .color(TEXT3),
                            );
                            ui.add_space(10.0);
                            section_card(
                                ui,
                                Some(t!("shell.local_players")),
                                Some(Icon::People),
                                |ui| {
                                    let colors = crate::host::layout_studio::PLAYER_COLORS;
                                    for i in 0..count {
                                        let col = colors[i % colors.len()];
                                        let row_out = egui::Frame::new()
                                            .fill(CARD_HI.gamma_multiply(0.58))
                                            .stroke(Stroke::new(1.0, theme::line()))
                                            .corner_radius(CornerRadius::same(8))
                                            .inner_margin(Margin::symmetric(10, 7))
                                            .show(ui, |ui| {
                                                ui.horizontal(|ui| {
                                                    let (bar, _) = ui.allocate_exact_size(
                                                        vec2(3.5, 22.0),
                                                        Sense::hover(),
                                                    );
                                                    ui.painter().rect_filled(bar, 2.0, col);
                                                    ui.vertical(|ui| {
                                                        ui.spacing_mut().item_spacing.y = 1.0;
                                                        ui.horizontal(|ui| {
                                                            ui.spacing_mut().item_spacing.x = 5.0;
                                                            ui.label(
                                                                RichText::new(format!(
                                                                    "P{}",
                                                                    i + 1
                                                                ))
                                                                .font(theme::strong(12.5))
                                                                .color(col),
                                                            );
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(t!(
                                                                        "overlay.player_n",
                                                                        n = i + 1
                                                                    ))
                                                                    .font(theme::strong(12.5))
                                                                    .color(TEXT),
                                                                )
                                                                .truncate(),
                                                            );
                                                        });
                                                        ui.horizontal(|ui| {
                                                            ui.spacing_mut().item_spacing.x = 5.0;
                                                            widgets::spinner(ui, 10.5, col);
                                                            ui.add(
                                                                egui::Label::new(
                                                                    RichText::new(t!(
                                                                        "studio.starting"
                                                                    ))
                                                                    .font(theme::font(10.5))
                                                                    .color(ACCENT_HI),
                                                                )
                                                                .truncate(),
                                                            );
                                                        });
                                                    });
                                                });
                                            });
                                        let rr = row_out.response.rect;
                                        let rhi = Rect::from_min_size(
                                            rr.min + vec2(8.0, 1.0),
                                            vec2((rr.width() - 16.0).max(0.0), 1.0),
                                        );
                                        ui.painter().rect_filled(
                                            rhi,
                                            0.5,
                                            Color32::from_white_alpha(14),
                                        );
                                        ui.add_space(4.0);
                                    }
                                },
                            );
                            ui.add_space(12.0);
                            ui.horizontal(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if danger_button(ui, t!("shell.cancel_launch"), false) {
                                            cancelled = true;
                                        }
                                    },
                                );
                            });
                        });
                });
        });

    // 4. Identical 34px bottom hint bar.
    egui::Area::new(egui::Id::unique("launching-bottom-bar"))
        .order(egui::Order::Foreground)
        .fade_in(false)
        .fixed_pos(pos2(0.0, screen.y - BOTTOM_BAR_H))
        .show(ui.ctx(), |ui| {
            ui.set_min_size(vec2(screen.x, BOTTOM_BAR_H));
            ui.set_max_size(vec2(screen.x, BOTTOM_BAR_H));
            let hints = [
                (None, "Ctrl+Tab", t!("shell.hint_switch_tab")),
                (None, "Shift+Tab", t!("shell.hint_resume")),
                (None, "Esc", t!("shell.hint_resume")),
            ];
            bottom_hint_bar(
                ui,
                &hints,
                Style::Xbox,
                &format!("PeerParty {}", crate::update::current_version_tag()),
            );
        });

    (cancelled, chrome_action, titlebar_drag_rect)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peerparty_protocol::session::LayoutPreset;

    #[test]
    fn launching_slots_from_args_uses_configured_layout_and_fallbacks() {
        let vertical = launching_slots_from_args(&["--layout".into(), "vertical".into()], 2);
        assert_eq!(vertical, LayoutPreset::Vertical.to_slots_for(2, 1));

        let eq_form = launching_slots_from_args(&["--layout=bottom2".into()], 3);
        assert_eq!(eq_form, LayoutPreset::BottomTwo.to_slots_for(3, 1));

        let expected_custom = LayoutPreset::Vertical.to_slots_for(2, 1);
        let formatted = LayoutPreset::format_slots(&expected_custom);
        let custom = launching_slots_from_args(&["--layout".into(), formatted], 2);
        assert_eq!(custom, expected_custom);

        let multi = launching_slots_from_args(&["--layout".into(), "monitors".into()], 2);
        assert_eq!(multi, LayoutPreset::MultiMonitor.to_slots_for(2, 2));

        let fallback_2p = launching_slots_from_args(&[], 2);
        assert_eq!(fallback_2p, LayoutPreset::Horizontal.to_slots_for(2, 1));

        let fallback_4p = launching_slots_from_args(&["--layout".into(), "unknown".into()], 4);
        assert_eq!(fallback_4p, LayoutPreset::Grid2x2.to_slots_for(4, 1));
    }

    #[test]
    fn launching_is_staggered_matches_stagger_flag() {
        assert!(!launching_is_staggered(&[], 1));
        assert!(launching_is_staggered(&[], 2));
        assert!(launching_is_staggered(
            &["--stagger".into(), "smart".into()],
            2
        ));
        assert!(launching_is_staggered(&["--stagger".into(), "3".into()], 2));
        assert!(!launching_is_staggered(
            &["--stagger".into(), "0".into()],
            2
        ));
        assert!(!launching_is_staggered(&["--stagger=0".into()], 4));
    }
}

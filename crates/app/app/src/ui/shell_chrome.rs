//! Unified Shell Chrome re-exports from `peerparty_ui_kit::shell_chrome`
//! plus the Windows launching-session shell preview that coordinates with `ShellUi`.

#[cfg(windows)]
pub use peerparty_ui_kit::shell_chrome::{
    BOTTOM_BAR_H, TOP_BAR_H, TabStrip, WindowChromeAction, bottom_hint_bar, brand_header,
    danger_button, fit_session_status, resume_button, section_card, status_pill, tab_pill_in_strip,
    top_bar_backdrop, top_bar_divider, window_controls,
};

#[cfg(windows)]
use eframe::egui::{
    self, Color32, CornerRadius, Margin, Rect, RichText, Sense, Stroke, pos2, vec2,
};

#[cfg(windows)]
use crate::ui::theme::{self, ACCENT, ACCENT_HI, CARD_HI, GOOD, TEXT, TEXT2, TEXT3};
#[cfg(windows)]
use peerparty_input::pad::Style;
#[cfg(windows)]
use peerparty_rt::t;
#[cfg(windows)]
use peerparty_ui_kit::{fx, icons::Icon, widgets};

/// Extracts the value of `--flag val` or `--flag=val` from `args`.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "used only on Windows targets")
)]
pub(crate) fn cli_flag_value<'a>(args: &'a [String], flag: &str) -> Option<&'a str> {
    let eq = format!("{flag}=");
    args.windows(2)
        .find_map(|w| match w {
            [f, val] if f == flag => Some(val.as_str()),
            _ => None,
        })
        .or_else(|| args.iter().find_map(|a| a.strip_prefix(&eq)))
}

/// Maps `--layout` in `args` to the split-screen pane slots, falling back
/// to the default split-screen preset for `player_count`.
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "used only on Windows targets")
)]
pub fn launching_slots_from_args(
    args: &[String],
    player_count: usize,
) -> Vec<peerparty_protocol::session::PaneSlot> {
    let count = player_count.max(1);
    let layout_arg = cli_flag_value(args, "--layout");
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
#[cfg_attr(
    all(not(windows), not(test)),
    expect(dead_code, reason = "used only on Windows targets")
)]
pub fn launching_is_staggered(args: &[String], player_count: usize) -> bool {
    if player_count <= 1 {
        return false;
    }
    let stagger_arg = cli_flag_value(args, "--stagger");
    !matches!(stagger_arg.map(str::trim), Some("0"))
}

/// Inputs for [`draw_launching_shell`].
#[cfg(windows)]
pub struct LaunchingShellArgs<'a> {
    /// Logical screen size of the shell window.
    pub screen: egui::Vec2,
    /// Display name of the game being launched.
    pub game_name: &'a str,
    /// Number of players in the session.
    pub player_count: usize,
    /// Pane slots shown on the launching stage.
    pub slots: &'a [peerparty_protocol::session::PaneSlot],
    /// Whether instances launch staggered.
    pub staggered: bool,
    /// Pre-formatted library count badge text, if any.
    pub lib_badge: Option<&'a str>,
    /// Whether the shell window is currently maximized.
    pub maximized: bool,
    /// Whether custom window chrome controls should be drawn.
    pub show_window_controls: bool,
}

#[cfg(windows)]
fn version_banner() -> &'static str {
    static BANNER: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    BANNER.get_or_init(|| format!("PeerParty {}", crate::update::current_version_tag()))
}

/// Renders the seamless "Launching Session" view inside the desktop GPU shell window
/// while split-screen hooks extract and game copies boot — matching `ShellUi`'s `Session`
/// tab pixel-for-pixel so the transition into the live compositor has zero vanish or flash.
/// Returns `(cancelled, chrome_action, drag_rect)`.
#[cfg(windows)]
pub fn draw_launching_shell(
    ui: &mut egui::Ui,
    args: LaunchingShellArgs<'_>,
) -> (bool, Option<WindowChromeAction>, Option<Rect>) {
    let LaunchingShellArgs {
        screen,
        game_name,
        player_count,
        slots,
        staggered,
        lib_badge,
        maximized,
        show_window_controls,
    } = args;
    let bg_p = ui.ctx().layer_painter(egui::LayerId::background());
    bg_p.rect_filled(
        Rect::from_min_size(egui::Pos2::ZERO, screen),
        0.0,
        theme::BG,
    );

    let (chrome_action, titlebar_drag_rect) = draw_launching_top_bar(
        ui,
        screen,
        game_name,
        player_count,
        lib_badge,
        maximized,
        show_window_controls,
    );
    draw_launching_stage(&bg_p, screen, game_name, player_count, slots, staggered);
    let cancelled = draw_launching_side_panel(ui, screen, player_count);

    // Identical 34px bottom hint bar.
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
            bottom_hint_bar(ui, &hints, Style::Xbox, version_banner());
        });

    (cancelled, chrome_action, titlebar_drag_rect)
}

#[cfg(windows)]
fn draw_launching_top_bar(
    ui: &mut egui::Ui,
    screen: egui::Vec2,
    game_name: &str,
    player_count: usize,
    lib_badge: Option<&str>,
    maximized: bool,
    show_window_controls: bool,
) -> (Option<WindowChromeAction>, Option<Rect>) {
    let mut chrome_action = None;
    let mut titlebar_drag_rect = None;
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
                            let badge = if idx == 0 { lib_badge } else { None };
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
    (chrome_action, titlebar_drag_rect)
}

#[cfg(windows)]
fn draw_launching_stage(
    bg_p: &egui::Painter,
    screen: egui::Vec2,
    game_name: &str,
    player_count: usize,
    slots: &[peerparty_protocol::session::PaneSlot],
    staggered: bool,
) {
    let stage =
        peerparty_shell_ui::compute_stage_rect(screen, peerparty_shell_ui::ShellTab::Players, 1.0);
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
            let mapped = peerparty_shell_ui::map_slot_to_stage(slot, stage);
            if mapped.width() < 24.0 || mapped.height() < 16.0 {
                continue;
            }
            let waiting = staggered && i > 0;
            let (lbl, col) = if waiting {
                (t!("shell.pane_waiting", n = i + 1), TEXT3)
            } else {
                (t!("shell.pane_starting", n = i + 1), TEXT2)
            };
            peerparty_shell_ui::paint_stage_placeholder_card(bg_p, mapped, lbl, col, 1.0);
        }
    }
    peerparty_shell_ui::paint_stage_bezel(bg_p, stage, 1.0);
    if stage.width() > 180.0 {
        let lbl = t!(
            "shell.starting_players",
            game = game_name,
            live = 0,
            total = count
        );
        peerparty_shell_ui::paint_stage_status_pill(bg_p, stage, lbl, ACCENT, 1.2, 1.0);
    }
}

#[cfg(windows)]
fn draw_launching_side_panel(ui: &mut egui::Ui, screen: egui::Vec2, player_count: usize) -> bool {
    let mut cancelled = false;
    let count = player_count.max(1);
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
                    widgets::vscroll()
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
                                    let colors = peerparty_layout::PLAYER_COLORS;
                                    for i in 0..count {
                                        let col = colors
                                            .get(i % colors.len())
                                            .copied()
                                            .unwrap_or(ACCENT_HI);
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
    cancelled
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

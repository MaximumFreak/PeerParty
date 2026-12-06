use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Stroke, vec2};

use super::chrome::take_panel_focus;
use super::{ShellAction, ShellSessionView, ShellUi};
use crate::host::layout_studio::{PLAYER_COLORS, StudioSync};
use crate::host::perf::{IssueSeverity, PerfSnapshot, SAMPLE_SECS};
use crate::t;
use crate::ui::icons::Icon;
use crate::ui::shell_chrome;
use crate::ui::theme::{self, ACCENT, ACCENT_HI, GOOD, R_MD, TEXT, TEXT2, TEXT3, WARN};
use crate::ui::widgets;

impl ShellUi {
    pub(super) fn draw_performance_panel(&mut self, ui: &mut egui::Ui, view: &ShellSessionView, perf: &PerfSnapshot, actions: &mut Vec<ShellAction>) {
        ui.label(RichText::new(t!("shell.perf_title")).font(theme::strong(16.0)).color(TEXT));
        ui.label(RichText::new(t!("shell.perf_sub")).font(theme::font(11.5)).color(TEXT3));
        ui.add_space(10.0);

        // 1. Diagnostic Issue Callouts.
        if !perf.issues.is_empty() {
            for issue in &perf.issues {
                let col = match issue.severity {
                    IssueSeverity::Warning => WARN,
                    IssueSeverity::Info => ACCENT_HI,
                };
                let is_out = egui::Frame::new()
                    .fill(col.gamma_multiply(0.14))
                    .stroke(Stroke::new(1.0, col.gamma_multiply(0.65)))
                    .corner_radius(CornerRadius::same(R_MD))
                    .inner_margin(egui::Margin { left: 14, right: 10, top: 10, bottom: 10 })
                    .show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        ui.label(RichText::new(&issue.title).font(theme::strong(12.5)).color(col));
                        ui.add(egui::Label::new(RichText::new(&issue.detail).font(theme::font(11.5)).color(TEXT)).wrap());
                    });
                let ir = is_out.response.rect;
                let p = ui.painter();
                let bar = Rect::from_min_size(ir.min + vec2(1.0, 6.0), vec2(3.0, (ir.height() - 12.0).max(4.0)));
                p.rect_filled(bar, 1.5, col);
                let ihi = Rect::from_min_size(ir.min + vec2(R_MD as f32, 1.0), vec2((ir.width() - 2.0 * R_MD as f32).max(0.0), 1.0));
                p.rect_filled(ihi, 0.5, Color32::from_white_alpha(20));
                ui.add_space(5.0);
            }
        } else {
            let ok_out = egui::Frame::new()
                .fill(GOOD.gamma_multiply(0.12))
                .stroke(Stroke::new(1.0, GOOD.gamma_multiply(0.45)))
                .corner_radius(CornerRadius::same(R_MD))
                .inner_margin(egui::Margin { left: 14, right: 12, top: 8, bottom: 8 })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.add(egui::Label::new(RichText::new(t!("shell.perf_all_good")).font(theme::strong(12.0)).color(GOOD)).wrap());
                });
            let okr = ok_out.response.rect;
            let p = ui.painter();
            let bar = Rect::from_min_size(okr.min + vec2(1.0, 6.0), vec2(3.0, (okr.height() - 12.0).max(4.0)));
            p.rect_filled(bar, 1.5, GOOD);
            let okhi = Rect::from_min_size(okr.min + vec2(R_MD as f32, 1.0), vec2((okr.width() - 2.0 * R_MD as f32).max(0.0), 1.0));
            p.rect_filled(okhi, 0.5, Color32::from_white_alpha(20));
            ui.add_space(8.0);
        }

        // 2. System & GPU memory summary.
        let sys = &perf.system;
        let sys_hdr = t!("shell.sys_header", cores = sys.logical_cores, hz = sys.target_hz);
        shell_chrome::section_card(ui, Some(&sys_hdr), Some(Icon::Bolt), |ui| {
            if sys.vram_budget_mib > 0 {
                let frac = (sys.vram_used_mib as f32 / sys.vram_budget_mib as f32).clamp(0.0, 1.0);
                let col = if frac > 0.92 { theme::BAD } else if frac > 0.82 { WARN } else { ACCENT };
                shell_chrome::meter_bar(ui, t!("shell.gpu_vram"), &format!("{} / {} MiB", sys.vram_used_mib, sys.vram_budget_mib), frac, col);
            }
            if sys.ram_total_mib > 0 {
                let frac = (sys.ram_used_mib as f32 / sys.ram_total_mib as f32).clamp(0.0, 1.0);
                let col = if frac > 0.92 { theme::BAD } else if frac > 0.82 { WARN } else { ACCENT_HI };
                shell_chrome::meter_bar(ui, t!("shell.sys_ram"), &format!("{} / {} MiB", sys.ram_used_mib, sys.ram_total_mib), frac, col);
            }
        });
        ui.add_space(8.0);

        // 3. Per-copy live FPS, frame time, sparkline, CPU, threads, RAM, and capture mode.
        shell_chrome::section_card(ui, Some(t!("shell.per_player_telemetry")), Some(Icon::Sliders), |ui| {
            for c in &perf.copies {
                let target_fps = copy_target_fps(view.fps_cap, view.sync, if c.monitor_hz >= 30 { c.monitor_hz } else { sys.target_hz });
                let col = PLAYER_COLORS[c.index % PLAYER_COLORS.len()];
                widgets::action_row(
                    ui,
                    |ui| {
                        ui.label(RichText::new(c.capture.label()).font(theme::font(11.0)).color(TEXT3));
                    },
                    |ui| {
                        ui.label(RichText::new(format!("P{}", c.index + 1)).font(theme::strong(12.5)).color(col));
                        let (fps_str, fps_col) = if c.gone {
                            (t!("shell.closed").to_string(), TEXT3)
                        } else if c.fps >= 0.5 {
                            let fc = if c.fps < target_fps * 0.65 {
                                theme::BAD
                            } else if c.fps < target_fps * 0.85 {
                                WARN
                            } else if c.fps >= target_fps * 0.90 {
                                GOOD
                            } else {
                                TEXT
                            };
                            (format!("{:.0} FPS ({:.1} ms)", c.fps, c.frame_ms), fc)
                        } else {
                            (t!("studio.starting").to_string(), ACCENT_HI)
                        };
                        ui.label(RichText::new(fps_str).font(theme::strong(12.0)).color(fps_col));
                    },
                );
                if !c.gone {
                    ui.add_space(2.0);
                    let sr = shell_chrome::sparkline(ui, &c.fps_history, target_fps, SAMPLE_SECS, col, 30.0);
                    if c.fps_history.len() >= 2 {
                        take_panel_focus(&sr, &mut self.focus_panel, false);
                    }
                    if widgets::is_focused(&sr) {
                        self.sparkline_focused = true;
                    }
                    ui.add_space(2.0);
                    let api_str = if c.api.is_empty() { String::new() } else { format!(" · {}", c.api.to_uppercase()) };
                    let vp_str = if c.viewport.0 > 0 { format!(" · {}×{}", c.viewport.0, c.viewport.1) } else { String::new() };
                    let tel = t!(
                        "shell.copy_telemetry",
                        cpu = format!("{:.1}", c.cpu_pct),
                        threads = c.threads,
                        ram = c.ram_mib,
                        mon = c.monitor + 1
                    );
                    ui.add(
                        egui::Label::new(
                            RichText::new(format!("{tel}{api_str}{vp_str}"))
                                .font(theme::font(11.0))
                                .color(TEXT2),
                        )
                        .truncate(),
                    );
                }
                ui.add_space(6.0);
            }
        });
        ui.add_space(8.0);

        // 4. Live Pacing & Quality Controls.
        shell_chrome::section_card(ui, Some(t!("shell.live_pacing")), Some(Icon::Brush), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t!("shell.vsync")).font(theme::font(11.5)).color(TEXT2));
                for (lbl, mode) in [(t!("shell.vsync_full"), StudioSync::Full), ("1/2", StudioSync::Half), ("1/3", StudioSync::Third), (t!("common.off"), StudioSync::Off)] {
                    let r = shell_chrome::pill_button_resp(ui, lbl, view.sync == mode);
                    // Don't auto-scroll to Section 4 on tab entry so diagnostics and sparklines stay visible.
                    take_panel_focus(&r, &mut self.focus_panel, false);
                    if r.clicked() {
                        actions.push(ShellAction::SetSync(mode));
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t!("shell.fps_cap")).font(theme::font(11.5)).color(TEXT2));
                for (lbl, cap) in [(t!("shell.fps_auto"), 0u16), ("30", 30), ("45", 45), ("60", 60), ("120", 120)] {
                    if shell_chrome::pill_button(ui, lbl, view.fps_cap == cap) {
                        actions.push(ShellAction::SetFpsCap(cap));
                    }
                }
            });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(t!("shell.scale")).font(theme::font(11.5)).color(TEXT2));
                for pct in [100u8, 85, 75, 65] {
                    if shell_chrome::pill_button(ui, &format!("{pct}%"), view.render_scale == pct) {
                        actions.push(ShellAction::SetRenderScale(pct));
                    }
                }
                if shell_chrome::pill_button(ui, if view.upscale { t!("shell.cas_on") } else { t!("shell.cas_off") }, view.upscale) {
                    actions.push(ShellAction::SetUpscale(!view.upscale));
                }
            });
        });
    }
}

/// Computes the target FPS for a single copy's sparkline and color thresholds using
/// its hosting monitor's refresh rate (or the explicit FPS cap when set).
pub(crate) fn copy_target_fps(fps_cap: u16, sync: StudioSync, monitor_hz: u32) -> f32 {
    if fps_cap > 0 {
        f32::from(fps_cap)
    } else {
        let hz = monitor_hz.max(30) as f32;
        match sync {
            StudioSync::Half => hz * 0.5,
            StudioSync::Third => hz / 3.0,
            _ => hz,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_target_fps_uses_per_monitor_refresh_and_cap() {
        assert_eq!(copy_target_fps(0, StudioSync::Full, 90), 90.0);
        assert_eq!(copy_target_fps(0, StudioSync::Full, 60), 60.0);
        assert_eq!(copy_target_fps(0, StudioSync::Half, 90), 45.0);
        assert_eq!(copy_target_fps(0, StudioSync::Third, 90), 30.0);
        assert_eq!(copy_target_fps(60, StudioSync::Full, 90), 60.0);
    }
}

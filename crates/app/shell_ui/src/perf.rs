use eframe::egui::{self, Color32, CornerRadius, Rect, RichText, Stroke, vec2};

use super::chrome::take_panel_focus;
use super::perf_cards::{
    draw_perf_hardware_card, draw_perf_hud_card, draw_perf_player_tune_controls,
    draw_perf_system_card, mini_badge,
};
use super::{ShellAction, ShellSessionView, ShellUi};
use peerparty_layout::{PLAYER_COLORS, StudioSync};
use peerparty_perf::hud as perf_hud;
use peerparty_perf::{CopyPerf, IssueSeverity, PerfPreset, PerfSnapshot, SAMPLE_SECS};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::shell_chrome;
use peerparty_ui_kit::theme::{self, ACCENT_HI, BAD, FIELD, GOOD, R_MD, TEXT, TEXT2, TEXT3, WARN};
use peerparty_ui_kit::widgets;

impl ShellUi {
    pub(super) fn draw_performance_panel(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        actions: &mut Vec<ShellAction>,
    ) {
        ui.label(
            RichText::new(t!("shell.perf_title"))
                .font(theme::strong(16.0))
                .color(TEXT),
        );
        ui.label(
            RichText::new(t!("shell.perf_sub"))
                .font(theme::font(11.5))
                .color(TEXT3),
        );
        ui.add_space(10.0);

        // 1. Fixed-Height Performance Health Bar + Collapsible, Frozen-Order Notices Drawer.
        // Keeping notices collapsed behind a fixed-height summary strip prevents live
        // diagnostics from pushing controls around or shifting widget IDs during D-pad nav.
        self.draw_perf_health_bar(ui, perf);
        ui.add_space(6.0);
        self.draw_perf_notices_drawer(ui, perf, actions);

        // 2. System CPU, GPU, VRAM & RAM Summary.
        draw_perf_system_card(ui, perf);
        ui.add_space(8.0);

        // 3. Per-Player Telemetry + Inline Per-Player Resolution Scale & FPS Cap.
        self.draw_perf_players_card(ui, view, perf, actions);
        ui.add_space(8.0);

        // 4. Live Pacing, Resolution Scale & 1-Click Presets.
        self.draw_perf_pacing_card(ui, view, actions);
        ui.add_space(8.0);

        // 5. Hardware & Resource Optimization (with explicit Live vs Restart Required badges).
        draw_perf_hardware_card(ui, view, !self.single_copy, actions);
        ui.add_space(8.0);

        // 6. In-Game Performance HUD Overlay (RTSS-style zero-hook compositor HUD).
        draw_perf_hud_card(ui, view, actions);
    }

    fn draw_perf_health_bar(&mut self, ui: &mut egui::Ui, perf: &PerfSnapshot) {
        ui.push_id("perf-health-bar", |ui| {
            let has_live = !perf.issues.is_empty();
            let top_sev = perf
                .issues
                .iter()
                .fold(None, |acc, i| match (acc, i.severity) {
                    (_, IssueSeverity::Warning) => Some(IssueSeverity::Warning),
                    (Some(IssueSeverity::Warning), _) => Some(IssueSeverity::Warning),
                    _ => Some(IssueSeverity::Info),
                });
            let bar_col = match top_sev {
                Some(IssueSeverity::Warning) => WARN,
                Some(IssueSeverity::Info) => ACCENT_HI,
                None => GOOD,
            };
            let bar_out = egui::Frame::new()
                .fill(bar_col.gamma_multiply(if has_live { 0.14 } else { 0.12 }))
                .stroke(Stroke::new(
                    1.0,
                    bar_col.gamma_multiply(if has_live { 0.60 } else { 0.45 }),
                ))
                .corner_radius(CornerRadius::same(R_MD))
                .inner_margin(egui::Margin {
                    left: 14,
                    right: 10,
                    top: 6,
                    bottom: 6,
                })
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.set_min_height(26.0);
                    widgets::action_row(
                        ui,
                        |ui| {
                            let notices_open = self.perf_tab.notices.is_some();
                            if has_live || notices_open {
                                let lbl = if notices_open {
                                    t!("perf.tune_hide")
                                } else {
                                    t!("perf.notices_view")
                                };
                                let r = ui
                                    .push_id("notices-toggle", |ui| {
                                        shell_chrome::pill_button_resp(ui, lbl, notices_open)
                                    })
                                    .inner;
                                take_panel_focus(&r, &mut self.focus_panel, true);
                                if r.clicked() {
                                    if notices_open {
                                        self.close_perf_notices();
                                        if !has_live {
                                            self.arm_panel_focus();
                                        }
                                    } else {
                                        self.perf_tab.notices = Some(super::PerfNoticesDrawer {
                                            pinned: perf.issues.clone(),
                                            applied: Vec::new(),
                                        });
                                    }
                                    self.cache.dirty = true;
                                }
                            }
                        },
                        |ui| {
                            if has_live {
                                let count_txt = t!("perf.notices_count", n = perf.issues.len());
                                let summary = perf
                                    .issues
                                    .first()
                                    .map(|i| format!("{count_txt} · {}", i.title))
                                    .unwrap_or(count_txt);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(summary)
                                            .font(theme::strong(12.0))
                                            .color(bar_col),
                                    )
                                    .truncate(),
                                );
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t!("shell.perf_all_good"))
                                            .font(theme::strong(12.0))
                                            .color(GOOD),
                                    )
                                    .truncate(),
                                );
                            }
                        },
                    );
                });
            let br = bar_out.response.rect;
            let p = ui.painter();
            let stripe = Rect::from_min_size(
                br.min + vec2(1.0, 6.0),
                vec2(3.0, (br.height() - 12.0).max(4.0)),
            );
            p.rect_filled(stripe, 1.5, bar_col);
            let hi = Rect::from_min_size(
                br.min + vec2(R_MD as f32, 1.0),
                vec2((br.width() - 2.0 * R_MD as f32).max(0.0), 1.0),
            );
            p.rect_filled(hi, 0.5, Color32::from_white_alpha(20));
        });
    }

    fn draw_perf_notices_drawer(
        &mut self,
        ui: &mut egui::Ui,
        perf: &PerfSnapshot,
        actions: &mut Vec<ShellAction>,
    ) {
        ui.push_id("perf-notices-drawer", |ui| {
            let Some(drawer) = &mut self.perf_tab.notices else {
                return;
            };
            if drawer.pinned.is_empty() && !perf.issues.is_empty() {
                drawer.pinned = perf.issues.clone();
            }
            let mut applied_now = Vec::new();
            for pinned in &drawer.pinned {
                ui.push_id(pinned.kind, |ui| {
                    let live = perf.issues.iter().find(|i| i.kind == pinned.kind);
                    let resolved = live.is_none();
                    let applied = drawer.applied.contains(&pinned.kind);
                    let display = live.unwrap_or(pinned);
                    let col = if resolved {
                        GOOD
                    } else {
                        match display.severity {
                            IssueSeverity::Warning => WARN,
                            IssueSeverity::Info => ACCENT_HI,
                        }
                    };
                    let is_out = egui::Frame::new()
                        .fill(col.gamma_multiply(if resolved { 0.10 } else { 0.14 }))
                        .stroke(Stroke::new(
                            1.0,
                            col.gamma_multiply(if resolved { 0.45 } else { 0.65 }),
                        ))
                        .corner_radius(CornerRadius::same(R_MD))
                        .inner_margin(egui::Margin {
                            left: 14,
                            right: 10,
                            top: 9,
                            bottom: 9,
                        })
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(&display.title)
                                        .font(theme::strong(12.0))
                                        .color(col),
                                );
                                if resolved {
                                    mini_badge(ui, t!("perf.notice_resolved"), GOOD);
                                }
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&display.detail)
                                        .font(theme::font(11.0))
                                        .color(if resolved { TEXT2 } else { TEXT }),
                                )
                                .wrap(),
                            );
                            if let Some(fix) = pinned.fix.or(display.fix) {
                                ui.add_space(5.0);
                                let done = applied || resolved;
                                let btn_lbl = if applied {
                                    format!("✓ {}", t!("perf.notice_applied"))
                                } else if resolved {
                                    format!("✓ {}", t!("perf.notice_resolved"))
                                } else {
                                    fix.label()
                                };
                                // Keep the button interactive (no-op once applied/resolved) so egui
                                // never drops D-pad focus when a fix completes.
                                let r = shell_chrome::pill_button_resp(ui, &btn_lbl, done);
                                if r.clicked() && !done {
                                    actions.push(ShellAction::ApplyPerfFix(fix));
                                    applied_now.push(pinned.kind);
                                }
                            }
                        });
                    let ir = is_out.response.rect;
                    let p = ui.painter();
                    let bar = Rect::from_min_size(
                        ir.min + vec2(1.0, 6.0),
                        vec2(3.0, (ir.height() - 12.0).max(4.0)),
                    );
                    p.rect_filled(bar, 1.5, col);
                    let ihi = Rect::from_min_size(
                        ir.min + vec2(R_MD as f32, 1.0),
                        vec2((ir.width() - 2.0 * R_MD as f32).max(0.0), 1.0),
                    );
                    p.rect_filled(ihi, 0.5, Color32::from_white_alpha(20));
                    ui.add_space(5.0);
                });
            }
            if !applied_now.is_empty() {
                for kind in applied_now {
                    if !drawer.applied.contains(&kind) {
                        drawer.applied.push(kind);
                    }
                }
                self.cache.dirty = true;
            }
            let has_unpinned = perf
                .issues
                .iter()
                .any(|i| !drawer.pinned.iter().any(|p| p.kind == i.kind));
            let has_resolved = drawer
                .pinned
                .iter()
                .any(|p| !perf.issues.iter().any(|i| i.kind == p.kind));
            let mut refreshed = false;
            if has_unpinned || has_resolved {
                ui.horizontal(|ui| {
                    if shell_chrome::pill_button(ui, t!("perf.notices_refresh"), false) {
                        refreshed = true;
                    }
                });
                ui.add_space(4.0);
            }
            if refreshed {
                if perf.issues.is_empty() {
                    self.perf_tab.notices = None;
                } else {
                    self.perf_tab.notices = Some(super::PerfNoticesDrawer {
                        pinned: perf.issues.clone(),
                        applied: Vec::new(),
                    });
                }
                self.arm_panel_focus();
                self.cache.dirty = true;
            }
            ui.add_space(4.0);
        });
    }

    fn draw_perf_players_card(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        perf: &PerfSnapshot,
        actions: &mut Vec<ShellAction>,
    ) {
        let sys = &perf.system;
        ui.push_id("perf-players", |ui| {
            shell_chrome::section_card(
                ui,
                Some(t!("shell.per_player_telemetry")),
                Some(Icon::Sliders),
                |ui| {
                    // Graph mode switcher: FPS vs Frametime (ms) (RTSS signature!)
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(t!("perf.graph_label"))
                                .font(theme::font(11.0))
                                .color(TEXT3),
                        );
                        let fps_r = shell_chrome::pill_button_resp(
                            ui,
                            "FPS",
                            !self.perf_tab.graph_frametime,
                        );
                        take_panel_focus(&fps_r, &mut self.focus_panel, true);
                        if fps_r.clicked() {
                            self.perf_tab.graph_frametime = false;
                        }
                        if shell_chrome::pill_button(
                            ui,
                            t!("perf.graph_frametime"),
                            self.perf_tab.graph_frametime,
                        ) {
                            self.perf_tab.graph_frametime = true;
                        }
                    });
                    ui.add_space(6.0);

                    for c in &perf.copies {
                        let pane_cap = view.perf.pane_fps_caps.get(c.index).copied().flatten();
                        let eff_cap = pane_cap.unwrap_or(view.perf.fps_cap);
                        let target_fps = copy_target_fps(
                            eff_cap,
                            view.perf.sync,
                            if c.monitor_hz >= 30 {
                                c.monitor_hz
                            } else {
                                sys.target_hz
                            },
                        );
                        self.draw_perf_player_copy(ui, view, c, target_fps, actions);
                    }
                },
            );
        });
    }

    fn draw_perf_player_copy(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        c: &CopyPerf,
        target_fps: f32,
        actions: &mut Vec<ShellAction>,
    ) {
        ui.push_id(("perf-player", c.index), |ui| {
            let pane_cap = view.perf.pane_fps_caps.get(c.index).copied().flatten();
            let col = PLAYER_COLORS[c.index % PLAYER_COLORS.len()];
            let selected = self.perf_tab.selected_pane == Some(c.index);
            let scale_ov = view
                .perf
                .pane_scale_overrides
                .get(c.index)
                .copied()
                .flatten();
            let has_custom = scale_ov.is_some() || pane_cap.is_some();

            let card_stroke = if selected {
                Stroke::new(1.2, col.gamma_multiply(0.85))
            } else {
                Stroke::new(1.0, Color32::from_white_alpha(14))
            };
            egui::Frame::new()
                .fill(if selected {
                    col.gamma_multiply(0.08)
                } else {
                    FIELD.gamma_multiply(0.55)
                })
                .stroke(card_stroke)
                .corner_radius(CornerRadius::same(8))
                .inner_margin(egui::Margin::same(8))
                .show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    widgets::action_row(
                        ui,
                        |ui| {
                            ui.label(
                                RichText::new(c.capture.label())
                                    .font(theme::font(10.5))
                                    .color(TEXT3),
                            );
                            if !c.gone {
                                let tune_lbl = if selected {
                                    t!("perf.tune_hide")
                                } else if has_custom {
                                    t!("perf.tune_custom")
                                } else {
                                    t!("perf.tune")
                                };
                                if shell_chrome::pill_button(ui, tune_lbl, selected || has_custom) {
                                    self.perf_tab.selected_pane =
                                        if selected { None } else { Some(c.index) };
                                }
                            }
                        },
                        |ui| {
                            ui.label(
                                RichText::new(format!("P{}", c.index + 1))
                                    .font(theme::strong(12.5))
                                    .color(col),
                            );
                            let (fps_str, fps_col) = if c.gone {
                                (t!("shell.closed").to_string(), TEXT3)
                            } else if c.fps >= 0.5 {
                                let fc = if c.fps < target_fps * 0.65 {
                                    BAD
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
                            ui.label(
                                RichText::new(fps_str)
                                    .font(theme::strong(12.0))
                                    .color(fps_col),
                            );
                        },
                    );

                    if !c.gone {
                        ui.add_space(3.0);
                        if self.perf_tab.graph_frametime {
                            let (gr, _) = ui.allocate_exact_size(
                                vec2(ui.available_width(), 30.0),
                                egui::Sense::hover(),
                            );
                            perf_hud::paint_frametime_graph(
                                ui.painter(),
                                gr,
                                &c.frame_ms_history,
                                target_fps,
                                col,
                                1.0,
                            );
                        } else {
                            let sr = shell_chrome::sparkline(
                                ui,
                                &c.fps_history,
                                target_fps,
                                SAMPLE_SECS,
                                col,
                                30.0,
                            );
                            if widgets::is_focused(&sr) {
                                self.perf_tab.sparkline_focused = true;
                            }
                        }
                        ui.add_space(3.0);

                        // Rich 2-line RTSS telemetry strip: 1% Low, GPU %, VRAM, CPU %, Threads, RAM, API, Viewport, Scale.
                        use std::fmt::Write as _;
                        let mut line1 = String::with_capacity(64);
                        if c.fps_1pct_low >= 0.5 {
                            let _ = write!(line1, "1% Low {:.0}", c.fps_1pct_low);
                        }
                        if let Some(gp) = c.gpu_pct {
                            if !line1.is_empty() {
                                line1.push_str(" · ");
                            }
                            let _ = write!(line1, "GPU {}", perf_hud::fmt_gpu_pct(gp).trim());
                        }
                        if let Some(vram) = c.vram_mib {
                            if !line1.is_empty() {
                                line1.push_str(" · ");
                            }
                            let _ = write!(line1, "VRAM {vram} MiB");
                        }
                        if !line1.is_empty() {
                            line1.push_str(" · ");
                        }
                        let _ = write!(line1, "CPU {:.1}% ({}T)", c.cpu_pct, c.threads);
                        ui.add(
                            egui::Label::new(
                                RichText::new(line1).font(theme::font(11.0)).color(TEXT),
                            )
                            .truncate(),
                        );

                        let mut line2 = String::with_capacity(64);
                        let _ = write!(line2, "RAM {} MiB", c.ram_mib);
                        if !c.api.is_empty() {
                            line2.push_str(" · ");
                            for ch in c.api.chars().flat_map(char::to_uppercase) {
                                line2.push(ch);
                            }
                        }
                        if c.viewport.0 > 0 {
                            let _ = write!(line2, " · {}×{}", c.viewport.0, c.viewport.1);
                        }
                        let _ = write!(line2, " · {}% · M{}", c.render_scale, c.monitor + 1);
                        if c.pacing_jitter_ms >= 0.1 {
                            let _ = write!(line2, " · ±{:.1}ms", c.pacing_jitter_ms);
                        }
                        ui.add(
                            egui::Label::new(
                                RichText::new(line2).font(theme::font(10.5)).color(TEXT2),
                            )
                            .truncate(),
                        );

                        // Expandable per-player Resolution Scale & per-player FPS Cap!
                        if selected {
                            draw_perf_player_tune_controls(
                                ui, view, c, scale_ov, pane_cap, actions,
                            );
                        }
                    }
                });
            ui.add_space(5.0);
        });
    }

    fn draw_perf_pacing_card(
        &mut self,
        ui: &mut egui::Ui,
        view: &ShellSessionView,
        actions: &mut Vec<ShellAction>,
    ) {
        ui.push_id("perf-pacing", |ui| {
            shell_chrome::section_card(
                ui,
                Some(t!("shell.live_pacing")),
                Some(Icon::Brush),
                |ui| {
                    // 1-click performance tuning presets
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(t!("perf.presets"))
                                .font(theme::font(11.5))
                                .color(TEXT2),
                        );
                        for preset in PerfPreset::ALL {
                            let r = shell_chrome::pill_button_resp(ui, preset.label(), false)
                                .on_hover_text(preset.tip());
                            take_panel_focus(&r, &mut self.focus_panel, true);
                            if r.clicked() {
                                actions.push(ShellAction::ApplyPerfPreset(preset));
                            }
                        }
                    });
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(5.0);

                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(t!("shell.vsync"))
                                .font(theme::font(11.5))
                                .color(TEXT2),
                        );
                        for (lbl, mode) in [
                            (t!("shell.vsync_full"), StudioSync::Full),
                            ("1/2", StudioSync::Half),
                            ("1/3", StudioSync::Third),
                            (t!("common.off"), StudioSync::Off),
                        ] {
                            if shell_chrome::pill_button(ui, lbl, view.perf.sync == mode) {
                                actions.push(ShellAction::SetSync(mode));
                            }
                        }
                        mini_badge(ui, t!("perf.badge_live"), GOOD);
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(t!("shell.fps_cap"))
                                .font(theme::font(11.5))
                                .color(TEXT2),
                        );
                        for (lbl, cap) in [
                            (t!("shell.fps_auto"), 0u16),
                            ("30", 30),
                            ("45", 45),
                            ("60", 60),
                            ("90", 90),
                            ("120", 120),
                        ] {
                            if shell_chrome::pill_button(ui, lbl, view.perf.fps_cap == cap) {
                                actions.push(ShellAction::SetFpsCap(cap));
                            }
                        }
                    });
                    ui.add_space(4.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(t!("shell.res_scale"))
                                .font(theme::font(11.5))
                                .color(TEXT2),
                        );
                        let any_override =
                            view.perf.pane_scale_overrides.iter().any(Option::is_some);
                        let auto_val = peerparty_protocol::session::RENDER_SCALE_AUTO;
                        if shell_chrome::pill_button(
                            ui,
                            t!("shell.fps_auto"),
                            !any_override && view.perf.render_scale == auto_val,
                        ) {
                            actions.push(ShellAction::SetRenderScale(auto_val));
                        }
                        for (lbl, pct) in [
                            ("100%", 100u8),
                            ("85%", 85),
                            ("75%", 75),
                            ("67%", 67),
                            ("50%", 50),
                            ("40%", 40),
                            ("33%", 33),
                        ] {
                            if shell_chrome::pill_button(
                                ui,
                                lbl,
                                !any_override && view.perf.render_scale == pct,
                            ) {
                                actions.push(ShellAction::SetRenderScale(pct));
                            }
                        }
                        if shell_chrome::pill_button(
                            ui,
                            if view.perf.upscale {
                                t!("shell.cas_on")
                            } else {
                                t!("shell.cas_off")
                            },
                            view.perf.upscale,
                        ) {
                            actions.push(ShellAction::SetUpscale(!view.perf.upscale));
                        }
                    });
                    ui.add_space(3.0);
                    ui.add(
                        egui::Label::new(
                            RichText::new(t!("perf.res_scale_hint"))
                                .font(theme::font(10.5))
                                .color(TEXT3),
                        )
                        .wrap(),
                    );
                    ui.add_space(6.0);
                    if shell_chrome::pill_button(ui, t!("perf.save_game_defaults"), false) {
                        actions.push(ShellAction::SavePerfDefaults);
                    }
                },
            );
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

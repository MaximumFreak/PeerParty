//! Performance tab cards extracted from `perf.rs`: system telemetry, per-player tuning,
//! hardware/resource optimization switches, HUD overlay settings, and compact badges.

use eframe::egui::{self, Color32, CornerRadius, RichText, Stroke, StrokeKind, pos2, vec2};

use super::{ShellAction, ShellSessionView};
use peerparty_perf::hud as perf_hud;
use peerparty_perf::{CopyPerf, PerfHudMode, PerfSnapshot};
use peerparty_rt::t;
use peerparty_ui_kit::icons::Icon;
use peerparty_ui_kit::shell_chrome;
use peerparty_ui_kit::theme::{self, ACCENT_HI, BAD, GOOD, TEXT, TEXT2, TEXT3, WARN};
use peerparty_ui_kit::widgets;

const COL_GPU: Color32 = Color32::from_rgb(245, 182, 72);
const COL_VRAM: Color32 = Color32::from_rgb(80, 212, 232);
const COL_CPU: Color32 = Color32::from_rgb(112, 178, 255);

pub(super) const RENDER_SCALE_PRESETS: [(u8, &str); 7] = [
    (100, "100%"),
    (85, "85%"),
    (75, "75%"),
    (67, "67%"),
    (50, "50%"),
    (40, "40%"),
    (33, "33%"),
];

struct PerfCardStrCache {
    gpu_temp: Option<(i32, String)>,
    gpu_power: Option<(i32, String)>,
    cpu_pct: Option<(i32, String)>,
    vram: Option<(u32, u32, String)>,
    ram: Option<(u32, u32, String)>,
    auto_scale: Option<(&'static str, u8, String)>,
}

impl PerfCardStrCache {
    const fn new() -> Self {
        Self {
            gpu_temp: None,
            gpu_power: None,
            cpu_pct: None,
            vram: None,
            ram: None,
            auto_scale: None,
        }
    }
}

thread_local! {
    static PERF_SYS_HDR: std::cell::RefCell<Option<(&'static str, u32, u32, String)>> =
        const { std::cell::RefCell::new(None) };
    static PERF_CARD_STRS: std::cell::RefCell<PerfCardStrCache> =
        const { std::cell::RefCell::new(PerfCardStrCache::new()) };
}

fn with_cached_i32<R>(
    slot: &mut Option<(i32, String)>,
    key: i32,
    make: impl FnOnce() -> String,
    f: impl FnOnce(&str) -> R,
) -> R {
    let hit = matches!(slot.as_ref(), Some((k, _)) if *k == key);
    if !hit {
        *slot = Some((key, make()));
    }
    f(slot.as_ref().map_or("", |(_, s)| s.as_str()))
}

fn with_cached_pair<R>(
    slot: &mut Option<(u32, u32, String)>,
    a: u32,
    b: u32,
    make: impl FnOnce() -> String,
    f: impl FnOnce(&str) -> R,
) -> R {
    let hit = matches!(slot.as_ref(), Some((ka, kb, _)) if *ka == a && *kb == b);
    if !hit {
        *slot = Some((a, b, make()));
    }
    f(slot.as_ref().map_or("", |(_, _, s)| s.as_str()))
}

pub(super) fn draw_perf_system_card(ui: &mut egui::Ui, perf: &PerfSnapshot) {
    let sys = &perf.system;
    ui.push_id("perf-system", |ui| {
        let lang = peerparty_rt::i18n::code();
        PERF_SYS_HDR.with(|cell| {
            {
                let mut slot = cell.borrow_mut();
                let hit = matches!(
                    slot.as_ref(),
                    Some((l, cores, hz, _))
                        if *l == lang && *cores == sys.logical_cores && *hz == sys.target_hz
                );
                if !hit {
                    *slot = Some((
                        lang,
                        sys.logical_cores,
                        sys.target_hz,
                        t!(
                            "shell.sys_header",
                            cores = sys.logical_cores,
                            hz = sys.target_hz
                        ),
                    ));
                }
            }
            let slot_ref = cell.borrow();
            let sys_hdr = slot_ref.as_ref().map_or("", |(_, _, _, s)| s.as_str());
            shell_chrome::section_card(ui, Some(sys_hdr), Some(Icon::Bolt), |ui| {
                if !sys.gpu_name.is_empty() || sys.gpu_temp_c.is_some() || sys.gpu_power_w.is_some()
                {
                    ui.horizontal_wrapped(|ui| {
                        if !sys.gpu_name.is_empty() {
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&sys.gpu_name)
                                        .font(theme::font(11.0))
                                        .color(TEXT3),
                                )
                                .truncate(),
                            );
                        }
                        if let Some(tc) = sys.gpu_temp_c {
                            let tc_col = if tc >= 85.0 { WARN } else { TEXT2 };
                            let tc_key = tc.round_ties_even() as i32;
                            PERF_CARD_STRS.with(|c| {
                                with_cached_i32(
                                    &mut c.borrow_mut().gpu_temp,
                                    tc_key,
                                    || format!("{tc:.0}°C"),
                                    |lbl| mini_badge(ui, lbl, tc_col),
                                );
                            });
                        }
                        if let Some(pw) = sys.gpu_power_w {
                            let pw_key = pw.round_ties_even() as i32;
                            PERF_CARD_STRS.with(|c| {
                                with_cached_i32(
                                    &mut c.borrow_mut().gpu_power,
                                    pw_key,
                                    || format!("{pw:.0}W"),
                                    |lbl| mini_badge(ui, lbl, TEXT2),
                                );
                            });
                        }
                    });
                    ui.add_space(2.0);
                }
                // System CPU %
                let cpu_frac = (sys.cpu_pct / 100.0).clamp(0.0, 1.0);
                let cpu_col = if sys.cpu_pct >= 92.0 {
                    BAD
                } else if sys.cpu_pct >= 80.0 {
                    WARN
                } else {
                    COL_CPU
                };
                let cpu_key = sys.cpu_pct.round_ties_even() as i32;
                PERF_CARD_STRS.with(|c| {
                    with_cached_i32(
                        &mut c.borrow_mut().cpu_pct,
                        cpu_key,
                        || format!("{:.0}%", sys.cpu_pct),
                        |lbl| {
                            shell_chrome::meter_bar(
                                ui,
                                t!("shell.sys_cpu"),
                                lbl,
                                cpu_frac,
                                cpu_col,
                            );
                        },
                    );
                });

                // System GPU %
                match sys.gpu_pct {
                    Some(gp) => {
                        let gpu_frac = (gp / 100.0).clamp(0.0, 1.0);
                        let gpu_col = if gp >= 96.0 {
                            BAD
                        } else if gp >= 85.0 {
                            WARN
                        } else {
                            COL_GPU
                        };
                        shell_chrome::meter_bar(
                            ui,
                            t!("shell.sys_gpu"),
                            perf_hud::fmt_gpu_pct(gp).trim(),
                            gpu_frac,
                            gpu_col,
                        );
                    }
                    None => {
                        shell_chrome::meter_bar(ui, t!("shell.sys_gpu"), "—", 0.0, TEXT3);
                    }
                }

                // System GPU VRAM
                if sys.vram_budget_mib > 0 {
                    let frac =
                        (sys.vram_used_mib as f32 / sys.vram_budget_mib as f32).clamp(0.0, 1.0);
                    let col = if frac > 0.92 {
                        BAD
                    } else if frac > 0.82 {
                        WARN
                    } else {
                        COL_VRAM
                    };
                    PERF_CARD_STRS.with(|c| {
                        with_cached_pair(
                            &mut c.borrow_mut().vram,
                            sys.vram_used_mib,
                            sys.vram_budget_mib,
                            || format!("{} / {} MiB", sys.vram_used_mib, sys.vram_budget_mib),
                            |lbl| shell_chrome::meter_bar(ui, t!("shell.gpu_vram"), lbl, frac, col),
                        );
                    });
                }

                // System RAM
                if sys.ram_total_mib > 0 {
                    let frac = (sys.ram_used_mib as f32 / sys.ram_total_mib as f32).clamp(0.0, 1.0);
                    let col = if frac > 0.92 {
                        BAD
                    } else if frac > 0.82 {
                        WARN
                    } else {
                        ACCENT_HI
                    };
                    PERF_CARD_STRS.with(|c| {
                        with_cached_pair(
                            &mut c.borrow_mut().ram,
                            sys.ram_used_mib,
                            sys.ram_total_mib,
                            || format!("{} / {} MiB", sys.ram_used_mib, sys.ram_total_mib),
                            |lbl| shell_chrome::meter_bar(ui, t!("shell.sys_ram"), lbl, frac, col),
                        );
                    });
                }
            });
        });
    });
}

pub(super) fn draw_perf_player_tune_controls(
    ui: &mut egui::Ui,
    view: &ShellSessionView,
    c: &CopyPerf,
    scale_ov: Option<u8>,
    pane_cap: Option<u16>,
    actions: &mut Vec<ShellAction>,
) {
    ui.push_id("tune-controls", |ui| {
        ui.add_space(6.0);
        widgets::divider(ui);
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(t!("shell.res_scale"))
                    .font(theme::font(11.0))
                    .color(TEXT2),
            );
            let eff_global =
                if view.perf.render_scale == peerparty_protocol::session::RENDER_SCALE_AUTO {
                    c.render_scale
                } else {
                    view.perf.render_scale
                };
            let lang = peerparty_rt::i18n::code();
            let clicked_auto = PERF_CARD_STRS.with(|cell| {
                let mut cache = cell.borrow_mut();
                let hit = matches!(
                    cache.auto_scale.as_ref(),
                    Some((l, pct, _)) if *l == lang && *pct == eff_global
                );
                if !hit {
                    cache.auto_scale = Some((
                        lang,
                        eff_global,
                        format!("{} ({}%)", t!("shell.fps_auto"), eff_global),
                    ));
                }
                let lbl = cache.auto_scale.as_ref().map_or("", |(_, _, s)| s.as_str());
                shell_chrome::pill_button(ui, lbl, scale_ov.is_none())
            });
            if clicked_auto {
                actions.push(ShellAction::SetPaneRenderScale {
                    index: c.index,
                    scale: None,
                });
            }
            for (pct, lbl) in RENDER_SCALE_PRESETS {
                if shell_chrome::pill_button(ui, lbl, scale_ov == Some(pct)) {
                    actions.push(ShellAction::SetPaneRenderScale {
                        index: c.index,
                        scale: Some(pct),
                    });
                }
            }
        });
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(t!("shell.fps_cap"))
                    .font(theme::font(11.0))
                    .color(TEXT2),
            );
            if shell_chrome::pill_button(ui, t!("shell.fps_auto"), pane_cap.is_none()) {
                actions.push(ShellAction::SetPaneFpsCap {
                    index: c.index,
                    cap: None,
                });
            }
            for (cap, lbl) in [
                (30u16, "30"),
                (45, "45"),
                (60, "60"),
                (90, "90"),
                (120, "120"),
            ] {
                if shell_chrome::pill_button(ui, lbl, pane_cap == Some(cap)) {
                    actions.push(ShellAction::SetPaneFpsCap {
                        index: c.index,
                        cap: Some(cap),
                    });
                }
            }
        });
    });
}

pub(super) fn draw_perf_hardware_card(
    ui: &mut egui::Ui,
    view: &ShellSessionView,
    sharing: bool,
    actions: &mut Vec<ShellAction>,
) {
    ui.push_id("perf-hardware", |ui| {
        shell_chrome::section_card(
            ui,
            Some(t!("perf.hardware_title")),
            Some(Icon::Settings),
            |ui| {
                // Nothing to share out with a single copy.
                if sharing {
                    // Share GPU memory budget (Restart required!)
                    let mut vram_on = view.perf.vram_budget_saved;
                    let vram_pending =
                        view.perf.vram_budget_saved != view.perf.vram_budget_at_launch;
                    widgets::action_row(
                        ui,
                        |ui| {
                            if widgets::switch(ui, &mut vram_on).changed() {
                                actions.push(ShellAction::SetVramBudget(vram_on));
                            }
                        },
                        |ui| {
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(t!("game.adv_vram_budget"))
                                            .font(theme::strong(12.0))
                                            .color(TEXT),
                                    );
                                    if vram_pending {
                                        mini_badge(ui, t!("perf.badge_restart_pending"), WARN);
                                    } else {
                                        mini_badge(ui, t!("perf.badge_restart"), WARN);
                                    }
                                });
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t!("game.adv_vram_budget_sub"))
                                            .font(theme::font(10.8))
                                            .color(TEXT3),
                                    )
                                    .wrap(),
                                );
                            });
                        },
                    );
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(6.0);

                    // Balance CPU cores (Affinity applies LIVE; worker thread scaling applies on Restart!)
                    let mut cpu_on = view.perf.cpu_balance_live;
                    let cpu_pending = view.perf.cpu_balance_live != view.perf.cpu_balance_at_launch;
                    widgets::action_row(
                        ui,
                        |ui| {
                            if widgets::switch(ui, &mut cpu_on).changed() {
                                actions.push(ShellAction::SetCpuBalance(cpu_on));
                            }
                        },
                        |ui| {
                            ui.vertical(|ui| {
                                ui.horizontal_wrapped(|ui| {
                                    ui.label(
                                        RichText::new(t!("game.adv_cpu_balance"))
                                            .font(theme::strong(12.0))
                                            .color(TEXT),
                                    );
                                    if cpu_pending {
                                        mini_badge(ui, t!("perf.badge_cpu_restart_pending"), WARN);
                                    } else {
                                        mini_badge(ui, t!("perf.badge_cpu_hybrid"), ACCENT_HI);
                                    }
                                });
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(t!("game.adv_cpu_balance_sub"))
                                            .font(theme::font(10.8))
                                            .color(TEXT3),
                                    )
                                    .wrap(),
                                );
                            });
                        },
                    );
                    ui.add_space(6.0);
                    widgets::divider(ui);
                    ui.add_space(6.0);
                }

                // Boost game process priority & disable Windows background EcoQoS throttling (100% Live!)
                let mut boost_on = view.perf.priority_boost;
                widgets::action_row(
                    ui,
                    |ui| {
                        if widgets::switch(ui, &mut boost_on).changed() {
                            actions.push(ShellAction::SetPriorityBoost(boost_on));
                        }
                    },
                    |ui| {
                        ui.vertical(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                ui.label(
                                    RichText::new(t!("perf.priority_boost"))
                                        .font(theme::strong(12.0))
                                        .color(TEXT),
                                );
                                mini_badge(ui, t!("perf.badge_live"), GOOD);
                            });
                            ui.add(
                                egui::Label::new(
                                    RichText::new(t!("perf.priority_boost_sub"))
                                        .font(theme::font(10.8))
                                        .color(TEXT3),
                                )
                                .wrap(),
                            );
                        });
                    },
                );
            },
        );
    });
}

pub(super) fn draw_perf_hud_card(
    ui: &mut egui::Ui,
    view: &ShellSessionView,
    actions: &mut Vec<ShellAction>,
) {
    ui.push_id("perf-hud", |ui| {
        shell_chrome::section_card(ui, Some(t!("perf.hud_title")), Some(Icon::Bolt), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(t!("perf.hud_mode"))
                        .font(theme::font(11.5))
                        .color(TEXT2),
                );
                for mode in PerfHudMode::ALL {
                    if shell_chrome::pill_button(ui, mode.label(), view.perf.perf_hud == mode) {
                        actions.push(ShellAction::SetPerfHudMode(mode));
                    }
                }
            });
            ui.add_space(5.0);
            let mut show_graph = view.perf.perf_hud_graph;
            widgets::action_row(
                ui,
                |ui| {
                    if widgets::switch(ui, &mut show_graph).changed() {
                        actions.push(ShellAction::SetPerfHudGraph(show_graph));
                    }
                },
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(t!("perf.hud_graph"))
                                .font(theme::font(11.5))
                                .color(TEXT),
                        );
                        mini_badge(ui, "Ctrl+Alt+P", ACCENT_HI);
                    });
                },
            );
            ui.add_space(2.0);
            ui.add(
                egui::Label::new(
                    RichText::new(t!("perf.hud_sub"))
                        .font(theme::font(10.5))
                        .color(TEXT3),
                )
                .wrap(),
            );
        });
    });
}

#[derive(Clone, Default)]
struct MiniBadgeGalleyCache {
    ppp_bits: u32,
    entries: std::collections::HashMap<String, std::sync::Arc<egui::Galley>>,
}

const MINI_BADGE_CACHE_CAP: usize = 64;

fn cached_mini_badge_galley(
    ctx: &egui::Context,
    painter: &egui::Painter,
    text: &str,
) -> std::sync::Arc<egui::Galley> {
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let id = egui::Id::unique("perf-mini-badge-galleys");
    if let Some(hit) = ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_insert_with(id, MiniBadgeGalleyCache::default);
        if cache.ppp_bits != ppp_bits {
            cache.ppp_bits = ppp_bits;
            cache.entries.clear();
        }
        cache.entries.get(text).cloned()
    }) {
        return hit;
    }
    let gal = painter.layout_no_wrap(text.to_owned(), theme::strong(9.5), Color32::PLACEHOLDER);
    ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_insert_with(id, MiniBadgeGalleyCache::default);
        if cache.ppp_bits != ppp_bits {
            cache.ppp_bits = ppp_bits;
            cache.entries.clear();
        }
        if cache.entries.len() >= MINI_BADGE_CACHE_CAP {
            cache.entries.clear();
        }
        cache
            .entries
            .insert(text.to_owned(), std::sync::Arc::clone(&gal));
    });
    gal
}

/// Renders a crisp, compact inline status badge (e.g. `Live`, `Restart required`, `64°C`).
pub(super) fn mini_badge(ui: &mut egui::Ui, text: &str, col: Color32) {
    let gal = cached_mini_badge_galley(ui.ctx(), ui.painter(), text);
    let (r, _) = ui.allocate_exact_size(gal.size() + vec2(10.0, 5.0), egui::Sense::hover());
    let p = ui.painter();
    p.rect_filled(r, CornerRadius::same(5), col.gamma_multiply(0.16));
    p.rect_stroke(
        r,
        CornerRadius::same(5),
        Stroke::new(0.8, col.gamma_multiply(0.48)),
        StrokeKind::Inside,
    );
    p.galley(
        pos2(
            r.center().x - gal.size().x * 0.5,
            r.center().y - gal.size().y * 0.5,
        ),
        gal,
        col,
    );
}

/// Computes the target FPS for a single copy's sparkline and color thresholds using
/// its hosting monitor's refresh rate (or the explicit FPS cap when set).
pub(crate) fn copy_target_fps(
    fps_cap: u16,
    sync: peerparty_layout::StudioSync,
    monitor_hz: u32,
) -> f32 {
    if fps_cap > 0 {
        f32::from(fps_cap)
    } else {
        let hz = monitor_hz.max(30) as f32;
        match sync {
            peerparty_layout::StudioSync::Half => hz * 0.5,
            peerparty_layout::StudioSync::Third => hz / 3.0,
            _ => hz,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mini_badge_galley_cache_hits_and_invalidates_on_ppp_and_text() {
        let ctx = egui::Context::default();
        let mut first = None;
        let mut second = None;
        let mut other = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            first = Some(cached_mini_badge_galley(ui.ctx(), ui.painter(), "Live"));
            second = Some(cached_mini_badge_galley(ui.ctx(), ui.painter(), "Live"));
            other = Some(cached_mini_badge_galley(ui.ctx(), ui.painter(), "Restart"));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(b), Some(c)) = (first.as_ref(), second.as_ref(), other.as_ref()) {
            assert!(std::sync::Arc::ptr_eq(a, b));
            assert!(!std::sync::Arc::ptr_eq(a, c));
        } else {
            panic!("expected cached galleys to be produced");
        }

        ctx.set_pixels_per_point(2.0);
        let mut scaled = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            scaled = Some(cached_mini_badge_galley(ui.ctx(), ui.painter(), "Live"));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(s)) = (first.as_ref(), scaled.as_ref()) {
            assert!(!std::sync::Arc::ptr_eq(a, s));
        } else {
            panic!("expected scaled galley to be produced");
        }
    }
}

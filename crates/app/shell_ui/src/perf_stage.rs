//! Live View Stage RTSS-style per-pane telemetry overlay for the `Performance` tab.
//!
//! Renders un-dimmed, razor-sharp corner OSD cards directly over each live split-screen
//! pane in `stage_rect` (plus a floating System Telemetry Ribbon in the top-right corner)
//! so users can tune Resolution Scale, CAS, VSync, and FPS Caps while watching live frames
//! and real-time metrics side-by-side.

use eframe::egui::{self, Pos2, Rect, Stroke, StrokeKind, pos2};

use super::perf::copy_target_fps;
use super::{ShellSessionView, ShellUi, map_slot_to_stage};
use peerparty_layout::{PLAYER_COLORS, StudioInfo, slot_monitor};
use peerparty_perf::hud as perf_hud;
use peerparty_perf::{PerfHudMode, PerfSnapshot};

pub(super) struct PerfStageArgs<'a> {
    pub stage_rect: Rect,
    pub ease: f32,
    pub studio_info: &'a StudioInfo,
    pub view: &'a ShellSessionView,
    pub perf: &'a PerfSnapshot,
    pub cursor: Pos2,
    pub pressed_now: bool,
    pub clicked_mon_pill: bool,
}

impl ShellUi {
    /// Draws top-left RTSS-style telemetry OSD cards on each live pane in `stage_rect`
    /// plus the top-right System Telemetry Ribbon. Returns `true` if the pointer is
    /// hovering or clicked one of the interactive OSD cards (so stage-click Resume stays
    /// out of the way when inspecting a player).
    pub(super) fn draw_perf_stage_overlay(
        &mut self,
        ctx: &egui::Context,
        args: PerfStageArgs<'_>,
    ) -> bool {
        let PerfStageArgs {
            stage_rect,
            ease,
            studio_info,
            view,
            perf,
            cursor,
            pressed_now,
            clicked_mon_pill,
        } = args;
        if ease <= 0.05 || stage_rect.width() < 80.0 || stage_rect.height() < 50.0 {
            return false;
        }
        let layer = egui::LayerId::new(egui::Order::Middle, egui::Id::unique("shell-perf-stage"));
        let p = ctx.layer_painter(layer);
        let pointer_free = self.pointer.visible
            && !clicked_mon_pill
            && !egui::Popup::is_any_open(ctx)
            && !ctx.is_pointer_over_egui();

        // Preview the chosen In-Game HUD density live on the stage (defaulting to Compact when
        // In-Game HUD is Off so the Performance tab's Live View always displays rich metrics).
        let stage_mode = match view.perf.perf_hud {
            PerfHudMode::Off => PerfHudMode::Compact,
            other => other,
        };
        let mon_count = view.chrome.monitor_count.max(1);
        let active_mon = self.studio.active_monitor.min(mon_count - 1);
        let mon_pills_right = stage_rect.left() + view.chrome.monitor_count as f32 * 38.0 + 18.0;

        let mut hovered_any_osd = false;
        let mut system_ribbon_top_y = stage_rect.top() + 10.0;

        for (i, slot) in self.studio.slots.iter().enumerate() {
            if slot_monitor(slot, mon_count) != active_mon {
                continue;
            }
            if let Some(z) = studio_info.zoomed
                && z != i
            {
                continue;
            }
            let Some(copy) = perf.copies.get(i) else {
                continue;
            };
            let mapped = if studio_info.zoomed == Some(i) {
                stage_rect
            } else {
                map_slot_to_stage(slot, stage_rect)
            };
            if mapped.width() < 90.0 || mapped.height() < 40.0 {
                continue;
            }

            let margin = 8.0;
            // Offset top-left pane OSD below the M1/M2 switcher pills when multi-monitor is active.
            let mon_off = if view.chrome.monitor_count > 1
                && mapped.top() < stage_rect.top() + 34.0
                && mapped.left() < mon_pills_right
            {
                28.0
            } else {
                0.0
            };
            let origin = pos2(mapped.left() + margin, mapped.top() + margin + mon_off);
            let max_w = (mapped.width() - margin * 2.0).max(80.0);
            let max_h = (mapped.height() - margin * 2.0 - mon_off).max(28.0);
            let pane_cap = view
                .perf
                .pane_fps_caps
                .get(i)
                .copied()
                .flatten()
                .unwrap_or(view.perf.fps_cap);
            let target_fps = copy_target_fps(
                pane_cap,
                view.perf.sync,
                if copy.monitor_hz >= 30 {
                    copy.monitor_hz
                } else {
                    perf.system.target_hz
                },
            );

            let selected = self.perf_tab.selected_pane == Some(i);
            let osd_rect = perf_hud::paint_pane_osd(
                &p,
                perf_hud::PaneOsdArgs {
                    top_left: origin,
                    max_w,
                    max_h,
                    copy,
                    target_fps,
                    mode: stage_mode,
                    show_graph: view.perf.perf_hud_graph,
                    upscale: view.perf.upscale,
                    alpha: ease,
                    highlighted: selected,
                },
            );
            if osd_rect != Rect::NOTHING {
                // Keep subtle player border highlight when selected so user sees which pane is focused.
                if selected {
                    let col = PLAYER_COLORS[i % PLAYER_COLORS.len()];
                    p.rect_stroke(
                        mapped.shrink(2.0),
                        6.0,
                        Stroke::new(1.8, col.gamma_multiply(0.85 * ease)),
                        StrokeKind::Inside,
                    );
                }
                if pointer_free && osd_rect.contains(cursor) {
                    hovered_any_osd = true;
                    ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
                    if pressed_now {
                        self.perf_tab.selected_pane = if selected { None } else { Some(i) };
                        self.cache.dirty = true;
                    }
                }
                // Avoid colliding the top-right System Ribbon with an OSD card on single/wide top panes.
                if osd_rect.top() < stage_rect.top() + 36.0
                    && osd_rect.right() > stage_rect.right() - 260.0
                {
                    system_ribbon_top_y = stage_rect.bottom() - 34.0;
                }
            }
        }

        // Floating System Telemetry Ribbon in top-right (or bottom-right if crowded) of Live Stage.
        let ribbon_avail = (stage_rect.width() - 24.0).min(520.0);
        if ribbon_avail >= 160.0 {
            let ribbon_r = perf_hud::paint_system_ribbon(
                &p,
                pos2(stage_rect.right() - 10.0, system_ribbon_top_y),
                ribbon_avail,
                &perf.system,
                ease,
            );
            if pointer_free && ribbon_r != Rect::NOTHING && ribbon_r.contains(cursor) {
                hovered_any_osd = true;
            }
        }

        hovered_any_osd
    }
}

use eframe::egui;

use super::super::*;
use peerparty_gfx::gpu_egui;
use peerparty_perf::hud as perf_hud;

/// Copies or premultiplied source-over blends a pane's BGRA software `canvas` into a
/// monitor-sized premultiplied RGBA8 `dst` buffer at `(pane_x, pane_y)`, clipped safely
/// to `(mon_w, mon_h)`.
fn composite_canvas_into_monitor_rgba(
    dst: &mut [u8],
    mon_w: usize,
    mon_h: usize,
    canvas: &peerparty_gfx::raster::Canvas,
    pane_x: i32,
    pane_y: i32,
    blend: bool,
) {
    let Some(src_len) = canvas.w.checked_mul(canvas.h) else {
        return;
    };
    let Some(dst_len) = mon_w.checked_mul(mon_h).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    if mon_w == 0
        || mon_h == 0
        || canvas.w == 0
        || canvas.h == 0
        || canvas.px.len() != src_len
        || dst.len() < dst_len
    {
        return;
    }
    let sx_start = (-pane_x).max(0) as usize;
    let dx_start = pane_x.max(0) as usize;
    let copy_w = canvas
        .w
        .saturating_sub(sx_start)
        .min(mon_w.saturating_sub(dx_start));
    if copy_w == 0 {
        return;
    }
    for sy in 0..canvas.h {
        let dy = pane_y.saturating_add(sy as i32);
        if dy < 0 || dy as usize >= mon_h {
            continue;
        }
        let dy = dy as usize;
        let src_row = sy * canvas.w + sx_start;
        let dst_row = (dy * mon_w + dx_start) * 4;
        for k in 0..copy_w {
            let Some(&px) = canvas.px.get(src_row + k) else {
                continue;
            };
            let sa = ((px >> 24) & 0xff) as u8;
            if blend && sa == 0 {
                continue;
            }
            let sb = (px & 0xff) as u8;
            let sg = ((px >> 8) & 0xff) as u8;
            let sr = ((px >> 16) & 0xff) as u8;
            let o = dst_row + k * 4;
            let Some(dst_px) = dst.get_mut(o..o + 4) else {
                continue;
            };
            let [dr, dg, db, da] = dst_px else {
                continue;
            };
            if !blend || sa == 255 || *da == 0 {
                *dr = sr;
                *dg = sg;
                *db = sb;
                *da = sa;
            } else {
                let inv = 255u16 - u16::from(sa);
                *dr = u16::from(sr)
                    .saturating_add((u16::from(*dr) * inv + 127) / 255)
                    .min(255) as u8;
                *dg = u16::from(sg)
                    .saturating_add((u16::from(*dg) * inv + 127) / 255)
                    .min(255) as u8;
                *db = u16::from(sb)
                    .saturating_add((u16::from(*db) * inv + 127) / 255)
                    .min(255) as u8;
                *da = u16::from(sa)
                    .saturating_add((u16::from(*da) * inv + 127) / 255)
                    .min(255) as u8;
            }
        }
    }
}

/// Blits a pane's premultiplied BGRA software overlay `canvas` into a monitor-sized
/// premultiplied RGBA8 `dst` buffer at `(pane_x, pane_y)`, clipped safely to `(mon_w, mon_h)`.
pub(crate) fn blit_canvas_into_monitor_rgba(
    dst: &mut [u8],
    mon_w: usize,
    mon_h: usize,
    canvas: &peerparty_gfx::raster::Canvas,
    pane_x: i32,
    pane_y: i32,
) {
    composite_canvas_into_monitor_rgba(dst, mon_w, mon_h, canvas, pane_x, pane_y, false);
}

/// Whether monitor `mon` may composite lightweight corner toasts on its Linux Vulkan
/// output (suppressed whenever `ShellUi`, `LayoutStudio`, or a Compact Overlay owns `mon`).
pub(crate) fn unix_monitor_allows_toast(
    mon: usize,
    shell_monitor: Option<usize>,
    studio_monitor: Option<usize>,
    overlay_owner: Option<OverlayOwner>,
) -> bool {
    shell_monitor != Some(mon) && studio_monitor != Some(mon) && overlay_owner.is_none()
}

/// Native GPU `egui` renderer for Linux/SteamOS Performance HUDs and corner toasts.
/// Tessellates all active panes' HUDs and toasts for a monitor into a single lightweight
/// `EguiLayer` + incremental `TexturesDelta`, avoiding full-monitor CPU RGBA8 allocations.
#[derive(Default)]
pub(in super::super) struct UnixToastHudRenderer {
    ctx: egui::Context,
    fonts_ready: bool,
    tex_cache: gpu_egui::EguiTextureCache,
}

pub(in super::super) struct ToastMonitorFrame<'a> {
    pub(in super::super) mon_w: u32,
    pub(in super::super) mon_h: u32,
    pub(in super::super) scale: f32,
    pub(in super::super) time: f64,
    pub(in super::super) hud_panes: &'a [(usize, peerparty_protocol::session::PaneRect)],
    pub(in super::super) perf_snap: Option<&'a perf::PerfSnapshot>,
    pub(in super::super) pane_fps_caps: &'a [Option<u16>],
    pub(in super::super) global_cap: u16,
    pub(in super::super) sync: StudioSync,
    pub(in super::super) hud_mode: perf::PerfHudMode,
    pub(in super::super) show_graph: bool,
    pub(in super::super) upscale: bool,
    pub(in super::super) toast_panes: &'a [(usize, peerparty_protocol::session::PaneRect)],
    pub(in super::super) need_snapshot: bool,
}

impl UnixToastHudRenderer {
    pub(in super::super) fn render_monitor(
        &mut self,
        frame: ToastMonitorFrame<'_>,
        mut paint_toast: impl FnMut(usize, &mut egui::Ui) -> Option<egui::Rect>,
    ) -> (Option<gpu_egui::EguiLayer>, egui::TexturesDelta, bool) {
        let ToastMonitorFrame {
            mon_w,
            mon_h,
            scale,
            time,
            hud_panes,
            perf_snap,
            pane_fps_caps,
            global_cap,
            sync,
            hud_mode,
            show_graph,
            upscale,
            toast_panes,
            need_snapshot,
        } = frame;
        if mon_w == 0 || mon_h == 0 || (hud_panes.is_empty() && toast_panes.is_empty()) {
            return (None, egui::TexturesDelta::default(), false);
        }
        if !self.fonts_ready {
            peerparty_ui_kit::theme::apply(&self.ctx);
            self.fonts_ready = true;
        }
        let ppp =
            ((mon_h as f32 / 900.0).clamp(0.85, 2.0) * scale.clamp(0.75, 1.5)).clamp(0.75, 2.5);
        let mon_rect = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(mon_w as f32 / ppp, mon_h as f32 / ppp),
        );
        let mut raw = egui::RawInput {
            screen_rect: Some(mon_rect),
            time: Some(time),
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        self.ctx.set_pixels_per_point(ppp);

        let mut any_drawn = false;
        let out = self.ctx.run_ui(raw, |ui| {
            if let Some(snap) = perf_snap {
                for &(i, pr) in hud_panes {
                    let Some(copy) = snap.copies.get(i) else {
                        continue;
                    };
                    let pane_pt = egui::Rect::from_min_size(
                        egui::pos2(pr.x as f32 / ppp, pr.y as f32 / ppp),
                        egui::vec2(pr.width as f32 / ppp, pr.height as f32 / ppp),
                    )
                    .intersect(mon_rect);
                    if !pane_pt.is_positive() {
                        continue;
                    }
                    let cap = pane_fps_caps
                        .get(i)
                        .copied()
                        .flatten()
                        .unwrap_or(global_cap);
                    let tfps = if cap > 0 {
                        f32::from(cap)
                    } else {
                        let hz = copy.monitor_hz.max(30) as f32;
                        match sync {
                            StudioSync::Half => hz * 0.5,
                            StudioSync::Third => hz / 3.0,
                            _ => hz,
                        }
                    };
                    let max_w = (pane_pt.width() - 16.0).clamp(96.0, 340.0);
                    let max_h = (pane_pt.height() - 16.0).clamp(32.0, 200.0);
                    let painter = ui.painter().with_clip_rect(pane_pt);
                    let drawn = perf_hud::paint_pane_osd(
                        &painter,
                        perf_hud::PaneOsdArgs {
                            top_left: pane_pt.min + egui::vec2(10.0, 10.0),
                            max_w,
                            max_h,
                            copy,
                            target_fps: tfps,
                            mode: hud_mode,
                            show_graph,
                            upscale,
                            alpha: 1.0,
                            highlighted: false,
                        },
                    );
                    if drawn != egui::Rect::NOTHING && drawn.width() >= 4.0 && drawn.height() >= 4.0
                    {
                        any_drawn = true;
                    }
                }
            }
            for &(i, pr) in toast_panes {
                let pane_pt = egui::Rect::from_min_size(
                    egui::pos2(pr.x as f32 / ppp, pr.y as f32 / ppp),
                    egui::vec2(pr.width as f32 / ppp, pr.height as f32 / ppp),
                )
                .intersect(mon_rect);
                if !pane_pt.is_positive() {
                    continue;
                }
                let mut pane_ui = ui.new_child(egui::UiBuilder::new().max_rect(pane_pt));
                pane_ui.set_clip_rect(pane_pt);
                if paint_toast(i, &mut pane_ui).is_some() {
                    any_drawn = true;
                }
            }
        });

        let raw_delta_non_empty = !out.textures_delta.is_empty();
        let mut out_delta = if need_snapshot {
            self.tex_cache.snapshot_delta()
        } else {
            egui::TexturesDelta::default()
        };
        self.tex_cache.apply_delta(out.textures_delta.clone());
        out_delta.append(out.textures_delta);

        let layer = if any_drawn {
            let shapes = self.ctx.tessellate(out.shapes, out.pixels_per_point);
            (!shapes.is_empty()).then_some(gpu_egui::EguiLayer {
                shapes,
                pixels_per_point: out.pixels_per_point,
            })
        } else {
            None
        };
        (layer, out_delta, raw_delta_non_empty)
    }
}

pub(super) type UnixToastPane = (
    usize,
    peerparty_protocol::session::PaneRect,
    Vec<(String, String)>,
);

/// Computes a stable cache key for a monitor's active Unix corner toasts, or `None` when
/// no pane on that monitor has visible corner toasts to composite.
#[cfg_attr(
    all(unix, not(test)),
    expect(dead_code, reason = "used only on non-Unix or in unit tests")
)]
pub(super) fn unix_monitor_toast_key(
    mon_w: u32,
    mon_h: u32,
    overlay_scale: f32,
    panes: &[UnixToastPane],
) -> Option<u64> {
    unix_monitor_toast_key_with_hud(mon_w, mon_h, overlay_scale, panes, None, true)
}

/// Computes a stable cache key for a monitor's active Unix corner toasts, optional
/// 2 Hz performance HUD tick `(tick_bucket, hud_mode, show_graph)`, and rendering path
/// (`use_gpu_egui` vs CPU `OverlayPixels` fallback).
pub(crate) fn unix_monitor_toast_key_with_hud(
    mon_w: u32,
    mon_h: u32,
    overlay_scale: f32,
    panes: &[UnixToastPane],
    hud_tag: Option<(u64, u8, u8)>,
    use_gpu_egui: bool,
) -> Option<u64> {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    if mon_w == 0 || mon_h == 0 || (panes.is_empty() && hud_tag.is_none()) {
        return None;
    }
    let mut h = DefaultHasher::new();
    mon_w.hash(&mut h);
    mon_h.hash(&mut h);
    ((overlay_scale * 1000.0) as u32).hash(&mut h);
    hud_tag.hash(&mut h);
    use_gpu_egui.hash(&mut h);
    for (idx, pr, list) in panes {
        idx.hash(&mut h);
        pr.x.hash(&mut h);
        pr.y.hash(&mut h);
        pr.width.hash(&mut h);
        pr.height.hash(&mut h);
        list.hash(&mut h);
    }
    Some(h.finish())
}

/// Premultiplied source-over blits a pane's BGRA software toast `canvas` into a
/// monitor-sized premultiplied RGBA8 `dst` buffer at `(pane_x, pane_y)`, clipping safely
/// to `(mon_w, mon_h)` and preserving any underlying pane's non-transparent pixels.
pub(crate) fn blend_canvas_into_monitor_rgba(
    dst: &mut [u8],
    mon_w: usize,
    mon_h: usize,
    canvas: &peerparty_gfx::raster::Canvas,
    pane_x: i32,
    pane_y: i32,
) {
    composite_canvas_into_monitor_rgba(dst, mon_w, mon_h, canvas, pane_x, pane_y, true);
}

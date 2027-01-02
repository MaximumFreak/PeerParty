//! Shared RTSS / MangoHud-inspired per-pane Performance OSD painter and 2 Hz in-game
//! compositor HUD rasterizer (Windows Layer 1 GPU quad + Linux Vulkan overlay).
//!
//! Zero game-thread involvement: during live gameplay, `HudRenderer` runs on the host at
//! 2 Hz (matching `PerfMonitor::SAMPLE_INTERVAL`) and produces tiny top-left BGRA/RGBA
//! bitmaps composited directly by PeerParty's own swap chain — never injecting into or
//! stalling any game's render pipeline.

use egui::{self, Color32, FontFamily, FontId, Pos2, Rect, Stroke, StrokeKind, pos2, vec2};

use crate::{CopyPerf, PerfHudMode, SystemPerf};
use peerparty_gfx::raster;
use peerparty_ui_kit::theme::{
    self, ACCENT_HI, BAD, GOOD, PLAYER_COLORS, TEXT, TEXT2, TEXT3, WARN,
};

const COL_GPU: Color32 = Color32::from_rgb(245, 182, 72);
const COL_VRAM: Color32 = Color32::from_rgb(80, 212, 232);
const COL_CPU: Color32 = Color32::from_rgb(112, 178, 255);
const COL_RAM: Color32 = Color32::from_rgb(176, 168, 224);

fn mono(size: f32) -> FontId {
    FontId::new(size, FontFamily::Monospace)
}

fn fps_health_color(fps: f32, target_fps: f32) -> Color32 {
    if fps < 0.5 {
        TEXT3
    } else if fps < target_fps * 0.65 {
        BAD
    } else if fps < target_fps * 0.85 {
        WARN
    } else if fps >= target_fps * 0.90 {
        GOOD
    } else {
        TEXT
    }
}

fn fmt_mem_compact(mib: u32) -> String {
    if mib >= 1024 {
        format!("{:.1}G", mib as f32 / 1024.0)
    } else {
        format!("{mib}M")
    }
}

/// Formats a GPU utilization percentage compactly for HUD and ribbon display.
pub fn fmt_gpu_pct(pct: f32) -> String {
    if (0.05..1.0).contains(&pct) {
        format!("{pct:.1}%")
    } else {
        format!("{pct:>2.0}%")
    }
}

/// Visual and layout parameters for [`paint_pane_osd`].
#[derive(Clone, Copy, Debug)]
pub struct PaneOsdArgs<'a> {
    /// Top-left anchor point inside the pane.
    pub top_left: Pos2,
    /// Maximum available width in points.
    pub max_w: f32,
    /// Maximum available height in points.
    pub max_h: f32,
    /// Performance metrics snapshot for this player copy.
    pub copy: &'a CopyPerf,
    /// Target frame rate used for health coloring and frametime scale.
    pub target_fps: f32,
    /// OSD density mode.
    pub mode: PerfHudMode,
    /// Whether to draw the scrolling frametime graph.
    pub show_graph: bool,
    /// Whether upscaling/CAS is enabled for the pane.
    pub upscale: bool,
    /// Overall opacity multiplier (`0.0..=1.0`).
    pub alpha: f32,
    /// Whether the pane border is highlighted as selected.
    pub highlighted: bool,
}

/// Paints an RTSS / MangoHud-style telemetry HUD card anchored at `args.top_left` inside a
/// pane of available size `(args.max_w, args.max_h)`. Returns the painted bounding `Rect`
/// for hover/click hit-testing in the Live View Stage.
pub fn paint_pane_osd(p: &egui::Painter, args: PaneOsdArgs<'_>) -> Rect {
    let PaneOsdArgs {
        top_left,
        max_w,
        max_h,
        copy,
        target_fps,
        mode,
        show_graph,
        upscale,
        alpha,
        highlighted,
    } = args;
    if mode == PerfHudMode::Off || max_w < 84.0 || max_h < 28.0 || alpha <= 0.01 {
        return Rect::NOTHING;
    }

    // Automatically downshift density on tiny split-screen panes so text never clips.
    let eff_mode = if max_w < 170.0 || max_h < 64.0 {
        PerfHudMode::Minimal
    } else if max_h < 105.0 && mode == PerfHudMode::Full {
        PerfHudMode::Compact
    } else {
        mode
    };
    let eff_graph = show_graph
        && eff_mode != PerfHudMode::Minimal
        && max_h
            >= if eff_mode == PerfHudMode::Full {
                132.0
            } else {
                96.0
            }
        && copy.frame_ms_history.len() >= 2;

    let scale = (max_w / 320.0).clamp(0.84, 1.08);
    let f_hdr = 11.0 * scale;
    let f_row = 10.0 * scale;
    let row_h = 14.5 * scale;
    let pad_x = 8.0 * scale;
    let pad_y = 6.0 * scale;
    let accent_w = 2.5;

    let col = PLAYER_COLORS
        .get(copy.index % PLAYER_COLORS.len())
        .copied()
        .unwrap_or(Color32::WHITE);
    let a = |c: Color32| c.gamma_multiply(alpha);

    // Build rows as rich monospace/strong lines so we can measure exact box size first.
    let p_tag = format!("P{}", copy.index + 1);
    let api_tag = if copy.api.is_empty() {
        String::new()
    } else {
        let up = copy.api.to_uppercase();
        if up == "VULKAN" {
            "VK".into()
        } else if up == "OPENGL" {
            "GL".into()
        } else {
            up
        }
    };
    let fps_col = fps_health_color(copy.fps, target_fps);
    let fps_txt = if copy.gone {
        "CLOSED".to_string()
    } else if copy.fps >= 0.5 {
        format!("{:>3.0} FPS {:>4.1}ms", copy.fps, copy.frame_ms)
    } else {
        "STARTING…".to_string()
    };

    // Row segments: Vec<(label, label_col, value, value_col)>
    let mut rows: Vec<Vec<(String, Color32)>> = Vec::new();

    if !copy.gone && eff_mode != PerfHudMode::Minimal {
        // Row 1: 1% Low + GPU % + VRAM
        let mut r1 = Vec::new();
        if copy.fps_1pct_low >= 0.5 {
            let low_col = if copy.fps_1pct_low < copy.fps * 0.65 {
                WARN
            } else {
                fps_health_color(copy.fps_1pct_low, target_fps)
            };
            r1.push(("1%L ".into(), TEXT3));
            r1.push((format!("{:>3.0}", copy.fps_1pct_low), low_col));
        }
        if let Some(gp) = copy.gpu_pct {
            if !r1.is_empty() {
                r1.push((" │ ".into(), Color32::from_white_alpha(44)));
            }
            r1.push(("GPU ".into(), COL_GPU));
            let gc = if gp >= 95.0 { WARN } else { TEXT };
            r1.push((fmt_gpu_pct(gp), gc));
        }
        if let Some(vram) = copy.vram_mib
            && vram > 0
        {
            if !r1.is_empty() {
                r1.push((" ".into(), TEXT3));
            }
            r1.push((fmt_mem_compact(vram), COL_VRAM));
        }
        if !r1.is_empty() {
            rows.push(r1);
        }

        // Row 2: CPU % + RAM + Scale
        let mut r2 = Vec::new();
        r2.push(("CPU ".into(), COL_CPU));
        let cc = if copy.cpu_pct >= 85.0 { WARN } else { TEXT };
        r2.push((format!("{:>2.0}%", copy.cpu_pct), cc));
        if copy.ram_mib > 0 {
            r2.push((" │ ".into(), Color32::from_white_alpha(44)));
            r2.push(("RAM ".into(), COL_RAM));
            r2.push((fmt_mem_compact(copy.ram_mib), TEXT));
        }
        if eff_mode == PerfHudMode::Compact && copy.render_scale < 100 {
            r2.push((" │ ".into(), Color32::from_white_alpha(44)));
            r2.push((format!("{}%", copy.render_scale), ACCENT_HI));
        }
        rows.push(r2);

        // Row 3 (Full only): Resolution + Scale + CAS + Jitter
        if eff_mode == PerfHudMode::Full {
            let mut r3 = Vec::new();
            if copy.viewport.0 > 0 {
                r3.push(("RES ".into(), TEXT3));
                r3.push((format!("{}×{}", copy.viewport.0, copy.viewport.1), TEXT2));
            }
            if !r3.is_empty() {
                r3.push((" │ ".into(), Color32::from_white_alpha(44)));
            }
            let sc_col = if copy.render_scale < 100 {
                ACCENT_HI
            } else {
                TEXT2
            };
            let cas = if copy.render_scale < 100 && upscale {
                " CAS"
            } else {
                ""
            };
            r3.push((format!("{}%{cas}", copy.render_scale), sc_col));
            if copy.pacing_jitter_ms >= 0.1 {
                r3.push((" │ ".into(), Color32::from_white_alpha(44)));
                let jc = if copy.pacing_jitter_ms >= 3.0 {
                    WARN
                } else {
                    TEXT2
                };
                r3.push((format!("±{:.1}ms", copy.pacing_jitter_ms), jc));
            }
            rows.push(r3);
        }
    }

    // Measure header & row widths accurately with egui galleys.
    let hdr_left_txt = if api_tag.is_empty() {
        p_tag
    } else {
        format!("{p_tag} {api_tag}")
    };
    let hdr_left = p.layout_no_wrap(hdr_left_txt, mono(f_hdr), a(col));
    let hdr_right = p.layout_no_wrap(fps_txt, mono(f_hdr), a(fps_col));
    let hdr_w = hdr_left.size().x + 10.0 + hdr_right.size().x;

    let mut row_galleys: Vec<std::sync::Arc<egui::Galley>> = Vec::with_capacity(rows.len());
    let mut max_row_w = hdr_w;
    for row in &rows {
        let mut job = egui::text::LayoutJob::default();
        for (txt, c) in row {
            job.append(txt, 0.0, egui::TextFormat::simple(mono(f_row), a(*c)));
        }
        let g = p.layout_job(job);
        max_row_w = max_row_w.max(g.size().x);
        row_galleys.push(g);
    }

    let graph_h = if eff_graph { 24.0 * scale } else { 0.0 };
    let graph_gap = if eff_graph { 4.0 * scale } else { 0.0 };
    let box_w = (accent_w + pad_x * 2.0 + max_row_w + 4.0).min(max_w);
    let box_h =
        (pad_y * 2.0 + (f_hdr + 4.0) + rows.len() as f32 * row_h + graph_gap + graph_h).min(max_h);
    let rect = Rect::from_min_size(top_left, vec2(box_w, box_h));

    // Backdrop: deep RTSS obsidian pill with player left accent bar.
    let bg = Color32::from_rgba_unmultiplied(8, 10, 16, (214.0 * alpha).round() as u8);
    let border = if highlighted {
        a(col)
    } else {
        Color32::from_rgba_unmultiplied(255, 255, 255, (28.0 * alpha).round() as u8)
    };
    p.rect_filled(rect, 5.5, bg);
    p.rect_stroke(
        rect,
        5.5,
        Stroke::new(if highlighted { 1.4 } else { 1.0 }, border),
        StrokeKind::Inside,
    );

    let bar = Rect::from_min_size(
        rect.min + vec2(1.0, 4.0),
        vec2(accent_w, (rect.height() - 8.0).max(4.0)),
    );
    p.rect_filled(bar, 1.2, a(col));

    let clip = p.with_clip_rect(rect.shrink(1.0));
    let left_x = rect.left() + accent_w + pad_x;
    let right_x = rect.right() - pad_x;
    let mut y = rect.top() + pad_y;

    // Header line: P1 API on left, FPS + ms right-aligned.
    clip.galley(pos2(left_x, y), hdr_left, a(col));
    let rx = (right_x - hdr_right.size().x).max(left_x + 28.0);
    clip.galley(pos2(rx, y), hdr_right, a(fps_col));
    y += f_hdr + 4.0;

    // Metric rows.
    for g in row_galleys {
        if y + row_h * 0.6 > rect.bottom() {
            break;
        }
        clip.galley(pos2(left_x, y), g, a(TEXT));
        y += row_h;
    }

    // Signature RTSS frametime line graph!
    if eff_graph && y + graph_gap + 12.0 <= rect.bottom() {
        y += graph_gap;
        let gr = Rect::from_min_max(
            pos2(left_x, y),
            pos2(right_x, (y + graph_h).min(rect.bottom() - pad_y * 0.5)),
        );
        paint_frametime_graph(&clip, gr, &copy.frame_ms_history, target_fps, col, alpha);
    }

    rect
}

/// Paints a crisp RTSS-style scrolling frametime graph (ms) with a subtle target-frametime
/// guide hairline and spike color highlights.
pub fn paint_frametime_graph(
    p: &egui::Painter,
    rect: Rect,
    samples_ms: &[f32],
    target_fps: f32,
    accent: Color32,
    alpha: f32,
) {
    if rect.width() < 24.0 || rect.height() < 10.0 {
        return;
    }
    let a = |c: Color32| c.gamma_multiply(alpha);
    p.rect_filled(
        rect,
        3.0,
        Color32::from_rgba_unmultiplied(4, 6, 10, (190.0 * alpha).round() as u8),
    );
    p.rect_stroke(
        rect,
        3.0,
        Stroke::new(0.8, Color32::from_white_alpha((22.0 * alpha) as u8)),
        StrokeKind::Inside,
    );

    if samples_ms.len() < 2 {
        return;
    }
    let target_ms = 1000.0 / target_fps.max(30.0);
    let max_sample = samples_ms.iter().copied().fold(0.0f32, f32::max);
    // Keep vertical scale anchored comfortably at >= 2x target frametime so flat pacing
    // looks reassuringly steady in the lower half, while spikes visibly jump upward.
    let y_max = (target_ms * 2.2).max(max_sample * 1.15).max(33.3);
    let inner = rect.shrink2(vec2(2.0, 2.0));

    // Target frametime reference line (e.g. 16.7ms for 60 Hz).
    let target_y = (inner.bottom() - (target_ms / y_max).clamp(0.0, 1.0) * inner.height())
        .clamp(inner.top(), inner.bottom());
    p.line_segment(
        [pos2(inner.left(), target_y), pos2(inner.right(), target_y)],
        Stroke::new(0.8, Color32::from_white_alpha((32.0 * alpha) as u8)),
    );

    let n = samples_ms.len();
    let dx = inner.width() / (n.saturating_sub(1).max(1) as f32);
    let y_of = |ms: f32| {
        (inner.bottom() - (ms / y_max).clamp(0.0, 1.0) * inner.height())
            .clamp(inner.top(), inner.bottom())
    };
    let Some(&first) = samples_ms.first() else {
        return;
    };
    let mut prev = pos2(inner.left(), y_of(first));

    // Color each segment by spike severity (smooth = player/good color, spike = amber/red).
    for (i, &ms) in samples_ms.iter().enumerate().skip(1) {
        let cur = pos2(inner.left() + i as f32 * dx, y_of(ms));
        let seg_col = if ms > target_ms * 1.75 {
            BAD
        } else if ms > target_ms * 1.28 {
            WARN
        } else {
            accent
        };
        p.line_segment([prev, cur], Stroke::new(1.3, a(seg_col)));
        prev = cur;
    }
}

/// Paints a sleek floating System Telemetry Ribbon anchored at `top_right` inside the
/// Performance tab's Live View Stage (`SYS  CPU 38% │ GPU 74% 62°C │ VRAM 6.4/12G │ RAM 14/32G`).
pub fn paint_system_ribbon(
    p: &egui::Painter,
    top_right: Pos2,
    max_w: f32,
    sys: &SystemPerf,
    alpha: f32,
) -> Rect {
    if max_w < 140.0 || alpha <= 0.01 {
        return Rect::NOTHING;
    }
    let a = |c: Color32| c.gamma_multiply(alpha);
    let font = mono(10.5);
    let mut job = egui::text::LayoutJob::default();
    let sep = |job: &mut egui::text::LayoutJob| {
        job.append(
            " │ ",
            0.0,
            egui::TextFormat::simple(font.clone(), a(Color32::from_white_alpha(46))),
        );
    };
    job.append(
        "SYS ",
        0.0,
        egui::TextFormat::simple(font.clone(), a(TEXT3)),
    );
    job.append(
        "CPU ",
        0.0,
        egui::TextFormat::simple(font.clone(), a(COL_CPU)),
    );
    let cpu_col = if sys.cpu_pct >= 90.0 { WARN } else { TEXT };
    job.append(
        &format!("{:.0}%", sys.cpu_pct),
        0.0,
        egui::TextFormat::simple(font.clone(), a(cpu_col)),
    );

    if let Some(gp) = sys.gpu_pct {
        sep(&mut job);
        job.append(
            "GPU ",
            0.0,
            egui::TextFormat::simple(font.clone(), a(COL_GPU)),
        );
        let gc = if gp >= 95.0 { WARN } else { TEXT };
        job.append(
            fmt_gpu_pct(gp).trim_start(),
            0.0,
            egui::TextFormat::simple(font.clone(), a(gc)),
        );
        if let Some(tc) = sys.gpu_temp_c {
            let tc_col = if tc >= 85.0 { WARN } else { TEXT2 };
            job.append(
                &format!(" {tc:.0}°C"),
                0.0,
                egui::TextFormat::simple(font.clone(), a(tc_col)),
            );
        }
    }
    if sys.vram_budget_mib > 0 && max_w >= 280.0 {
        sep(&mut job);
        job.append(
            "VRAM ",
            0.0,
            egui::TextFormat::simple(font.clone(), a(COL_VRAM)),
        );
        let frac = sys.vram_used_mib as f32 / sys.vram_budget_mib.max(1) as f32;
        let vc = if frac >= 0.90 {
            BAD
        } else if frac >= 0.82 {
            WARN
        } else {
            TEXT
        };
        job.append(
            &format!(
                "{}/{}",
                fmt_mem_compact(sys.vram_used_mib),
                fmt_mem_compact(sys.vram_budget_mib)
            ),
            0.0,
            egui::TextFormat::simple(font.clone(), a(vc)),
        );
    }
    if sys.ram_total_mib > 0 && max_w >= 400.0 {
        sep(&mut job);
        job.append(
            "RAM ",
            0.0,
            egui::TextFormat::simple(font.clone(), a(COL_RAM)),
        );
        job.append(
            &format!(
                "{}/{}",
                fmt_mem_compact(sys.ram_used_mib),
                fmt_mem_compact(sys.ram_total_mib)
            ),
            0.0,
            egui::TextFormat::simple(font.clone(), a(TEXT)),
        );
    }

    let gal = p.layout_job(job);
    let w = (gal.size().x + 16.0).min(max_w);
    let h = gal.size().y + 10.0;
    let rect = Rect::from_min_size(pos2(top_right.x - w, top_right.y), vec2(w, h));
    let bg = Color32::from_rgba_unmultiplied(8, 10, 16, (212.0 * alpha).round() as u8);
    p.rect_filled(rect, 6.0, bg);
    p.rect_stroke(
        rect,
        6.0,
        Stroke::new(1.0, Color32::from_white_alpha((28.0 * alpha) as u8)),
        StrokeKind::Inside,
    );
    let clip = p.with_clip_rect(rect.shrink(1.0));
    clip.galley(
        pos2(rect.left() + 8.0, rect.center().y - gal.size().y * 0.5),
        gal,
        a(TEXT),
    );
    rect
}

/// Host-side 2 Hz software rasterizer for the optional In-Game Performance HUD.
/// Produces compact BGRA `PaneToast` bitmaps on Windows and `raster::Canvas` overlays on
/// Linux with zero game-thread involvement.
pub struct HudRenderer {
    ctx: egui::Context,
    textures: raster::Textures,
    canvas: raster::Canvas,
    fonts_ready: bool,
}

impl Default for HudRenderer {
    fn default() -> Self {
        Self {
            ctx: egui::Context::default(),
            textures: raster::Textures::default(),
            canvas: raster::Canvas::new(1, 1),
            fonts_ready: false,
        }
    }
}

/// Input parameters for [`HudRenderer::rasterize_pane`] and `HudRenderer::render_win_hud` (Windows).
#[derive(Clone, Copy, Debug)]
pub struct HudRenderArgs<'a> {
    /// Pane pixel width.
    pub pane_w: u32,
    /// Pane pixel height.
    pub pane_h: u32,
    /// User HUD scale multiplier.
    pub scale: f32,
    /// Monotonic frame time in seconds.
    pub time: f64,
    /// Performance metrics snapshot for this player copy.
    pub copy: &'a CopyPerf,
    /// Target frame rate used for health coloring and frametime scale.
    pub target_fps: f32,
    /// OSD density mode.
    pub mode: PerfHudMode,
    /// Whether to draw the scrolling frametime graph.
    pub show_graph: bool,
    /// Whether upscaling/CAS is enabled for the pane.
    pub upscale: bool,
}

impl HudRenderer {
    fn ensure_fonts(&mut self) {
        if !self.fonts_ready {
            // egui's own fonts are not built in: without the system's, every character
            // draws as a box.
            theme::install_fonts(&self.ctx);
            theme::apply(&self.ctx);
            self.fonts_ready = true;
        }
    }

    /// Rasterizes pane `args.copy`'s top-left RTSS HUD into `self.canvas` and returns
    /// `(offset_x_px, offset_y_px, width_px, height_px)` relative to the pane's top-left.
    pub fn rasterize_pane(&mut self, args: HudRenderArgs<'_>) -> Option<(i32, i32, u32, u32)> {
        if args.mode == PerfHudMode::Off || args.pane_w < 120 || args.pane_h < 60 {
            return None;
        }
        self.ensure_fonts();
        let ppp = ((args.pane_h as f32 / 900.0).clamp(0.85, 2.0) * args.scale.clamp(0.75, 1.5))
            .clamp(0.75, 2.5);
        let max_w = (args.pane_w as f32 / ppp - 16.0).clamp(96.0, 340.0);
        let max_h = (args.pane_h as f32 / ppp - 16.0).clamp(32.0, 200.0);
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(
                Pos2::ZERO,
                vec2(max_w + 16.0, max_h + 16.0),
            )),
            time: Some(args.time),
            ..Default::default()
        };
        self.ctx.set_pixels_per_point(ppp);
        let mut drawn = Rect::NOTHING;
        let out = self.ctx.run_ui(input, |ui| {
            let p = ui.painter();
            drawn = paint_pane_osd(
                p,
                PaneOsdArgs {
                    top_left: pos2(2.0, 2.0),
                    max_w,
                    max_h,
                    copy: args.copy,
                    target_fps: args.target_fps,
                    mode: args.mode,
                    show_graph: args.show_graph,
                    upscale: args.upscale,
                    alpha: 1.0,
                    highlighted: false,
                },
            );
        });
        self.textures.apply(out.textures_delta);
        if drawn == Rect::NOTHING || drawn.width() < 4.0 || drawn.height() < 4.0 {
            return None;
        }
        let prims = self.ctx.tessellate(out.shapes, out.pixels_per_point);
        let x0 = (drawn.min.x * ppp).floor().max(0.0);
        let y0 = (drawn.min.y * ppp).floor().max(0.0);
        let cw = (((drawn.max.x * ppp).ceil() - x0).max(1.0) as usize).min(args.pane_w as usize);
        let ch = (((drawn.max.y * ppp).ceil() - y0).max(1.0) as usize).min(args.pane_h as usize);
        if self.canvas.w != cw || self.canvas.h != ch {
            self.canvas = raster::Canvas::new(cw, ch);
        }
        self.canvas.clear(Color32::TRANSPARENT);
        self.textures
            .draw(&mut self.canvas, &prims, out.pixels_per_point, (x0, y0));
        let margin = (10.0 * ppp).round() as i32;
        Some((margin, margin, cw as u32, ch as u32))
    }

    /// Rasterizes a pane HUD into a shared BGRA `PaneToast` for Windows GPU compositing.
    #[cfg(windows)]
    pub fn render_win_hud(
        &mut self,
        args: HudRenderArgs<'_>,
    ) -> Option<std::sync::Arc<peerparty_gfx::gpu::PaneToast>> {
        let (x, y, width, height) = self.rasterize_pane(args)?;
        let mut bgra = vec![0u8; self.canvas.px.len() * 4];
        for (dst, &px) in bgra.as_chunks_mut::<4>().0.iter_mut().zip(&self.canvas.px) {
            *dst = px.to_le_bytes();
        }
        Some(std::sync::Arc::new(peerparty_gfx::gpu::PaneToast {
            x,
            y,
            width,
            height,
            bgra,
        }))
    }

    /// Returns the most recently rasterized software canvas.
    #[cfg(any(unix, test))]
    pub fn canvas(&self) -> &raster::Canvas {
        &self.canvas
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::CaptureKind;

    fn sample_copy() -> CopyPerf {
        CopyPerf {
            index: 0,
            name: "Player 1".into(),
            pid: 1234,
            gone: false,
            fps: 59.8,
            frame_ms: 16.7,
            fps_1pct_low: 54.2,
            frame_ms_p99: 18.4,
            pacing_jitter_ms: 0.4,
            has_ring_perf: true,
            cpu_pct: 18.5,
            gpu_pct: Some(42.0),
            vram_mib: Some(2140),
            ram_mib: 3200,
            threads: 24,
            capture: CaptureKind::GpuShared,
            api: "d3d11".into(),
            viewport: (960, 1080),
            render_scale: 85,
            monitor: 0,
            monitor_hz: 60,
            fps_history: vec![60.0, 59.5, 60.0, 58.0, 60.0],
            frame_ms_history: vec![16.6, 16.8, 16.7, 17.2, 16.7],
        }
    }

    #[test]
    fn hud_renderer_rasterizes_all_modes_with_non_empty_pixels() {
        let mut r = HudRenderer::default();
        let c = sample_copy();
        assert!(
            r.rasterize_pane(HudRenderArgs {
                pane_w: 960,
                pane_h: 1080,
                scale: 1.0,
                time: 1.0,
                copy: &c,
                target_fps: 60.0,
                mode: PerfHudMode::Off,
                show_graph: true,
                upscale: true,
            })
            .is_none()
        );
        for mode in [
            PerfHudMode::Minimal,
            PerfHudMode::Compact,
            PerfHudMode::Full,
        ] {
            let dims = r
                .rasterize_pane(HudRenderArgs {
                    pane_w: 960,
                    pane_h: 1080,
                    scale: 1.0,
                    time: 1.0,
                    copy: &c,
                    target_fps: 60.0,
                    mode,
                    show_graph: true,
                    upscale: true,
                })
                .expect("HUD rasterized");
            assert!(dims.2 > 40 && dims.3 > 16, "mode {mode:?} dims={dims:?}");
            assert!(
                r.canvas().px.iter().any(|&px| (px >> 24) > 0),
                "mode {mode:?} produced visible pixels"
            );
        }
    }

    /// The HUD's own context gets the system's interface fonts: egui's built-in ones are
    /// not in the exe, so without them every character of the HUD drew as a box.
    #[test]
    fn hud_text_has_glyphs() {
        if peerparty_ui_kit::sys_fonts::ui_fonts().regular.is_none() {
            eprintln!("no system interface font: skipped");
            return;
        }
        let mut r = HudRenderer::default();
        let c = sample_copy();
        r.rasterize_pane(HudRenderArgs {
            pane_w: 960,
            pane_h: 1080,
            scale: 1.0,
            time: 1.0,
            copy: &c,
            target_fps: 60.0,
            mode: PerfHudMode::Full,
            show_graph: true,
            upscale: true,
        })
        .expect("HUD rasterized");
        let text = "FPS 0123456789 CPU GPU VRAM RAM ms %";
        for font in [mono(10.5), FontId::proportional(12.0)] {
            assert!(
                r.ctx.fonts_mut(|f| f.has_glyphs(&font, text)),
                "{font:?} has no glyphs for the HUD's text"
            );
        }
    }
}

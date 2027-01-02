use egui::{self, Color32, Rect, Response, RichText, Sense, Stroke, StrokeKind, pos2, vec2};

use crate::fx;
use crate::theme::{self, BAD, CARD, FIELD, TEXT, TEXT2, WARN};
use crate::widgets;
use peerparty_rt::t;

/// Sleek rounded telemetry meter bar with smooth animated fill and specular highlight.
pub fn meter_bar(ui: &mut egui::Ui, label: &str, value: &str, frac: f32, color: Color32) {
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.label(RichText::new(label).font(theme::font(11.5)).color(TEXT2));
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.label(RichText::new(value).font(theme::strong(11.5)).color(TEXT));
        });
    });
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 7.0), Sense::hover());
    let anim_frac = ui.ctx().animate_value_with_time(
        resp.id.with(label),
        frac.clamp(0.0, 1.0),
        if theme::effects() { 0.22 } else { 0.0 },
    );
    let p = ui.painter();
    p.rect_filled(r, 3.5, FIELD);
    p.rect_stroke(r, 3.5, Stroke::new(1.0, theme::line()), StrokeKind::Inside);
    let fill_w = (r.width() * anim_frac).max(0.0);
    if fill_w > 1.0 {
        let fill = Rect::from_min_size(r.min, vec2(fill_w, r.height()));
        if color == WARN || color == BAD {
            fx::glow(p, fill, 3.5, color.gamma_multiply(0.28), 6.0);
        }
        p.rect_filled(fill, 3.5, color);
        let hi = Rect::from_min_size(
            fill.min + vec2(2.0, 1.0),
            vec2((fill.width() - 4.0).max(0.0), 1.0),
        );
        p.rect_filled(hi, 0.5, Color32::from_white_alpha(52));
    }
}

/// Compact 60-sample FPS sparkline with target reference hairline, smooth filled area,
/// live endpoint indicator, and interactive pointer-hover OR gamepad/keyboard Left/Right
/// sample scrubbing. `sample_secs` is the interval between consecutive samples.
pub fn sparkline(
    ui: &mut egui::Ui,
    samples: &[f32],
    target_fps: f32,
    sample_secs: f32,
    color: Color32,
    height: f32,
) -> Response {
    let sense = if samples.len() >= 2 {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), sense);
    let resp = if samples.len() >= 2 {
        resp.on_hover_cursor(egui::CursorIcon::Crosshair)
    } else {
        resp
    };
    crate::nav::register_with(
        ui,
        &resp,
        crate::nav::NavFlags {
            locks_horizontal: samples.len() >= 2,
            locks_vertical: false,
        },
    );
    widgets::scroll_focused_into_view(ui, &resp);
    if !ui.is_rect_visible(rect) {
        return resp;
    }
    let focused = widgets::is_focused(&resp);
    let p = ui.painter();
    p.rect_filled(rect, 6.0, FIELD);
    p.rect_stroke(
        rect,
        6.0,
        Stroke::new(
            1.0,
            if resp.hovered() || focused {
                theme::line_strong()
            } else {
                theme::line()
            },
        ),
        StrokeKind::Inside,
    );

    if samples.len() < 2 {
        let mid_y = rect.center().y;
        p.line_segment(
            [
                pos2(rect.left() + 8.0, mid_y),
                pos2(rect.right() - 8.0, mid_y),
            ],
            Stroke::new(1.0, Color32::from_white_alpha(16)),
        );
        return resp;
    }

    let n = samples.len();
    let scrub_id = resp.id.with("scrub");
    handle_sparkline_scrub(ui, &resp, scrub_id, n);

    let target = if target_fps.is_finite() {
        target_fps.max(30.0)
    } else {
        30.0
    };
    let (min_sample, max_sample) = samples
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold((f32::INFINITY, 0.0f32), |(lo, hi), v| {
            (lo.min(v), hi.max(v))
        });
    let y_max = (max_sample * 1.12).max(target * 1.08).max(30.0);
    let inner = rect.shrink2(vec2(4.0, 4.0));
    let dx = inner.width() / (n.saturating_sub(1).max(1) as f32);

    // Subtle target-FPS reference hairline.
    let target_y = (inner.bottom() - (target / y_max).clamp(0.0, 1.0) * inner.height())
        .clamp(inner.top(), inner.bottom());
    p.line_segment(
        [pos2(inner.left(), target_y), pos2(inner.right(), target_y)],
        Stroke::new(1.0, Color32::from_white_alpha(20)),
    );

    let geom = cached_sparkline_geom(ui.ctx(), resp.id, inner, samples, target, y_max, color);
    p.add(egui::Shape::mesh(std::sync::Arc::clone(&geom.fill_mesh)));
    let hover_idx = resp
        .hover_pos()
        .filter(|pos| rect.contains(*pos))
        .map(|pos| {
            (((pos.x - inner.left()) / dx.max(0.001)).round() as isize).clamp(0, (n - 1) as isize)
                as usize
        });
    let inspect_idx = hover_idx.or_else(|| {
        focused.then(|| {
            let ago = ui
                .ctx()
                .data(|d| d.get_temp::<usize>(scrub_id))
                .unwrap_or(0)
                .min(n - 1);
            n - 1 - ago
        })
    });
    let inspect_pt = inspect_idx.and_then(|idx| geom.line_pts.get(idx).copied());
    let last_pt = geom.line_pts.last().copied();
    p.add(egui::epaint::PathShape::line(
        geom.line_pts.clone(),
        Stroke::new(1.6, color),
    ));

    let dot_color_for = |fps: f32| {
        if fps < target * 0.65 {
            BAD
        } else if fps < target * 0.85 {
            WARN
        } else {
            color
        }
    };

    if let Some(last_pt) = last_pt {
        let last_fps = samples
            .last()
            .copied()
            .filter(|v| v.is_finite())
            .unwrap_or(0.0);
        let dot_col = dot_color_for(last_fps);
        p.circle_filled(last_pt, 4.5, dot_col.gamma_multiply(0.28));
        p.circle_filled(last_pt, 2.5, dot_col);
    }

    if let (Some(idx), Some(pt)) = (inspect_idx, inspect_pt) {
        let raw_fps = samples.get(idx).copied().unwrap_or(0.0);
        let fps = if raw_fps.is_finite() { raw_fps } else { 0.0 };
        let dot_col = dot_color_for(fps);
        paint_sparkline_tooltip(SparklineTooltip {
            ui,
            resp: &resp,
            rect,
            inner,
            pt,
            idx,
            n,
            fps,
            sample_secs,
            dot_col,
        });
    } else if min_sample.is_finite() {
        let gal = cached_sparkline_stat_galley(ui.ctx(), p, resp.id, min_sample, max_sample);
        let pill = Rect::from_min_size(
            pos2(inner.right() - gal.size().x - 8.0, inner.top()),
            vec2(gal.size().x + 6.0, gal.size().y + 2.0),
        );
        p.rect_filled(
            pill,
            3.0,
            Color32::from_rgba_unmultiplied(FIELD.r(), FIELD.g(), FIELD.b(), 200),
        );
        p.galley(pill.center() - gal.size() * 0.5, gal, TEXT2);
    }

    widgets::ring(ui, &resp, 6.0);
    resp
}

fn handle_sparkline_scrub(ui: &egui::Ui, resp: &Response, scrub_id: egui::Id, n: usize) {
    if resp.gained_focus() {
        ui.ctx().data_mut(|d| d.insert_temp(scrub_id, 0usize));
    } else if resp.lost_focus() {
        ui.ctx().data_mut(|d| d.remove_temp::<usize>(scrub_id));
    }
    if resp.has_focus() {
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                resp.id,
                egui::EventFilter {
                    horizontal_arrows: true,
                    ..Default::default()
                },
            );
        });
        let (left, right, home, end) = ui.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft),
                i.key_pressed(egui::Key::ArrowRight),
                i.key_pressed(egui::Key::Home),
                i.key_pressed(egui::Key::End),
            )
        });
        let prev_ago = ui
            .ctx()
            .data(|d| d.get_temp::<usize>(scrub_id))
            .unwrap_or(0)
            .min(n - 1);
        let mut ago = prev_ago;
        if home {
            ago = n - 1;
        } else if end {
            ago = 0;
        } else {
            if left {
                ago = (ago + 1).min(n - 1);
            }
            if right {
                ago = ago.saturating_sub(1);
            }
        }
        if ago != prev_ago {
            widgets::mark_value_changed(ui.ctx());
        }
        ui.ctx().data_mut(|d| d.insert_temp(scrub_id, ago));
    }
}

struct SparklineTooltip<'a> {
    ui: &'a egui::Ui,
    resp: &'a Response,
    rect: Rect,
    inner: Rect,
    pt: egui::Pos2,
    idx: usize,
    n: usize,
    fps: f32,
    sample_secs: f32,
    dot_col: Color32,
}

fn paint_sparkline_tooltip(tip: SparklineTooltip<'_>) {
    let SparklineTooltip {
        ui,
        resp,
        rect,
        inner,
        pt,
        idx,
        n,
        fps,
        sample_secs,
        dot_col,
    } = tip;
    let p = ui.painter();
    p.line_segment(
        [pos2(pt.x, inner.top()), pos2(pt.x, inner.bottom())],
        Stroke::new(1.0, Color32::from_white_alpha(72)),
    );
    p.circle_filled(pt, 5.5, dot_col.gamma_multiply(0.32));
    p.circle_filled(pt, 3.0, dot_col);
    p.circle_stroke(pt, 3.0, Stroke::new(1.0, Color32::WHITE));

    // Floating tooltip on the Tooltip layer so it never clips outside the 30px sparkline.
    // Gate on `ui.opacity()` so the tooltip doesn't pop in at 100% alpha during panel fades.
    if ui.opacity() > 0.85 {
        let tp = ui.ctx().layer_painter(egui::LayerId::new(
            egui::Order::Tooltip,
            resp.id.with("spark-tip"),
        ));
        let gal = cached_sparkline_tip_galley(ui.ctx(), &tp, resp.id, idx, n, fps, sample_secs);
        let screen = ui.ctx().content_rect();
        let tip_w = gal.size().x + 14.0;
        let tip_h = gal.size().y + 8.0;
        let tx = (pt.x - tip_w * 0.5).clamp(
            screen.left() + 6.0,
            (screen.right() - tip_w - 6.0).max(screen.left() + 6.0),
        );
        let ty = if rect.top() - tip_h - 6.0 >= screen.top() + 4.0 {
            rect.top() - tip_h - 6.0
        } else {
            rect.bottom() + 6.0
        };
        let tr = Rect::from_min_size(pos2(tx, ty), vec2(tip_w, tip_h));
        tp.add(
            egui::Shadow {
                offset: [0, 3],
                blur: 10,
                spread: 0,
                color: Color32::from_black_alpha(120),
            }
            .as_shape(tr, 6.0),
        );
        tp.rect_filled(tr, 6.0, CARD);
        tp.rect_stroke(
            tr,
            6.0,
            Stroke::new(1.0, dot_col.gamma_multiply(0.75)),
            StrokeKind::Inside,
        );
        tp.galley(tr.center() - gal.size() * 0.5, gal, TEXT);
    }
}

struct SparkGeom {
    fill_mesh: std::sync::Arc<egui::Mesh>,
    line_pts: Vec<egui::Pos2>,
}

struct CachedSparkGeom {
    inner_bits: [u32; 4],
    sample_count: usize,
    target_bits: u32,
    color: Color32,
    samples_hash: u64,
    geom: std::sync::Arc<SparkGeom>,
}

fn hash_spark_samples(samples: &[f32]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    samples.len().hash(&mut h);
    for &v in samples {
        let bits = if v.is_finite() { v.to_bits() } else { 0 };
        bits.hash(&mut h);
    }
    h.finish()
}

fn cached_sparkline_geom(
    ctx: &egui::Context,
    id: egui::Id,
    inner: Rect,
    samples: &[f32],
    target: f32,
    y_max: f32,
    color: Color32,
) -> std::sync::Arc<SparkGeom> {
    let inner_bits = [
        inner.min.x.to_bits(),
        inner.min.y.to_bits(),
        inner.max.x.to_bits(),
        inner.max.y.to_bits(),
    ];
    let sample_count = samples.len();
    let target_bits = target.to_bits();
    let samples_hash = hash_spark_samples(samples);
    let cache_id = id.with("spark-geom");
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<CachedSparkGeom>>(cache_id))
        && hit.inner_bits == inner_bits
        && hit.sample_count == sample_count
        && hit.target_bits == target_bits
        && hit.color == color
        && hit.samples_hash == samples_hash
    {
        return std::sync::Arc::clone(&hit.geom);
    }

    let dx = inner.width() / (sample_count.saturating_sub(1).max(1) as f32);
    let mut pts = Vec::with_capacity(sample_count);
    for (i, &fps) in samples.iter().enumerate() {
        let fps = if fps.is_finite() { fps } else { 0.0 };
        let x = inner.left() + i as f32 * dx;
        let y = (inner.bottom() - (fps / y_max).clamp(0.0, 1.0) * inner.height())
            .clamp(inner.top(), inner.bottom());
        pts.push(pos2(x, y));
    }

    // Translucent area fill rendered as a single indexed mesh (2*n verts, 6*(n-1) indices).
    let fill_col = color.gamma_multiply(0.18);
    let mut mesh = egui::Mesh::default();
    mesh.vertices.reserve(sample_count * 2);
    mesh.indices.reserve((sample_count - 1) * 6);
    let base_y = inner.bottom();
    for (i, &pt) in pts.iter().enumerate() {
        let v = (i * 2) as u32;
        mesh.colored_vertex(pt, fill_col);
        mesh.colored_vertex(pos2(pt.x, base_y), fill_col);
        if i + 1 < sample_count {
            mesh.add_triangle(v, v + 2, v + 3);
            mesh.add_triangle(v, v + 3, v + 1);
        }
    }

    let geom = std::sync::Arc::new(SparkGeom {
        fill_mesh: std::sync::Arc::new(mesh),
        line_pts: pts,
    });
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            std::sync::Arc::new(CachedSparkGeom {
                inner_bits,
                sample_count,
                target_bits,
                color,
                samples_hash,
                geom: std::sync::Arc::clone(&geom),
            }),
        );
    });
    geom
}

struct CachedSparkStat {
    min_round: i32,
    max_round: i32,
    ppp_bits: u32,
    font_gen: u64,
    galley: std::sync::Arc<egui::Galley>,
}

fn cached_sparkline_stat_galley(
    ctx: &egui::Context,
    p: &egui::Painter,
    id: egui::Id,
    min_sample: f32,
    max_sample: f32,
) -> std::sync::Arc<egui::Galley> {
    let min_round = min_sample.round_ties_even() as i32;
    let max_round = max_sample.round_ties_even() as i32;
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let font_gen = theme::font_gen();
    let cache_id = id.with("spark-stat-gal");
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<CachedSparkStat>>(cache_id))
        && hit.min_round == min_round
        && hit.max_round == max_round
        && hit.ppp_bits == ppp_bits
        && hit.font_gen == font_gen
    {
        return std::sync::Arc::clone(&hit.galley);
    }
    let stat = format!("{min_sample:.0}–{max_sample:.0}");
    let galley = p.layout_no_wrap(stat, theme::font(9.5), Color32::PLACEHOLDER);
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            std::sync::Arc::new(CachedSparkStat {
                min_round,
                max_round,
                ppp_bits,
                font_gen,
                galley: std::sync::Arc::clone(&galley),
            }),
        );
    });
    galley
}

struct CachedSparkTip {
    idx: usize,
    fps_round: i32,
    ms_tenth: i32,
    n: usize,
    sample_secs_bits: u32,
    ppp_bits: u32,
    lang: &'static str,
    font_gen: u64,
    galley: std::sync::Arc<egui::Galley>,
}

fn cached_sparkline_tip_galley(
    ctx: &egui::Context,
    tp: &egui::Painter,
    id: egui::Id,
    idx: usize,
    n: usize,
    fps: f32,
    sample_secs: f32,
) -> std::sync::Arc<egui::Galley> {
    let fps_round = if fps >= 0.5 {
        fps.round_ties_even() as i32
    } else {
        0
    };
    let ms_tenth = if fps >= 0.5 {
        (1000.0 / fps * 10.0).round_ties_even() as i32
    } else {
        0
    };
    let sample_secs_bits = sample_secs.to_bits();
    let ppp_bits = ctx.pixels_per_point().to_bits();
    let lang = peerparty_rt::i18n::code();
    let font_gen = theme::font_gen();
    let cache_id = id.with("spark-tip-gal");
    if let Some(hit) = ctx.data(|d| d.get_temp::<std::sync::Arc<CachedSparkTip>>(cache_id))
        && hit.idx == idx
        && hit.fps_round == fps_round
        && hit.ms_tenth == ms_tenth
        && hit.n == n
        && hit.sample_secs_bits == sample_secs_bits
        && hit.ppp_bits == ppp_bits
        && hit.lang == lang
        && hit.font_gen == font_gen
    {
        return std::sync::Arc::clone(&hit.galley);
    }
    let step = sample_secs.max(0.05);
    let ago = if idx + 1 >= n {
        t!("shell.now").to_string()
    } else {
        format!("-{:.1}s", (n - 1 - idx) as f32 * step)
    };
    let label = if fps >= 0.5 {
        format!("{fps:.0} FPS · {:.1} ms · {ago}", 1000.0 / fps)
    } else {
        format!("0 FPS · {ago}")
    };
    let galley = tp.layout_no_wrap(label, theme::strong(10.5), Color32::PLACEHOLDER);
    ctx.data_mut(|d| {
        d.insert_temp(
            cache_id,
            std::sync::Arc::new(CachedSparkTip {
                idx,
                fps_round,
                ms_tenth,
                n,
                sample_secs_bits,
                ppp_bits,
                lang,
                font_gen,
                galley: std::sync::Arc::clone(&galley),
            }),
        );
    });
    galley
}

#[cfg(test)]
mod tests {
    use super::super::*;

    #[test]
    fn fit_idle_top_bar_pills_prioritize_room_and_gamepad_on_narrow_viewports() {
        // Measured widths: ver=64, pad=44, room=110, gap=6.
        // Wide desktop: all three fit (110 + 6 + 44 + 6 + 64 = 230).
        assert_eq!(
            fit_idle_top_bar_pills(260.0, 64.0, Some(44.0), Some(110.0), 6.0),
            (true, true, true)
        );
        // 1280×800 couch zoom in verbose locale: drop version first, keep gamepad + room (160).
        assert_eq!(
            fit_idle_top_bar_pills(190.0, 64.0, Some(44.0), Some(110.0), 6.0),
            (false, true, true)
        );
        // Very cramped: keep only the interactive room pill.
        assert_eq!(
            fit_idle_top_bar_pills(120.0, 64.0, Some(44.0), Some(110.0), 6.0),
            (false, false, true)
        );
        // No room, pads connected: keep gamepad + version when moderate, drop version when tight.
        assert_eq!(
            fit_idle_top_bar_pills(120.0, 64.0, Some(44.0), None, 6.0),
            (true, true, false)
        );
        assert_eq!(
            fit_idle_top_bar_pills(80.0, 64.0, Some(44.0), None, 6.0),
            (false, true, false)
        );
        // Ultra-cramped (< 44px): drop all right-side pills rather than overlapping tabs.
        assert_eq!(
            fit_idle_top_bar_pills(40.0, 64.0, Some(44.0), Some(110.0), 6.0),
            (false, false, false)
        );
    }

    #[test]
    fn fit_session_status_measures_galley_width_for_long_and_cjk_titles() {
        let ctx = egui::Context::default();
        let raw = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1280.0, 800.0))),
            ..Default::default()
        };
        let mut out = ctx.run_ui(raw, |ui| {
            // Wide budget keeps full short title.
            let full = fit_session_status(ui, "Short", 2, 60.0, 400.0).unwrap();
            assert_eq!(full, "Short · 2P · 60 FPS");
            let no_fps = fit_session_status(ui, "Short", 2, 0.0, 400.0).unwrap();
            assert_eq!(no_fps, "Short · 2P");

            // Long title is truncated to fit exact pixel budget with ellipsis.
            let long = "Super Long Split-Screen Adventure Edition";
            let budget = 220.0;
            let fitted = fit_session_status(ui, long, 4, 59.6, budget).unwrap();
            assert!(
                fitted.contains('…'),
                "expected ellipsis truncation, got {fitted}"
            );
            assert!(fitted.ends_with(" · 4P · 60 FPS"), "got {fitted}");
            assert!(status_pill_width(ui, &fitted, true) <= budget + 0.5);

            // CJK wide-glyph title also respects exact pixel budget.
            let cjk = "スーパーマルチプレイヤースプリットスクリーン大冒険";
            let cjk_fit = fit_session_status(ui, cjk, 2, 60.0, 210.0).unwrap();
            assert!(
                status_pill_width(ui, &cjk_fit, true) <= 210.5,
                "CJK pill overflowed: {cjk_fit}"
            );

            // Tight budget falls back cleanly to core "2P · 60 FPS", and ultra-tiny returns None.
            let core_w = status_pill_width(ui, "2P · 60 FPS", true);
            assert_eq!(
                fit_session_status(ui, long, 2, 60.0, core_w + 4.0).as_deref(),
                Some("2P · 60 FPS")
            );
            assert_eq!(fit_session_status(ui, long, 2, 60.0, core_w - 10.0), None);
        });
        out.textures_delta.clear();
    }

    #[test]
    fn sparkline_stat_and_tip_galley_caches_hit_and_invalidate() {
        let ctx = egui::Context::default();
        let id = egui::Id::unique("test-spark-gal");
        let mut s1 = None;
        let mut s2 = None;
        let mut s3 = None;
        let mut t1 = None;
        let mut t2 = None;
        let mut t3 = None;
        let mut t4 = None;
        ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            s1 = Some(super::cached_sparkline_stat_galley(
                ui.ctx(),
                p,
                id,
                55.2,
                60.1,
            ));
            s2 = Some(super::cached_sparkline_stat_galley(
                ui.ctx(),
                p,
                id,
                55.4,
                60.4,
            ));
            s3 = Some(super::cached_sparkline_stat_galley(
                ui.ctx(),
                p,
                id,
                54.0,
                60.0,
            ));
            t1 = Some(super::cached_sparkline_tip_galley(
                ui.ctx(),
                p,
                id,
                5,
                10,
                60.0,
                0.5,
            ));
            t2 = Some(super::cached_sparkline_tip_galley(
                ui.ctx(),
                p,
                id,
                5,
                10,
                60.01,
                0.5,
            ));
            t3 = Some(super::cached_sparkline_tip_galley(
                ui.ctx(),
                p,
                id,
                5,
                10,
                60.2,
                0.5,
            ));
            t4 = Some(super::cached_sparkline_tip_galley(
                ui.ctx(),
                p,
                id,
                4,
                10,
                60.2,
                0.5,
            ));
        })
        .textures_delta
        .clear();
        if let (Some(a), Some(b), Some(c)) = (s1.as_ref(), s2.as_ref(), s3.as_ref()) {
            assert!(std::sync::Arc::ptr_eq(a, b));
            assert!(!std::sync::Arc::ptr_eq(a, c));
        } else {
            panic!("expected cached sparkline stat galleys");
        }
        if let (Some(a), Some(b), Some(c), Some(d)) =
            (t1.as_ref(), t2.as_ref(), t3.as_ref(), t4.as_ref())
        {
            assert!(std::sync::Arc::ptr_eq(a, b));
            assert!(!std::sync::Arc::ptr_eq(b, c));
            assert!(!std::sync::Arc::ptr_eq(c, d));
        } else {
            panic!("expected cached sparkline tip galleys");
        }
    }
}

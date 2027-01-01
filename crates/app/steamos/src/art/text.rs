//! Procedural vector glyphs and SDF text rendering for SteamOS artwork.

use std::f32::consts::{PI, TAU};

use super::sdf::{Canvas, Rgb, arc_dist, blend_over, clamp_bbox, mix3, seg_dist, smoothstep};

#[derive(Clone, Copy)]
enum Prim {
    Seg(f32, f32, f32, f32),
    Arc(f32, f32, f32, f32, f32),
    Dot(f32, f32, f32),
}

pub(super) struct TextStyle {
    pub(super) cx: f32,
    pub(super) cy: f32,
    pub(super) height: f32,
    pub(super) stroke_ratio: f32,
    pub(super) tracking: f32,
    pub(super) shadow: bool,
}

fn glyph(ch: char) -> (f32, &'static [Prim]) {
    use Prim::*;
    const P: &[Prim] = &[
        Seg(0.08, 0.06, 0.08, 0.94),
        Seg(0.08, 0.06, 0.36, 0.06),
        Seg(0.08, 0.54, 0.36, 0.54),
        Arc(0.36, 0.30, 0.24, -PI * 0.5, PI * 0.5),
    ];
    const E: &[Prim] = &[
        Seg(0.08, 0.06, 0.08, 0.94),
        Seg(0.08, 0.06, 0.52, 0.06),
        Seg(0.08, 0.49, 0.44, 0.49),
        Seg(0.08, 0.94, 0.52, 0.94),
    ];
    const R: &[Prim] = &[
        Seg(0.08, 0.06, 0.08, 0.94),
        Seg(0.08, 0.06, 0.36, 0.06),
        Seg(0.08, 0.53, 0.36, 0.53),
        Arc(0.36, 0.295, 0.235, -PI * 0.5, PI * 0.5),
        Seg(0.35, 0.53, 0.59, 0.94),
    ];
    const A: &[Prim] = &[
        Seg(0.06, 0.94, 0.35, 0.06),
        Seg(0.35, 0.06, 0.64, 0.94),
        Seg(0.16, 0.66, 0.54, 0.66),
    ];
    const T: &[Prim] = &[Seg(0.04, 0.06, 0.58, 0.06), Seg(0.31, 0.06, 0.31, 0.94)];
    const Y: &[Prim] = &[
        Seg(0.06, 0.06, 0.33, 0.50),
        Seg(0.60, 0.06, 0.33, 0.50),
        Seg(0.33, 0.50, 0.33, 0.94),
    ];
    const C: &[Prim] = &[
        Arc(0.36, 0.36, 0.30, PI, 1.85 * PI),
        Arc(0.36, 0.64, 0.30, 0.15 * PI, PI),
        Seg(0.06, 0.36, 0.06, 0.64),
    ];
    const O: &[Prim] = &[
        Arc(0.36, 0.36, 0.30, PI, TAU),
        Arc(0.36, 0.64, 0.30, 0.0, PI),
        Seg(0.06, 0.36, 0.06, 0.64),
        Seg(0.66, 0.36, 0.66, 0.64),
    ];
    const S: &[Prim] = &[
        Arc(0.31, 0.28, 0.22, 0.5 * PI, 1.85 * PI),
        Arc(0.31, 0.72, 0.22, -0.5 * PI, 0.85 * PI),
    ];
    const L: &[Prim] = &[Seg(0.08, 0.06, 0.08, 0.94), Seg(0.08, 0.94, 0.49, 0.94)];
    const I: &[Prim] = &[Seg(0.13, 0.06, 0.13, 0.94)];
    const N: &[Prim] = &[
        Seg(0.08, 0.94, 0.08, 0.06),
        Seg(0.08, 0.06, 0.60, 0.94),
        Seg(0.60, 0.94, 0.60, 0.06),
    ];
    const HYPHEN: &[Prim] = &[Seg(0.08, 0.50, 0.32, 0.50)];
    const DOT: &[Prim] = &[Dot(0.17, 0.50, 0.06)];

    match ch {
        'P' => (0.64, P),
        'E' => (0.58, E),
        'R' => (0.66, R),
        'A' => (0.70, A),
        'T' => (0.62, T),
        'Y' => (0.66, Y),
        'C' => (0.64, C),
        'O' => (0.72, O),
        'S' => (0.62, S),
        'L' => (0.54, L),
        'I' => (0.26, I),
        'N' => (0.68, N),
        '-' => (0.40, HYPHEN),
        '·' => (0.34, DOT),
        _ => (0.34, &[]),
    }
}

fn glyph_dist(px: f32, py: f32, prims: &[Prim]) -> f32 {
    let mut best = f32::INFINITY;
    for &p in prims {
        let d = match p {
            Prim::Seg(ax, ay, bx, by) => seg_dist(px, py, ax, ay, bx, by),
            Prim::Arc(cx, cy, r, a0, a1) => arc_dist(px, py, cx, cy, r, a0, a1),
            Prim::Dot(cx, cy, r) => (px - cx).hypot(py - cy) - r,
        };
        if d < best {
            best = d;
        }
    }
    best
}

fn measure_text(text: &str, height: f32, tracking: f32) -> f32 {
    let mut total = 0.0f32;
    let count = text.chars().count();
    for (i, ch) in text.chars().enumerate() {
        total += glyph(ch).0 * height;
        if i + 1 < count {
            total += tracking;
        }
    }
    total
}

pub(super) fn draw_text(
    canvas: &mut Canvas<'_>,
    text: &str,
    style: TextStyle,
    color_fn: impl Fn(usize, f32, f32) -> Rgb,
) {
    let Canvas { buf, w, h } = canvas;
    let (w, h) = (*w, *h);
    let TextStyle {
        cx,
        cy,
        height,
        stroke_ratio,
        tracking,
        shadow,
    } = style;
    let total_w = measure_text(text, height, tracking);
    let x_start = cx - total_w * 0.5;
    let mut x_cursor = x_start;
    let y0_box = cy - height * 0.5;
    let stroke_r = height * stroke_ratio;
    let aa = 0.85;
    let sh_rad = (height * 0.085).max(2.2);
    let sh_dy = (height * 0.045).max(1.2);
    let pad = stroke_r + if shadow { sh_rad + 4.0 } else { 3.0 };

    for (ch_idx, ch) in text.chars().enumerate() {
        let (gw_norm, prims) = glyph(ch);
        let gw = gw_norm * height;
        if !prims.is_empty()
            && let Some((x_min, x_max, y_min, y_max)) = clamp_bbox(
                x_cursor - pad,
                x_cursor + gw + pad,
                y0_box - pad,
                y0_box + height + pad,
                w,
                h,
            )
        {
            for y in y_min..=y_max {
                let fy = y as f32;
                let ny = (fy - y0_box) / height;
                let sy = (fy - sh_dy - y0_box) / height;
                for x in x_min..=x_max {
                    let fx = x as f32;
                    let nx = (fx - x_cursor) / height;
                    if shadow {
                        let sd = glyph_dist(nx, sy, prims) * height - stroke_r;
                        if sd < sh_rad {
                            let sh_a = smoothstep(sh_rad, -1.0, sd) * 0.42;
                            blend_over(buf, w, x, y, [5.0, 7.0, 18.0], sh_a);
                        }
                    }
                    let d = glyph_dist(nx, ny, prims) * height - stroke_r;
                    if d < aa {
                        let cov = smoothstep(aa, -aa, d);
                        let t_x = ((fx - x_start) / total_w.max(1.0)).clamp(0.0, 1.0);
                        blend_over(buf, w, x, y, color_fn(ch_idx, t_x, ny), cov);
                    }
                }
            }
        }
        x_cursor += gw + tracking;
    }
}

pub(super) fn wordmark_color(ch_idx: usize, t_x: f32, ny: f32) -> Rgb {
    if ch_idx < 4 {
        mix3([248.0, 250.0, 255.0], [218.0, 228.0, 252.0], ny)
    } else {
        let u = ((t_x - 0.43) / 0.57).clamp(0.0, 1.0);
        let base = if u < 0.52 {
            mix3([96.0, 228.0, 255.0], [255.0, 112.0, 186.0], u / 0.52)
        } else {
            mix3(
                [255.0, 112.0, 186.0],
                [255.0, 216.0, 84.0],
                (u - 0.52) / 0.48,
            )
        };
        mix3([255.0, 255.0, 255.0], base, 0.68 + 0.24 * ny)
    }
}

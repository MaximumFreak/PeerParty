//! Shared SDF primitives, alpha blending, backdrop, split cards, emblem, and borders.

use std::f32::consts::TAU;

pub(super) type Rgb = [f32; 3];

pub(super) const CYAN: Rgb = [79.0, 224.0, 255.0];
pub(super) const MAGENTA: Rgb = [255.0, 92.0, 168.0];
pub(super) const GOLD: Rgb = [255.0, 210.0, 63.0];
pub(super) const VIOLET: Rgb = [154.0, 123.0, 255.0];

pub(super) struct Canvas<'a> {
    pub(super) buf: &'a mut [u8],
    pub(super) w: u32,
    pub(super) h: u32,
}

pub(super) struct EmblemStyle {
    pub(super) cx: f32,
    pub(super) cy: f32,
    pub(super) size: f32,
    pub(super) opacity: f32,
    pub(super) ring_boost: f32,
}

#[inline]
pub(super) fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
pub(super) fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
pub(super) fn mix3(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [mix(a[0], b[0], t), mix(a[1], b[1], t), mix(a[2], b[2], t)]
}

#[inline]
pub(super) fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let d2 = dx * dx + dy * dy;
    if d2 <= 1e-9 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / d2).clamp(0.0, 1.0);
    (px - (ax + t * dx)).hypot(py - (ay + t * dy))
}

#[inline]
pub(super) fn rrect_sdf(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
pub(super) fn arc_dist(px: f32, py: f32, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> f32 {
    let ang = (py - cy).atan2(px - cx);
    let diff = (ang - a0).rem_euclid(TAU);
    let mut span = (a1 - a0).rem_euclid(TAU);
    if span == 0.0 {
        span = TAU;
    }
    if diff <= span {
        return ((px - cx).hypot(py - cy) - r).abs();
    }
    let d0 = (px - (cx + r * a0.cos())).hypot(py - (cy + r * a0.sin()));
    let d1 = (px - (cx + r * a1.cos())).hypot(py - (cy + r * a1.sin()));
    d0.min(d1)
}

#[inline]
pub(super) fn clamp_bbox(
    x0: f32,
    x1: f32,
    y0: f32,
    y1: f32,
    w: u32,
    h: u32,
) -> Option<(u32, u32, u32, u32)> {
    let max_x = w.checked_sub(1)? as i32;
    let max_y = h.checked_sub(1)? as i32;
    let ix0 = (x0.floor() as i32).max(0);
    let ix1 = (x1.ceil() as i32).min(max_x);
    let iy0 = (y0.floor() as i32).max(0);
    let iy1 = (y1.ceil() as i32).min(max_y);
    if ix0 > ix1 || iy0 > iy1 {
        return None;
    }
    Some((ix0 as u32, ix1 as u32, iy0 as u32, iy1 as u32))
}

#[inline]
pub(super) fn blend_over(buf: &mut [u8], w: u32, x: u32, y: u32, col: Rgb, alpha: f32) {
    if alpha <= 0.001 {
        return;
    }
    let idx = ((y * w + x) * 4) as usize;
    let Some(px) = buf.get_mut(idx..idx + 4) else {
        return;
    };
    let [r, g, b, a] = px else {
        return;
    };
    let da = f32::from(*a) / 255.0;
    let sa = alpha.clamp(0.0, 1.0);
    let out_a = sa + da * (1.0 - sa);
    if out_a <= 1e-6 {
        return;
    }
    let inv = 1.0 / out_a;
    let d_weight = da * (1.0 - sa);
    *r = ((col[0] * sa + f32::from(*r) * d_weight) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    *g = ((col[1] * sa + f32::from(*g) * d_weight) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    *b = ((col[2] * sa + f32::from(*b) * d_weight) * inv)
        .round()
        .clamp(0.0, 255.0) as u8;
    *a = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
}

pub(super) fn draw_backdrop(buf: &mut [u8], w: u32, h: u32, focal_x: f32, focal_y: f32) {
    let wf = w as f32;
    let hf = h as f32;
    let min_dim = wf.min(hf);
    let inv_wf = 1.0 / wf;
    let inv_hf = 1.0 / hf;
    let c1 = (focal_x - min_dim * 0.24, focal_y - min_dim * 0.14);
    let c2 = (focal_x + min_dim * 0.26, focal_y - min_dim * 0.10);
    let c3 = (focal_x, focal_y + min_dim * 0.22);
    let r1 = min_dim * 0.72;
    let r2 = min_dim * 0.70;
    let r3 = min_dim * 0.60;
    let rf = min_dim * 0.95;
    let r1_sq = r1 * r1;
    let r2_sq = r2 * r2;
    let r3_sq = r3 * r3;
    let rf_sq = rf * rf;

    for y in 0..h {
        let fy = y as f32;
        let ny = fy * inv_hf;
        let dy_line = (fy - focal_y).abs();
        let vy = (ny - 0.5) * 2.0;
        let vy2 = vy * vy;
        for x in 0..w {
            let fx = x as f32;
            let nx = fx * inv_wf;
            let diag = nx * 0.55 + ny * 0.45;
            let mut col = [
                mix(11.0, 29.0, diag),
                mix(16.0, 20.0, diag),
                mix(38.0, 62.0, diag),
            ];

            let dx1 = fx - c1.0;
            let dy1 = fy - c1.1;
            let d1_sq = dx1 * dx1 + dy1 * dy1;
            if d1_sq < r1_sq {
                let d1 = d1_sq.sqrt() / r1;
                let k = (1.0 - d1).powf(2.4) * 0.42;
                col = mix3(col, [60.0, 215.0, 255.0], k);
            }
            let dx2 = fx - c2.0;
            let dy2 = fy - c2.1;
            let d2_sq = dx2 * dx2 + dy2 * dy2;
            if d2_sq < r2_sq {
                let d2 = d2_sq.sqrt() / r2;
                let k = (1.0 - d2).powf(2.4) * 0.38;
                col = mix3(col, [255.0, 78.0, 162.0], k);
            }
            let dx3 = fx - c3.0;
            let dy3 = fy - c3.1;
            let d3_sq = dx3 * dx3 + dy3 * dy3;
            if d3_sq < r3_sq {
                let d3 = d3_sq.sqrt() / r3;
                let k = (1.0 - d3).powf(2.6) * 0.24;
                col = mix3(col, [255.0, 204.0, 64.0], k);
            }

            let dx_f = fx - focal_x;
            let dy_f = fy - focal_y;
            let df_sq = dx_f * dx_f + dy_f * dy_f;
            let dx_line = dx_f.abs();
            let in_rf = df_sq < rf_sq;
            let on_line = dx_line < 1.5 || dy_line < 1.5;
            if in_rf || on_line {
                let dist_f = df_sq.sqrt();
                if in_rf {
                    let df = dist_f / rf;
                    let ang = dy_f.atan2(dx_f);
                    let ray = (0.5 + 0.5 * (ang * 6.0 - 0.5).cos()).powi(3);
                    let rk = (1.0 - df).powi(2) * ray * 0.08;
                    col = mix3(col, [190.0, 215.0, 255.0], rk);
                }
                if on_line {
                    let fade = smoothstep(min_dim * 0.90, min_dim * 0.20, dist_f);
                    let line_a = smoothstep(1.5, 0.0, dx_line).max(smoothstep(1.5, 0.0, dy_line))
                        * 0.06
                        * fade;
                    col = mix3(col, [210.0, 225.0, 255.0], line_a);
                }
            }

            let vx = (nx - 0.5) * 2.0;
            let vig = (1.0 - (vx * vx + vy2) * 0.22).clamp(0.58, 1.0);
            let idx = ((y * w + x) * 4) as usize;
            if let Some([r, g, b, a]) = buf.get_mut(idx..idx + 4) {
                *r = (col[0] * vig).round().clamp(0.0, 255.0) as u8;
                *g = (col[1] * vig).round().clamp(0.0, 255.0) as u8;
                *b = (col[2] * vig).round().clamp(0.0, 255.0) as u8;
                *a = 255;
            }
        }
    }
}

/// Subtle translucent 2x2 split-screen panes behind the emblem, tinted in player colors.
pub(super) fn draw_split_cards(buf: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, scale: f32) {
    let gap = scale * 0.055;
    let pw = scale * 0.44;
    let ph = scale * 0.30;
    let rad = scale * 0.055;
    let panes = [
        (cx - gap * 0.5 - pw * 0.5, cy - gap * 0.5 - ph * 0.5, CYAN),
        (
            cx + gap * 0.5 + pw * 0.5,
            cy - gap * 0.5 - ph * 0.5,
            MAGENTA,
        ),
        (cx - gap * 0.5 - pw * 0.5, cy + gap * 0.5 + ph * 0.5, GOLD),
        (cx + gap * 0.5 + pw * 0.5, cy + gap * 0.5 + ph * 0.5, VIOLET),
    ];
    for (pcx, pcy, col) in panes {
        let Some((x_min, x_max, y_min, y_max)) = clamp_bbox(
            pcx - pw * 0.5 - 6.0,
            pcx + pw * 0.5 + 6.0,
            pcy - ph * 0.5 - 6.0,
            pcy + ph * 0.5 + 6.0,
            w,
            h,
        ) else {
            continue;
        };
        for y in y_min..=y_max {
            for x in x_min..=x_max {
                let d = rrect_sdf(x as f32, y as f32, pcx, pcy, pw * 0.5, ph * 0.5, rad);
                if d < 1.5 {
                    let fill_a = smoothstep(1.0, -0.5, d) * 0.22;
                    blend_over(buf, w, x, y, [10.0, 14.0, 30.0], fill_a);
                    let rim = smoothstep(1.8, 0.0, d.abs()) * 0.34;
                    blend_over(buf, w, x, y, col, rim);
                }
            }
        }
    }
}

/// Renders the PeerParty 3-node constellation, orbital rings, halos, and party sparks.
pub(super) fn draw_emblem(canvas: &mut Canvas<'_>, style: EmblemStyle) {
    let Canvas { buf, w, h } = canvas;
    let (w, h) = (*w, *h);
    let EmblemStyle {
        cx,
        cy,
        size,
        opacity,
        ring_boost,
    } = style;
    let r_outer = size * 0.58;
    let r_inner = size * 0.45;

    if let Some((x_min, x_max, y_min, y_max)) = clamp_bbox(
        cx - r_outer - 12.0,
        cx + r_outer + 12.0,
        cy - r_outer - 12.0,
        cy + r_outer + 12.0,
        w,
        h,
    ) {
        for y in y_min..=y_max {
            for x in x_min..=x_max {
                let dist = (x as f32 - cx).hypot(y as f32 - cy);
                let d1 = (dist - r_outer).abs();
                if d1 < 2.2 {
                    let a = smoothstep(2.2, 0.0, d1) * 0.17 * opacity * ring_boost;
                    blend_over(buf, w, x, y, [175.0, 205.0, 255.0], a);
                }
                let d2 = (dist - r_inner).abs();
                if d2 < 2.0 {
                    let a = smoothstep(2.0, 0.0, d2) * 0.13 * opacity * ring_boost;
                    blend_over(buf, w, x, y, [125.0, 215.0, 255.0], a);
                }
            }
        }
    }

    let s = size / 64.0;
    let ox = cx - size * 0.5;
    let oy = cy - size * 0.5;
    let nodes = [
        (ox + 17.5 * s, oy + 23.0 * s, CYAN),
        (ox + 46.5 * s, oy + 23.0 * s, MAGENTA),
        (ox + 32.0 * s, oy + 48.0 * s, GOLD),
    ];
    let node_r = 7.0 * s;
    let gap_r = 9.4 * s;
    let link_w = 1.65 * s;

    for (nx, ny, col) in nodes {
        let hr = node_r * 3.4;
        let Some((x0, x1, y0, y1)) = clamp_bbox(nx - hr, nx + hr, ny - hr, ny + hr, w, h) else {
            continue;
        };
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = (x as f32 - nx).hypot(y as f32 - ny) / hr;
                if d < 1.0 {
                    let a = (1.0 - d).powf(2.6) * 0.42 * opacity;
                    blend_over(buf, w, x, y, col, a);
                }
            }
        }
    }

    if let Some((lx0, lx1, ly0, ly1)) = clamp_bbox(
        cx - size * 0.55,
        cx + size * 0.55,
        cy - size * 0.55,
        cy + size * 0.55,
        w,
        h,
    ) {
        for y in ly0..=ly1 {
            let fy = y as f32;
            for x in lx0..=lx1 {
                let fx = x as f32;
                let mut gap_cov = 1.0f32;
                for (nx, ny, _) in nodes {
                    let nd = (fx - nx).hypot(fy - ny);
                    if nd < gap_r + 1.5 {
                        gap_cov = gap_cov.min(smoothstep(gap_r - 0.8, gap_r + 0.8, nd));
                    }
                }
                if gap_cov <= 0.001 {
                    continue;
                }
                let d = seg_dist(fx, fy, nodes[0].0, nodes[0].1, nodes[1].0, nodes[1].1)
                    .min(seg_dist(
                        fx, fy, nodes[1].0, nodes[1].1, nodes[2].0, nodes[2].1,
                    ))
                    .min(seg_dist(
                        fx, fy, nodes[2].0, nodes[2].1, nodes[0].0, nodes[0].1,
                    ))
                    - link_w;
                if d < 1.2 {
                    let cov = smoothstep(1.2, -0.6, d) * gap_cov * opacity;
                    blend_over(buf, w, x, y, [224.0, 234.0, 255.0], cov);
                }
            }
        }
    }

    for (nx, ny, col) in nodes {
        let rr = node_r + 2.0;
        let Some((x0, x1, y0, y1)) = clamp_bbox(nx - rr, nx + rr, ny - rr, ny + rr, w, h) else {
            continue;
        };
        for y in y0..=y1 {
            let fy = y as f32;
            for x in x0..=x1 {
                let fx = x as f32;
                let d = (fx - nx).hypot(fy - ny) - node_r;
                if d < 1.2 {
                    let cov = smoothstep(1.2, -0.6, d) * opacity;
                    let hd = (fx - (nx - node_r * 0.25)).hypot(fy - (ny - node_r * 0.25))
                        / (node_r * 1.15);
                    let hi = (1.0 - hd).clamp(0.0, 1.0).powf(1.6) * 0.48;
                    let c = mix3(col, [255.0, 255.0, 255.0], hi);
                    blend_over(buf, w, x, y, c, cov);
                }
            }
        }
    }

    let confetti = [
        (ox + 8.0 * s, oy + 49.5 * s, 2.4 * s, MAGENTA),
        (ox + 56.0 * s, oy + 50.5 * s, 2.4 * s, CYAN),
        (ox + 53.0 * s, oy + 8.5 * s, 2.0 * s, GOLD),
        (ox + 11.0 * s, oy + 10.0 * s, 1.8 * s, VIOLET),
        (ox + 32.0 * s, oy + 7.5 * s, 1.7 * s, CYAN),
        (ox + 2.5 * s, oy + 31.0 * s, 1.4 * s, GOLD),
        (ox + 61.5 * s, oy + 30.0 * s, 1.4 * s, VIOLET),
    ];
    for (fx0, fy0, fr, col) in confetti {
        let rr = fr + 2.0;
        let Some((x0, x1, y0, y1)) = clamp_bbox(fx0 - rr, fx0 + rr, fy0 - rr, fy0 + rr, w, h)
        else {
            continue;
        };
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = (x as f32 - fx0).hypot(y as f32 - fy0) - fr;
                if d < 1.2 {
                    let cov = smoothstep(1.2, -0.6, d) * opacity;
                    blend_over(buf, w, x, y, col, cov);
                }
            }
        }
    }
}

pub(super) fn draw_accent_bar(
    buf: &mut [u8],
    w: u32,
    h: u32,
    cx: f32,
    cy: f32,
    half_w: f32,
    half_h: f32,
) {
    let Some((x0, x1, y0, y1)) = clamp_bbox(
        cx - half_w - 2.0,
        cx + half_w + 2.0,
        cy - half_h - 2.0,
        cy + half_h + 2.0,
        w,
        h,
    ) else {
        return;
    };
    for y in y0..=y1 {
        for x in x0..=x1 {
            let d = rrect_sdf(x as f32, y as f32, cx, cy, half_w, half_h, half_h);
            if d < 1.2 {
                let cov = smoothstep(1.2, -0.6, d);
                let t = ((x as f32 - (cx - half_w)) / (2.0 * half_w)).clamp(0.0, 1.0);
                let col = if t < 0.5 {
                    mix3(CYAN, MAGENTA, t * 2.0)
                } else {
                    mix3(MAGENTA, GOLD, (t - 0.5) * 2.0)
                };
                blend_over(buf, w, x, y, col, cov * 0.92);
            }
        }
    }
}

pub(super) fn draw_border(buf: &mut [u8], w: u32, h: u32) {
    let margin = 16.0f32;
    let corner_r = 14.0f32;
    let wf = w as f32;
    let hf = h as f32;
    let Some((min_x, max_x, min_y, max_y)) = clamp_bbox(
        margin - 2.0,
        wf - margin + 2.0,
        margin - 2.0,
        hf - margin + 2.0,
        w,
        h,
    ) else {
        return;
    };
    let inset = margin + corner_r + 2.0;
    let inner_x0 = inset as u32;
    let inner_x1 = (wf - inset).max(0.0) as u32;
    let inner_y0 = inset as u32;
    let inner_y1 = (hf - inset).max(0.0) as u32;

    for y in min_y..=max_y {
        let in_y_band = y > inner_y0 && y < inner_y1;
        for x in min_x..=max_x {
            if in_y_band && x > inner_x0 && x < inner_x1 {
                continue;
            }
            let d = rrect_sdf(
                x as f32,
                y as f32,
                wf * 0.5,
                hf * 0.5,
                wf * 0.5 - margin,
                hf * 0.5 - margin,
                corner_r,
            );
            if d.abs() < 1.5 {
                let a = smoothstep(1.5, 0.0, d.abs()) * 0.14;
                blend_over(buf, w, x, y, [200.0, 220.0, 255.0], a);
            }
        }
    }
}

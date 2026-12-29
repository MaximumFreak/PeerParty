//! Procedural SteamOS / Steam Gaming Mode artwork for PeerParty:
//!
//! - Vertical Library poster (`grid-capsule.png`, 600x900)
//! - Wide Home recent-play tile (`grid-wide.png`, 920x430)
//! - Widescreen detail-page hero banner (`grid-hero.png`, 1920x620)
//! - Transparent detail-page logo (`grid-logo.png`, 800x240)
//!
//! Everything is rendered analytically via signed-distance fields (no committed
//! binary PNGs and no dependency on installed system fonts).

use std::f32::consts::{PI, TAU};

/// Dimensions `(width, height)` of the vertical Library poster (`grid-capsule.png`).
pub const CAPSULE_SIZE: (u32, u32) = (600, 900);
/// Dimensions `(width, height)` of the wide Home recent-play tile (`grid-wide.png`).
pub const WIDE_SIZE: (u32, u32) = (920, 430);
/// Dimensions `(width, height)` of the widescreen hero banner (`grid-hero.png`).
pub const HERO_SIZE: (u32, u32) = (1920, 620);
/// Dimensions `(width, height)` of the transparent logo image (`grid-logo.png`).
pub const LOGO_SIZE: (u32, u32) = (800, 240);

type Rgb = [f32; 3];

const CYAN: Rgb = [79.0, 224.0, 255.0];
const MAGENTA: Rgb = [255.0, 92.0, 168.0];
const GOLD: Rgb = [255.0, 210.0, 63.0];
const VIOLET: Rgb = [154.0, 123.0, 255.0];

#[inline]
fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

#[inline]
fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[inline]
fn mix3(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [mix(a[0], b[0], t), mix(a[1], b[1], t), mix(a[2], b[2], t)]
}

#[inline]
fn seg_dist(px: f32, py: f32, ax: f32, ay: f32, bx: f32, by: f32) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let d2 = dx * dx + dy * dy;
    if d2 <= 1e-9 {
        return (px - ax).hypot(py - ay);
    }
    let t = (((px - ax) * dx + (py - ay) * dy) / d2).clamp(0.0, 1.0);
    (px - (ax + t * dx)).hypot(py - (ay + t * dy))
}

#[inline]
fn rrect_sdf(px: f32, py: f32, cx: f32, cy: f32, hw: f32, hh: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - (hw - r);
    let qy = (py - cy).abs() - (hh - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

#[inline]
fn arc_dist(px: f32, py: f32, cx: f32, cy: f32, r: f32, a0: f32, a1: f32) -> f32 {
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
fn clamp_bbox(x0: f32, x1: f32, y0: f32, y1: f32, w: u32, h: u32) -> Option<(u32, u32, u32, u32)> {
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
fn blend_over(buf: &mut [u8], w: u32, x: u32, y: u32, col: Rgb, alpha: f32) {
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

#[derive(Clone, Copy)]
enum Prim {
    Seg(f32, f32, f32, f32),
    Arc(f32, f32, f32, f32, f32),
    Dot(f32, f32, f32),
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

struct Canvas<'a> {
    buf: &'a mut [u8],
    w: u32,
    h: u32,
}

struct TextStyle {
    cx: f32,
    cy: f32,
    height: f32,
    stroke_ratio: f32,
    tracking: f32,
    shadow: bool,
}

struct EmblemStyle {
    cx: f32,
    cy: f32,
    size: f32,
    opacity: f32,
    ring_boost: f32,
}

fn draw_text(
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

fn draw_backdrop(buf: &mut [u8], w: u32, h: u32, focal_x: f32, focal_y: f32) {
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

            let d1 = (fx - c1.0).hypot(fy - c1.1) / r1;
            if d1 < 1.0 {
                let k = (1.0 - d1).powf(2.4) * 0.42;
                col = mix3(col, [60.0, 215.0, 255.0], k);
            }
            let d2 = (fx - c2.0).hypot(fy - c2.1) / r2;
            if d2 < 1.0 {
                let k = (1.0 - d2).powf(2.4) * 0.38;
                col = mix3(col, [255.0, 78.0, 162.0], k);
            }
            let d3 = (fx - c3.0).hypot(fy - c3.1) / r3;
            if d3 < 1.0 {
                let k = (1.0 - d3).powf(2.6) * 0.24;
                col = mix3(col, [255.0, 204.0, 64.0], k);
            }

            let dist_f = (fx - focal_x).hypot(fy - focal_y);
            let df = dist_f / rf;
            if df < 1.0 {
                let ang = (fy - focal_y).atan2(fx - focal_x);
                let ray = (0.5 + 0.5 * (ang * 6.0 - 0.5).cos()).powi(3);
                let rk = (1.0 - df).powi(2) * ray * 0.08;
                col = mix3(col, [190.0, 215.0, 255.0], rk);
            }

            let dx_line = (fx - focal_x).abs();
            if dx_line < 1.5 || dy_line < 1.5 {
                let fade = smoothstep(min_dim * 0.90, min_dim * 0.20, dist_f);
                let line_a =
                    smoothstep(1.5, 0.0, dx_line).max(smoothstep(1.5, 0.0, dy_line)) * 0.06 * fade;
                col = mix3(col, [210.0, 225.0, 255.0], line_a);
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
fn draw_split_cards(buf: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, scale: f32) {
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
fn draw_emblem(canvas: &mut Canvas<'_>, style: EmblemStyle) {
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

fn draw_accent_bar(buf: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, half_w: f32, half_h: f32) {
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

fn draw_border(buf: &mut [u8], w: u32, h: u32) {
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

fn wordmark_color(ch_idx: usize, t_x: f32, ny: f32) -> Rgb {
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

/// Renders the vertical SteamOS Library poster (600x900 RGBA).
pub fn render_capsule() -> Vec<u8> {
    let (w, h) = CAPSULE_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    draw_backdrop(&mut buf, w, h, w as f32 * 0.5, h as f32 * 0.37);
    draw_split_cards(&mut buf, w, h, w as f32 * 0.5, h as f32 * 0.37, 470.0);
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: w as f32 * 0.5,
            cy: h as f32 * 0.37,
            size: 300.0,
            opacity: 1.0,
            ring_boost: 1.0,
        },
    );
    draw_text(
        &mut canvas,
        "PEERPARTY",
        TextStyle {
            cx: w as f32 * 0.5,
            cy: 678.0,
            height: 68.0,
            stroke_ratio: 0.095,
            tracking: 7.0,
            shadow: true,
        },
        wordmark_color,
    );
    draw_accent_bar(canvas.buf, w, h, w as f32 * 0.5, 738.0, 130.0, 2.5);
    draw_text(
        &mut canvas,
        "CO-OP · SPLIT SCREEN · LAN",
        TextStyle {
            cx: w as f32 * 0.5,
            cy: 782.0,
            height: 20.0,
            stroke_ratio: 0.085,
            tracking: 5.5,
            shadow: false,
        },
        |_, _, _| [184.0, 198.0, 232.0],
    );
    draw_border(&mut buf, w, h);
    buf
}

/// Renders the wide SteamOS Home recent-play capsule (920x430 RGBA).
pub fn render_wide() -> Vec<u8> {
    let (w, h) = WIDE_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    draw_backdrop(&mut buf, w, h, 240.0, h as f32 * 0.5);
    draw_split_cards(&mut buf, w, h, 240.0, h as f32 * 0.5, 310.0);
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: 240.0,
            cy: h as f32 * 0.5,
            size: 225.0,
            opacity: 1.0,
            ring_boost: 1.0,
        },
    );
    draw_text(
        &mut canvas,
        "PEERPARTY",
        TextStyle {
            cx: 625.0,
            cy: 182.0,
            height: 64.0,
            stroke_ratio: 0.095,
            tracking: 6.5,
            shadow: true,
        },
        wordmark_color,
    );
    draw_accent_bar(canvas.buf, w, h, 625.0, 238.0, 140.0, 2.5);
    draw_text(
        &mut canvas,
        "CO-OP · SPLIT SCREEN · LAN",
        TextStyle {
            cx: 625.0,
            cy: 278.0,
            height: 19.0,
            stroke_ratio: 0.085,
            tracking: 5.0,
            shadow: false,
        },
        |_, _, _| [184.0, 198.0, 232.0],
    );
    draw_border(&mut buf, w, h);
    buf
}

/// Renders the widescreen SteamOS detail-page hero banner (1920x620 RGBA).
pub fn render_hero() -> Vec<u8> {
    let (w, h) = HERO_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    draw_backdrop(&mut buf, w, h, w as f32 * 0.72, h as f32 * 0.48);
    draw_split_cards(&mut buf, w, h, w as f32 * 0.72, h as f32 * 0.48, 520.0);
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: w as f32 * 0.72,
            cy: h as f32 * 0.48,
            size: 340.0,
            opacity: 0.42,
            ring_boost: 1.0,
        },
    );
    buf
}

/// Renders the transparent SteamOS detail-page logo (800x240 RGBA).
pub fn render_logo() -> Vec<u8> {
    let (w, h) = LOGO_SIZE;
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let mut canvas = Canvas {
        buf: &mut buf,
        w,
        h,
    };
    draw_emblem(
        &mut canvas,
        EmblemStyle {
            cx: 128.0,
            cy: h as f32 * 0.5,
            size: 168.0,
            opacity: 1.0,
            ring_boost: 1.45,
        },
    );
    draw_text(
        &mut canvas,
        "PEERPARTY",
        TextStyle {
            cx: 495.0,
            cy: 102.0,
            height: 68.0,
            stroke_ratio: 0.095,
            tracking: 6.5,
            shadow: true,
        },
        wordmark_color,
    );
    draw_accent_bar(canvas.buf, w, h, 495.0, 156.0, 130.0, 2.5);
    draw_text(
        &mut canvas,
        "CO-OP · SPLIT SCREEN · LAN",
        TextStyle {
            cx: 495.0,
            cy: 192.0,
            height: 18.0,
            stroke_ratio: 0.085,
            tracking: 4.5,
            shadow: true,
        },
        |_, _, _| [218.0, 228.0, 250.0],
    );
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bright_pixel_count(rgba: &[u8], w: u32, x0: u32, x1: u32, y0: u32, y1: u32) -> usize {
        let mut count = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                let luma = u16::from(rgba[i]) + u16::from(rgba[i + 1]) + u16::from(rgba[i + 2]);
                if rgba[i + 3] > 200 && luma > 480 {
                    count += 1;
                }
            }
        }
        count
    }

    #[test]
    fn renders_all_steamos_grid_assets_with_expected_layout() {
        let capsule = render_capsule();
        assert_eq!(
            capsule.len(),
            (CAPSULE_SIZE.0 * CAPSULE_SIZE.1 * 4) as usize
        );
        assert_eq!(capsule[3], 255, "capsule corners are opaque");
        assert!(
            bright_pixel_count(&capsule, CAPSULE_SIZE.0, 60, 540, 635, 725) > 2_000,
            "capsule renders bright PEERPARTY wordmark in lower third"
        );
        assert!(
            bright_pixel_count(&capsule, CAPSULE_SIZE.0, 80, 520, 760, 805) > 300,
            "capsule renders subtitle below accent bar"
        );

        let wide = render_wide();
        assert_eq!(wide.len(), (WIDE_SIZE.0 * WIDE_SIZE.1 * 4) as usize);
        assert_eq!(wide[3], 255, "wide capsule is opaque");
        assert!(
            bright_pixel_count(&wide, WIDE_SIZE.0, 380, 870, 140, 225) > 2_000,
            "wide capsule renders bright PEERPARTY wordmark on right"
        );

        let hero = render_hero();
        assert_eq!(hero.len(), (HERO_SIZE.0 * HERO_SIZE.1 * 4) as usize);
        assert_eq!(hero[3], 255, "hero banner is opaque");

        let logo = render_logo();
        assert_eq!(logo.len(), (LOGO_SIZE.0 * LOGO_SIZE.1 * 4) as usize);
        assert_eq!(logo[3], 0, "logo corners stay transparent");
        assert!(
            bright_pixel_count(&logo, LOGO_SIZE.0, 240, 760, 60, 145) > 2_000,
            "logo renders bright PEERPARTY wordmark on transparent backdrop"
        );
    }
}

//! Light, drawn as plain coloured meshes so it costs the same in the window (GPU) and
//! in the overlay's software canvas: a bloom around a shape (two Gaussians, a tight one
//! and a wide one, like a lens), radial lights, a spotlight that follows the pointer
//! inside a rounded card, the rim of a card catching that light, exact linear gradients
//! on rounded rectangles, and an electric arc for the moment a game starts.
//!
//! Nothing here animates by itself: a caller that wants motion passes the time, and
//! only for as long as the motion lasts. With effects off (`theme::effects`) the lights
//! draw nothing and the gradients stay, so the interface still reads the same.

use egui::{Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, Vec2, pos2, vec2};

use super::theme;

/// Points around a rounded rectangle, clockwise from the top edge's left end: `per`
/// steps per corner and `side` extra points along each straight edge (lights need them
/// there; a gradient across an edge with only its two ends would be linear).
pub fn outline(rect: Rect, r: f32, per: usize, side: [usize; 2]) -> Vec<Pos2> {
    let r = r.min(rect.width() / 2.0).min(rect.height() / 2.0).max(0.0);
    let corners = [
        (pos2(rect.right() - r, rect.top() + r), -90.0f32),
        (pos2(rect.right() - r, rect.bottom() - r), 0.0f32),
        (pos2(rect.left() + r, rect.bottom() - r), 90.0f32),
        (pos2(rect.left() + r, rect.top() + r), 180.0f32),
    ];
    let arc_pt = |c: Pos2, start: f32, idx: usize| {
        let a = (start + 90.0 * idx as f32 / per as f32).to_radians();
        c + vec2(a.cos(), a.sin()) * r
    };
    let mut out = Vec::with_capacity(4 * (per + 1) + 2 * (side[0] + side[1]));
    let mut prev_corner = corners[3];
    for (i, &(center, start)) in corners.iter().enumerate() {
        // The straight edge leading into this corner (from the previous corner's end).
        let (prev_center, prev_start) = prev_corner;
        let prev = arc_pt(prev_center, prev_start, per);
        let first = arc_pt(center, start, 0);
        let n = if i % 2 == 0 { side[0] } else { side[1] };
        for k in 1..=n {
            out.push(prev + (first - prev) * (k as f32 / (n + 1) as f32));
        }
        for idx in 0..=per {
            out.push(arc_pt(center, start, idx));
        }
        prev_corner = (center, start);
    }
    out
}

/// Edge subdivisions for lights across `rect`: about one point per `step` points.
fn sides(rect: Rect, step: f32) -> [usize; 2] {
    [
        ((rect.width() / step) as usize).min(40),
        ((rect.height() / step) as usize).min(40),
    ]
}

static ROUNDED_RING_ARC: std::sync::LazyLock<[[(f32, f32); 9]; 4]> =
    std::sync::LazyLock::new(|| {
        let starts = [-90.0f32, 0.0, 90.0, 180.0];
        std::array::from_fn(|ci| {
            let start = starts.get(ci).copied().unwrap_or(0.0);
            std::array::from_fn(|idx| {
                let a = (start + 90.0 * idx as f32 / 8.0).to_radians();
                (a.cos(), a.sin())
            })
        })
    });

const LIGHT_SEGS: usize = 48;
const LIGHT_TS: [f32; 5] = [0.18, 0.36, 0.55, 0.75, 1.0];

static LIGHT_UNIT: std::sync::LazyLock<[(f32, f32); LIGHT_SEGS]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|s| {
        let a = std::f32::consts::TAU * s as f32 / LIGHT_SEGS as f32;
        (a.cos(), a.sin())
    })
});

static LIGHT_FALLOFF: std::sync::LazyLock<[f32; 5]> = std::sync::LazyLock::new(|| {
    let end = (-4.0f32).exp();
    std::array::from_fn(|i| {
        let t = LIGHT_TS.get(i).copied().unwrap_or(1.0);
        (((-4.0 * t * t).exp() - end) / (1.0 - end)).max(0.0)
    })
});

fn gauss(d: f32, sigma: f32) -> f32 {
    (-(d * d) / (2.0 * sigma * sigma)).exp()
}

/// A bloom around a rounded rectangle, `reach` points out: a tight Gaussian for the
/// glow hugging the edge and a wide one for the haze, gone by `reach`.
pub fn glow(p: &Painter, rect: Rect, r: f32, color: Color32, reach: f32) {
    p.add(glow_shape(rect, r, color, reach));
}

fn push_rounded_ring(mesh: &mut Mesh, rect: Rect, r: f32, color: Color32) {
    let r = r.min(rect.width() / 2.0).min(rect.height() / 2.0).max(0.0);
    let corners = [
        pos2(rect.right() - r, rect.top() + r),
        pos2(rect.right() - r, rect.bottom() - r),
        pos2(rect.left() + r, rect.bottom() - r),
        pos2(rect.left() + r, rect.top() + r),
    ];
    for (center, arc) in corners.iter().zip(ROUNDED_RING_ARC.iter()) {
        for &(ca, sa) in arc {
            mesh.colored_vertex(*center + vec2(ca, sa) * r, color);
        }
    }
}

const GLOW_RINGS: usize = 7;

static GLOW_FRACS: std::sync::LazyLock<[f32; GLOW_RINGS + 1]> =
    std::sync::LazyLock::new(|| std::array::from_fn(|i| (i as f32 / GLOW_RINGS as f32).powf(1.6)));

static GLOW_FALLOFF: std::sync::LazyLock<[f32; GLOW_RINGS + 1]> = std::sync::LazyLock::new(|| {
    let base = 1.0 / 2.5;
    std::array::from_fn(|i| {
        if i == GLOW_RINGS {
            0.0
        } else {
            let f = GLOW_FRACS.get(i).copied().unwrap_or(1.0);
            0.62 * gauss(f, 0.35 * base) + 0.38 * gauss(f, 1.2 * base)
        }
    })
});

/// Builds the [`Shape`] for [`glow`].
pub fn glow_shape(rect: Rect, r: f32, color: Color32, reach: f32) -> Shape {
    if !theme::effects() || reach <= 0.5 || color.a() == 0 {
        return Shape::Noop;
    }
    const RING_LEN: u32 = 36;
    let mut mesh = Mesh::default();
    mesh.vertices.reserve((GLOW_RINGS + 1) * RING_LEN as usize);
    mesh.indices.reserve(GLOW_RINGS * RING_LEN as usize * 6);
    for (i, (&frac, &a)) in GLOW_FRACS.iter().zip(GLOW_FALLOFF.iter()).enumerate() {
        let d = reach * frac;
        let cur_base = (i as u32) * RING_LEN;
        push_rounded_ring(&mut mesh, rect.expand(d), r + d, color.gamma_multiply(a));
        if i > 0 {
            let prev_base = cur_base - RING_LEN;
            for k in 0..RING_LEN {
                let j = (k + 1) % RING_LEN;
                mesh.add_triangle(prev_base + k, prev_base + j, cur_base + k);
                mesh.add_triangle(prev_base + j, cur_base + j, cur_base + k);
            }
        }
    }
    Shape::mesh(mesh)
}

/// A soft round (or oval) light: brightest at `center`, gone at `radius`.
pub fn light(p: &Painter, center: Pos2, radius: Vec2, color: Color32) {
    p.add(light_shape(center, radius, color));
}

/// Builds the [`Shape`] for [`light`].
pub fn light_shape(center: Pos2, radius: Vec2, color: Color32) -> Shape {
    if !theme::effects() || color.a() == 0 {
        return Shape::Noop;
    }
    let segs = LIGHT_SEGS as u32;
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(1 + LIGHT_TS.len() * LIGHT_SEGS);
    mesh.indices
        .reserve(LIGHT_SEGS * 3 + (LIGHT_TS.len() - 1) * LIGHT_SEGS * 6);
    mesh.colored_vertex(center, color);
    for (ri, (&t, &falloff)) in LIGHT_TS.iter().zip(LIGHT_FALLOFF.iter()).enumerate() {
        let c = color.gamma_multiply(falloff);
        for &(ca, sa) in LIGHT_UNIT.iter() {
            mesh.colored_vertex(center + vec2(ca * radius.x, sa * radius.y) * t, c);
        }
        let ring = 1 + (ri as u32) * segs;
        for s in 0..segs {
            let (a, b) = (ring + s, ring + (s + 1) % segs);
            if ri == 0 {
                mesh.add_triangle(0, a, b);
            } else {
                let (pa, pb) = (a - segs, b - segs);
                mesh.add_triangle(pa, pb, a);
                mesh.add_triangle(pb, b, a);
            }
        }
    }
    Shape::mesh(mesh)
}

/// Light from `at` inside a rounded card, kept to the card's shape: brightest at `at`,
/// gone `reach` points away.
pub fn spotlight(p: &Painter, rect: Rect, r: f32, at: Pos2, reach: f32, color: Color32) {
    p.add(spotlight_shape(rect, r, at, reach, color));
}

/// Builds the [`Shape`] for [`spotlight`].
pub fn spotlight_shape(rect: Rect, r: f32, at: Pos2, reach: f32, color: Color32) -> Shape {
    if !theme::effects()
        || color.a() == 0
        || !rect.is_finite()
        || rect.width() <= 2.0
        || rect.height() <= 2.0
        || !reach.is_finite()
        || reach <= 0.0
    {
        return Shape::Noop;
    }
    let inside = rect.shrink(1.0);
    let at = pos2(
        at.x.clamp(inside.left(), inside.right()),
        at.y.clamp(inside.top(), inside.bottom()),
    );
    let edge = outline(rect, r, 6, sides(rect, 22.0));
    let f = |q: Pos2| {
        let t = ((q - at).length() / reach).min(1.0);
        (1.0 - t * t).powi(2)
    };
    let fracs = [0.1, 0.25, 0.45, 0.7, 1.0];
    let n_usize = edge.len();
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(1 + fracs.len() * n_usize);
    mesh.indices
        .reserve(n_usize * 3 + (fracs.len() - 1) * n_usize * 6);
    mesh.colored_vertex(at, color);
    let n = n_usize as u32;
    for (ri, s) in fracs.iter().enumerate() {
        for q in &edge {
            let v = at + (*q - at) * *s;
            mesh.colored_vertex(v, color.gamma_multiply(f(v)));
        }
        let ring = 1 + ri as u32 * n;
        for i in 0..n {
            let j = (i + 1) % n;
            if ri == 0 {
                mesh.add_triangle(0, ring + i, ring + j);
            } else {
                mesh.add_triangle(ring - n + i, ring - n + j, ring + i);
                mesh.add_triangle(ring - n + j, ring + j, ring + i);
            }
        }
    }
    Shape::mesh(mesh)
}

/// Styling and light source parameters for [`rim`].
#[derive(Clone, Copy, Debug)]
pub struct RimStyle {
    /// Corner radius of the rounded rectangle.
    pub r: f32,
    /// Light source position.
    pub at: Pos2,
    /// Distance over which the light falls off.
    pub reach: f32,
    /// Base edge color away from the light.
    pub base: Color32,
    /// Peak edge color nearest the light.
    pub color: Color32,
    /// Edge hairline stroke width.
    pub width: f32,
}

/// A card's edge catching light from `style.at`: a hairline of `style.width`, `style.base`
/// everywhere and up to `style.color` where it's nearest the light.
pub fn rim(p: &Painter, rect: Rect, style: RimStyle) {
    let s = sides(rect, 16.0);
    let outer = outline(rect, style.r, 8, s);
    let inner = outline(
        rect.shrink(style.width),
        (style.r - style.width).max(0.0),
        8,
        s,
    );
    let lit = theme::effects() && style.reach.is_finite() && style.reach > 0.0;
    let color_at = |q: Pos2| {
        let t = if lit {
            (1.0 - ((q - style.at).length() / style.reach).min(1.0)).powf(1.5)
        } else {
            0.0
        };
        theme::mix(style.base, style.color, t)
    };
    let n = inner.len().min(outer.len());
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(n * 2);
    mesh.indices.reserve(n * 6);
    let n_u32 = n as u32;
    for (ip, op) in inner.iter().zip(outer.iter()) {
        mesh.colored_vertex(*ip, color_at(*op));
    }
    for op in outer.iter().take(n) {
        mesh.colored_vertex(*op, color_at(*op));
    }
    for i in 0..n_u32 {
        let j = (i + 1) % n_u32;
        mesh.add_triangle(i, j, n_u32 + i);
        mesh.add_triangle(j, n_u32 + j, n_u32 + i);
    }
    p.add(Shape::mesh(mesh));
}

/// A rounded rectangle filled with a linear gradient: `stops` are (position 0 to 1,
/// colour), down the rectangle when `vertical`, else across it. Exact at every stop.
pub fn gradient(p: &Painter, rect: Rect, r: f32, vertical: bool, stops: &[(f32, Color32)]) {
    p.add(gradient_shape(rect, r, vertical, stops));
}

fn insert_sorted_dedup(buf: &mut [f32; 22], len: &mut usize, val: f32) {
    let mut pos = *len;
    for i in 0..*len {
        let Some(&cur) = buf.get(i) else { break };
        if (cur - val).abs() < 1e-4 {
            return;
        }
        if val < cur {
            pos = i;
            break;
        }
    }
    if *len >= buf.len() {
        return;
    }
    let mut j = *len;
    while j > pos {
        if let Some(&prev) = buf.get(j - 1)
            && let Some(slot) = buf.get_mut(j)
        {
            *slot = prev;
        }
        j -= 1;
    }
    if let Some(slot) = buf.get_mut(pos) {
        *slot = val;
        *len += 1;
    }
}

fn build_gradient_mesh(
    rect: Rect,
    r: f32,
    vertical: bool,
    stops: &[(f32, Color32)],
    ts: &[f32],
) -> Mesh {
    let (len, cross0, cross1, start) = if vertical {
        (rect.height(), rect.left(), rect.right(), rect.top())
    } else {
        (rect.width(), rect.top(), rect.bottom(), rect.left())
    };
    let color_at = |t: f32| -> Color32 {
        let Some(&(first_t, first_c)) = stops.first() else {
            return Color32::TRANSPARENT;
        };
        if t <= first_t {
            return first_c;
        }
        for w in stops.windows(2) {
            let &[a, b] = w else { continue };
            if t <= b.0 {
                let k = if b.0 > a.0 {
                    (t - a.0) / (b.0 - a.0)
                } else {
                    1.0
                };
                return theme::mix(a.1, b.1, k);
            }
        }
        stops.last().map_or(first_c, |&(_, c)| c)
    };
    let inset = |a: f32| -> f32 {
        let d = if a < r {
            r - a
        } else if a > len - r {
            a - (len - r)
        } else {
            return 0.0;
        };
        r - (r * r - d * d).max(0.0).sqrt()
    };
    let mut mesh = Mesh::default();
    mesh.vertices.reserve(ts.len() * 2);
    mesh.indices.reserve(ts.len().saturating_sub(1) * 6);
    for (i, t) in ts.iter().enumerate() {
        let a = t * len;
        let k = inset(a);
        let c = color_at(*t);
        let along = start + a;
        let (p0, p1) = if vertical {
            (pos2(cross0 + k, along), pos2(cross1 - k, along))
        } else {
            (pos2(along, cross0 + k), pos2(along, cross1 - k))
        };
        mesh.colored_vertex(p0, c);
        mesh.colored_vertex(p1, c);
        if i > 0 {
            let b = (i as u32) * 2;
            mesh.add_triangle(b - 2, b - 1, b);
            mesh.add_triangle(b - 1, b + 1, b);
        }
    }
    mesh
}

/// Builds the [`Shape`] for [`gradient`].
pub fn gradient_shape(rect: Rect, r: f32, vertical: bool, stops: &[(f32, Color32)]) -> Shape {
    let r = r.min(rect.width() / 2.0).min(rect.height() / 2.0).max(0.0);
    let len = if vertical {
        rect.height()
    } else {
        rect.width()
    };
    if len <= 0.0 || stops.is_empty() {
        return Shape::Noop;
    }
    let rt = r / len;
    if stops.len() <= 2 {
        let mut buf = [0.0f32; 22];
        let mut n = 0usize;
        insert_sorted_dedup(&mut buf, &mut n, 0.0);
        insert_sorted_dedup(&mut buf, &mut n, 1.0);
        for s in stops {
            insert_sorted_dedup(&mut buf, &mut n, s.0.clamp(0.0, 1.0));
        }
        for i in 0..=8 {
            let k = i as f32 / 8.0;
            let step = rt * (1.0 - (k * std::f32::consts::FRAC_PI_2).cos());
            insert_sorted_dedup(&mut buf, &mut n, step);
            insert_sorted_dedup(&mut buf, &mut n, 1.0 - step);
        }
        let ts = buf.get(..n).unwrap_or(&[]);
        return Shape::mesh(build_gradient_mesh(rect, r, vertical, stops, ts));
    }
    // Positions along the axis: the stops, plus enough steps to round the corners.
    let mut ts = Vec::with_capacity(stops.len() + 20);
    ts.extend(stops.iter().map(|s| s.0.clamp(0.0, 1.0)));
    for i in 0..=8 {
        let k = i as f32 / 8.0;
        let step = rt * (1.0 - (k * std::f32::consts::FRAC_PI_2).cos());
        ts.push(step);
        ts.push(1.0 - step);
    }
    ts.extend([0.0, 1.0]);
    ts.sort_by(|a, b| a.total_cmp(b));
    ts.dedup_by(|a, b| (*a - *b).abs() < 1e-4);
    Shape::mesh(build_gradient_mesh(rect, r, vertical, stops, &ts))
}

/// A soft drop shadow under a rounded rectangle.
pub fn shadow(p: &Painter, rect: Rect, r: f32, blur: u8, y: i8, alpha: u8) {
    let s = egui::Shadow {
        offset: [0, y],
        blur,
        spread: 0,
        color: Color32::from_black_alpha(alpha),
    };
    p.add(s.as_shape(rect, r));
}

/// The ring round whatever the keyboard or controller is on.
pub fn focus_ring(p: &Painter, rect: Rect, r: f32) {
    glow(p, rect, r, theme::ACCENT.gamma_multiply(0.60), 12.0);
    p.rect_stroke(
        rect.expand(1.5),
        r + 1.5,
        Stroke::new(2.0, theme::ACCENT_HI),
        egui::StrokeKind::Outside,
    );
    p.rect_stroke(
        rect.expand(0.5),
        r + 0.5,
        Stroke::new(1.0, Color32::from_white_alpha(64)),
        egui::StrokeKind::Inside,
    );
}

/// A small glowing dot (a running game, a player online).
pub fn dot(p: &Painter, c: Pos2, r: f32, color: Color32) {
    light(p, c, Vec2::splat(r * 3.2), color.gamma_multiply(0.45));
    p.circle_filled(c, r, color);
    p.circle_filled(
        c - vec2(r * 0.3, r * 0.3),
        r * 0.35,
        Color32::from_white_alpha(110),
    );
}

/// A tiny random generator: the same `seed` draws the same arc.
fn rng(seed: u64) -> impl FnMut() -> f32 {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    move || {
        s ^= s << 13;
        s ^= s >> 7;
        s ^= s << 17;
        (s >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0
    }
}

/// A jagged path from `a` to `b` (midpoint displacement).
fn jag(a: Pos2, b: Pos2, rough: f32, levels: usize, next: &mut impl FnMut() -> f32) -> Vec<Pos2> {
    let mut pts = vec![a, b];
    let mut amp = (b - a).length() * rough;
    for _ in 0..levels {
        let mut out = Vec::with_capacity(pts.len() * 2);
        for w in pts.windows(2) {
            let &[p0, p1] = w else {
                continue;
            };
            let d = p1 - p0;
            let n = vec2(-d.y, d.x).normalized();
            out.push(p0);
            out.push(p0 + d * 0.5 + n * next() * amp);
        }
        out.push(b);
        pts = out;
        amp *= 0.55;
    }
    pts
}

/// Draws a bolt's path: a wide faint glow, a coloured body and a white-hot core.
/// Skips any layer whose effective alpha is zero to avoid redundant `pts` clones.
fn strike(p: &Painter, pts: Vec<Pos2>, color: Color32, strength: f32, width: f32) {
    let s = strength.clamp(0.0, 1.0);
    if !s.is_finite() || s <= 0.0 || pts.len() < 2 {
        return;
    }
    let (glow, body, core) = strike_layers(color, s);
    if glow.a() > 0 && (body.a() > 0 || core.a() > 0) {
        p.add(Shape::line(pts.clone(), Stroke::new(width * 6.0, glow)));
    } else if glow.a() > 0 {
        p.add(Shape::line(pts, Stroke::new(width * 6.0, glow)));
        return;
    }
    if body.a() > 0 && core.a() > 0 {
        p.add(Shape::line(pts.clone(), Stroke::new(width * 2.6, body)));
        p.add(Shape::line(pts, Stroke::new(width, core)));
    } else if body.a() > 0 {
        p.add(Shape::line(pts, Stroke::new(width * 2.6, body)));
    } else if core.a() > 0 {
        p.add(Shape::line(pts, Stroke::new(width, core)));
    }
}

fn strike_layers(color: Color32, strength: f32) -> (Color32, Color32, Color32) {
    let s = strength.clamp(0.0, 1.0);
    if !s.is_finite() || s <= 0.0 || color.a() == 0 {
        return (
            Color32::TRANSPARENT,
            Color32::TRANSPARENT,
            Color32::TRANSPARENT,
        );
    }
    (
        color.gamma_multiply(0.10 * s),
        color.gamma_multiply(0.35 * s),
        theme::mix(color, Color32::WHITE, 0.75).gamma_multiply(0.95 * s),
    )
}

/// A lightning bolt from `a` to `b` with a fork or two. A new `seed` each few frames
/// makes it crackle.
pub fn bolt(p: &Painter, a: Pos2, b: Pos2, seed: u64, strength: f32, color: Color32) {
    if !theme::effects() || color.a() == 0 || !strength.is_finite() || strength <= 0.0 {
        return;
    }
    let mut next = rng(seed);
    let main = jag(a, b, 0.2, 5, &mut next);
    for k in 0..2 {
        let i = ((next() * 0.5 + 0.5) * (main.len() as f32 * 0.6)) as usize + main.len() / 5;
        let Some(&from) = main.get(i) else { continue };
        let dir = (b - a).normalized();
        let side = if k == 0 { 1.0 } else { -1.0 };
        let turn = 0.5 * side + next() * 0.25;
        let d = vec2(
            dir.x * turn.cos() - dir.y * turn.sin(),
            dir.x * turn.sin() + dir.y * turn.cos(),
        );
        let len = (b - a).length() * (0.18 + 0.12 * next().abs());
        strike(
            p,
            jag(from, from + d * len, 0.25, 3, &mut next),
            color,
            strength * 0.6,
            0.8,
        );
    }
    strike(p, main, color, strength, 1.3);
}

/// Electricity running round a rounded rectangle's edge: `t` from 0 (it starts) to 1
/// (it's gone), the arcs travelling and fading meanwhile.
pub fn electric_edge(p: &Painter, rect: Rect, r: f32, t: f32, seed: u64, color: Color32) {
    if !theme::effects() || color.a() == 0 || !(0.0..1.0).contains(&t) {
        return;
    }
    let strength = (1.0 - t).powf(1.4) * (t * 12.0).min(1.0);
    if !strength.is_finite() || strength <= 0.0 {
        return;
    }
    let edge = outline(rect.expand(1.5), r + 1.5, 8, sides(rect, 10.0));
    let n = edge.len();
    let mut next = rng(seed);
    for k in 0..3 {
        let start = ((k as f32 / 3.0 + t * 0.6 + next().abs() * 0.05) * n as f32) as usize;
        let span = (n as f32 * (0.16 + 0.06 * next().abs())) as usize;
        let mut pts = Vec::with_capacity(span + 1);
        for j in 0..=span {
            let i = (start + j) % n;
            let (Some(&prev), Some(&nxt), Some(&cur)) = (
                edge.get((i + n - 1) % n),
                edge.get((i + 1) % n),
                edge.get(i),
            ) else {
                continue;
            };
            let d = nxt - prev;
            let normal = vec2(d.y, -d.x).normalized();
            // Tapered at both ends so the arc grows out of the edge and back into it.
            let taper = (std::f32::consts::PI * j as f32 / span.max(1) as f32).sin();
            pts.push(cur + normal * next() * 3.2 * taper);
        }
        strike(p, pts, color, strength, 1.1);
    }
}

/// Paints a subtle 1 px specular hairline along the inside top edge of `rect`,
/// inset horizontally by `inset_x` on both sides.
pub fn paint_top_hairline(p: &Painter, rect: Rect, inset_x: f32, alpha: u8) {
    let width = rect.width() - inset_x * 2.0;
    if alpha == 0 || width <= 0.0 {
        return;
    }
    let top_hi = Rect::from_min_size(rect.min + vec2(inset_x, 1.0), vec2(width, 1.0));
    p.rect_filled(top_hi, 0.5, Color32::from_white_alpha(alpha));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spotlight_shape_handles_tiny_rects_and_non_positive_reach() {
        let zero = Rect::from_min_size(Pos2::ZERO, Vec2::ZERO);
        let tiny = Rect::from_min_size(pos2(10.0, 20.0), vec2(1.5, 1.5));
        let normal = Rect::from_min_size(pos2(0.0, 0.0), vec2(100.0, 60.0));
        let col = Color32::from_rgba_unmultiplied(100, 150, 255, 80);

        assert!(matches!(
            spotlight_shape(zero, 8.0, Pos2::ZERO, 50.0, col),
            Shape::Noop
        ));
        assert!(matches!(
            spotlight_shape(tiny, 4.0, pos2(10.0, 20.0), 50.0, col),
            Shape::Noop
        ));
        assert!(matches!(
            spotlight_shape(normal, 8.0, pos2(20.0, 20.0), 0.0, col),
            Shape::Noop
        ));
        assert!(matches!(
            spotlight_shape(normal, 8.0, pos2(20.0, 20.0), f32::NAN, col),
            Shape::Noop
        ));
    }

    #[test]
    fn strike_layers_skip_zero_and_faint_glow() {
        let col = Color32::from_rgba_unmultiplied(100, 150, 255, 120);
        let (g0, b0, c0) = strike_layers(col, 0.0);
        assert_eq!((g0.a(), b0.a(), c0.a()), (0, 0, 0));

        let (gn, bn, cn) = strike_layers(col, f32::NAN);
        assert_eq!((gn.a(), bn.a(), cn.a()), (0, 0, 0));

        let (ga, ba, ca) = strike_layers(Color32::TRANSPARENT, 1.0);
        assert_eq!((ga.a(), ba.a(), ca.a()), (0, 0, 0));

        let (gf, _bf, cf) = strike_layers(col, 0.02);
        assert_eq!(gf.a(), 0);
        assert!(cf.a() > 0);
    }
}

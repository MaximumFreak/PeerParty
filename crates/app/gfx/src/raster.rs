//! A small software renderer for egui's triangles, so the overlay needs no GPU, no
//! graphics context and no window of its own: the frame is a premultiplied BGRA buffer
//! that goes to a layered window (window.rs) or into the game's own frame (frame.rs).
//!
//! egui hands over triangle meshes in points, with premultiplied sRGB vertex colours,
//! texture coordinates and a clip rectangle per mesh; blending is in gamma space, as
//! egui expects. Solid triangles (every vertex the same colour and texel, which is how
//! egui draws rectangles and backgrounds) skip the texture lookup.

use std::collections::HashMap;

use egui::epaint::{ClippedPrimitive, Primitive, TextureId};

/// Premultiplied BGRA, one u32 per pixel (B in the low byte), top row first.
pub struct Canvas {
    /// Canvas width in pixels.
    pub w: usize,
    /// Canvas height in pixels.
    pub h: usize,
    /// Row-major premultiplied BGRA pixel buffer (`w * h` elements).
    pub px: Vec<u32>,
}

impl Canvas {
    /// Allocates a transparent `w x h` canvas.
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas {
            w,
            h,
            px: vec![0; w * h],
        }
    }

    /// Resizes the canvas buffer when dimensions change, clearing to transparent.
    pub fn resize(&mut self, w: usize, h: usize) {
        if self.w != w || self.h != h {
            self.w = w;
            self.h = h;
            self.px.clear();
            self.px.resize(w * h, 0);
        }
    }

    /// Fills everything with one premultiplied colour.
    pub fn clear(&mut self, c: egui::Color32) {
        let v = pack(c.r(), c.g(), c.b(), c.a());
        self.px.fill(v);
    }

    /// Copies `r` ([x0, y0, x1, y1], pixels) from a canvas of the same size.
    pub fn copy_rect(&mut self, from: &Canvas, r: [i32; 4]) {
        if from.w != self.w || from.h != self.h {
            return;
        }
        let [x0, y0, x1, y1] = clamp_rect(r, self.w, self.h);
        for y in y0..y1 {
            let range = y.saturating_mul(self.w) + x0..y.saturating_mul(self.w) + x1;
            let (Some(dst), Some(src)) = (self.px.get_mut(range.clone()), from.px.get(range))
            else {
                break;
            };
            dst.copy_from_slice(src);
        }
    }

    /// Captures the pixels of `r` (clipped to the canvas) into `out`, reusing capacity.
    pub fn save_into(&self, r: [i32; 4], out: &mut Vec<u32>) -> [usize; 4] {
        let c = clamp_rect(r, self.w, self.h);
        let [x0, y0, x1, y1] = c;
        out.clear();
        out.reserve((x1 - x0) * (y1 - y0));
        for y in y0..y1 {
            if let Some(src) = self.px.get(y * self.w + x0..y * self.w + x1) {
                out.extend_from_slice(src);
            }
        }
        c
    }

    /// Restores a pixel region previously captured with [`Self::save_into`].
    pub fn put_from(&mut self, rect: [usize; 4], px: &[u32]) {
        let [x0, y0, x1, y1] = rect;
        if x1 > self.w || y1 > self.h {
            return;
        }
        let n = x1 - x0;
        for (i, y) in (y0..y1).enumerate() {
            let dst = self.px.get_mut(y * self.w + x0..y * self.w + x1);
            let (Some(dst), Some(src)) = (dst, px.get(i * n..i * n + n)) else {
                break;
            };
            dst.copy_from_slice(src);
        }
    }

    /// Draws `sprite` (premultiplied) over this canvas with its top-left at (x, y).
    pub fn blend_in(&mut self, sprite: &Canvas, x: i32, y: i32) {
        let (x0, y0) = (x.max(0) as usize, y.max(0) as usize);
        let (sx0, sy0) = ((-x).max(0) as usize, (-y).max(0) as usize);
        let copy_w = sprite.w.saturating_sub(sx0).min(self.w.saturating_sub(x0));
        let copy_h = sprite.h.saturating_sub(sy0).min(self.h.saturating_sub(y0));
        if copy_w == 0 || copy_h == 0 {
            return;
        }
        for row in 0..copy_h {
            let src_start = (sy0 + row) * sprite.w + sx0;
            let dst_start = (y0 + row) * self.w + x0;
            let (Some(src_row), Some(dst_row)) = (
                sprite.px.get(src_start..src_start + copy_w),
                self.px.get_mut(dst_start..dst_start + copy_w),
            ) else {
                break;
            };
            for (&s, dst) in src_row.iter().zip(dst_row.iter_mut()) {
                let a = (s >> 24) as u8;
                if a > 0 {
                    blend_u8(dst, (s >> 16) as u8, (s >> 8) as u8, s as u8, a);
                }
            }
        }
    }
}

/// `r` clipped to a w x h canvas, as usize corners.
pub fn clamp_rect(r: [i32; 4], w: usize, h: usize) -> [usize; 4] {
    let cx = |v: i32, m: usize| (v.max(0) as usize).min(m);
    let (x0, y0) = (cx(r[0], w), cx(r[1], h));
    [x0, y0, cx(r[2], w).max(x0), cx(r[3], h).max(y0)]
}

/// The smallest rectangle holding both (an empty one counts as nothing).
pub fn union(a: [i32; 4], b: [i32; 4]) -> [i32; 4] {
    let empty = |r: [i32; 4]| r[0] >= r[2] || r[1] >= r[3];
    match (empty(a), empty(b)) {
        (true, _) => b,
        (_, true) => a,
        _ => [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ],
    }
}

/// A shape to draw anywhere within `clip`.
pub fn clipped(clip: egui::Rect, shape: egui::Shape) -> egui::epaint::ClippedShape {
    egui::epaint::ClippedShape {
        clip_rect: clip,
        shape,
        transform_after_tessellation: egui::emath::TSTransform::IDENTITY,
    }
}

/// Whether two rectangles overlap.
pub fn overlaps(a: [i32; 4], b: [i32; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// The pixels a shape can touch ([x0, y0, x1, y1]; empty for nothing), with a pixel
/// to spare for egui's anti-aliasing.
pub fn shape_px(s: &egui::epaint::ClippedShape, ppp: f32) -> [i32; 4] {
    if s.transform_after_tessellation != egui::emath::TSTransform::IDENTITY {
        // Moved after tessellation (an animating popup): anywhere.
        return [i32::MIN / 2, i32::MIN / 2, i32::MAX / 2, i32::MAX / 2];
    }
    let r = s.shape.visual_bounding_rect().intersect(s.clip_rect);
    if !r.is_positive() {
        return [0; 4];
    }
    [
        (r.min.x * ppp).floor() as i32 - 2,
        (r.min.y * ppp).floor() as i32 - 2,
        (r.max.x * ppp).ceil() as i32 + 2,
        (r.max.y * ppp).ceil() as i32 + 2,
    ]
}

/// The shapes, with nested `Shape::Vec`s spread out (so a change inside one doesn't
/// count as a change to all of it) and the ones that draw nothing left out.
pub fn flatten(shapes: Vec<egui::epaint::ClippedShape>) -> Vec<egui::epaint::ClippedShape> {
    use egui::emath::TSTransform;
    fn put(
        out: &mut Vec<egui::epaint::ClippedShape>,
        clip: egui::Rect,
        t: TSTransform,
        s: egui::Shape,
    ) {
        match s {
            egui::Shape::Vec(v) => v.into_iter().for_each(|s| put(out, clip, t, s)),
            egui::Shape::Noop => {}
            shape => out.push(egui::epaint::ClippedShape {
                clip_rect: clip,
                shape,
                transform_after_tessellation: t,
            }),
        }
    }
    let mut out = Vec::with_capacity(shapes.len());
    for s in shapes {
        put(
            &mut out,
            s.clip_rect,
            s.transform_after_tessellation,
            s.shape,
        );
    }
    out
}

/// Computes pixel rectangles where `old` and `new` differ into `rects` (reusing capacity).
pub fn damage_into(
    old: &[egui::epaint::ClippedShape],
    new: &[egui::epaint::ClippedShape],
    ppp: f32,
    rects: &mut Vec<[i32; 4]>,
) {
    rects.clear();
    let pre = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let max_suf = old.len().min(new.len()) - pre;
    let suf = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take(max_suf)
        .take_while(|(a, b)| a == b)
        .count();
    let (Some(om), Some(nm)) = (
        old.get(pre..old.len().saturating_sub(suf)),
        new.get(pre..new.len().saturating_sub(suf)),
    ) else {
        return;
    };
    let mut add = |r: [i32; 4]| {
        if r[0] >= r[2] || r[1] >= r[3] {
            return;
        }
        let mut r = r;
        while let Some(i) = rects
            .iter()
            .position(|q| overlaps(*q, [r[0] - 8, r[1] - 8, r[2] + 8, r[3] + 8]))
        {
            r = union(r, rects.swap_remove(i));
        }
        rects.push(r);
    };
    let mut j = 0;
    for a in om {
        let rest = nm.get(j..).unwrap_or_default();
        match rest.iter().position(|b| b == a) {
            Some(k) => {
                rest.get(..k)
                    .into_iter()
                    .flatten()
                    .for_each(|b| add(shape_px(b, ppp)));
                j += k + 1;
            }
            None => add(shape_px(a, ppp)),
        }
    }
    nm.get(j..)
        .into_iter()
        .flatten()
        .for_each(|b| add(shape_px(b, ppp)));
    if rects.len() > 6 {
        let all = rects.iter().fold([0; 4], |acc, r| union(acc, *r));
        rects.clear();
        rects.push(all);
    }
}

fn pack(r: u8, g: u8, b: u8, a: u8) -> u32 {
    u32::from(b) | (u32::from(g) << 8) | (u32::from(r) << 16) | (u32::from(a) << 24)
}

struct Texture {
    w: usize,
    h: usize,
    /// Premultiplied RGBA.
    rgba: Vec<[u8; 4]>,
    linear: bool,
}

/// Software texture atlas backing `egui` rasterization onto a [`Canvas`].
#[derive(Default)]
pub struct Textures {
    map: HashMap<TextureId, Texture>,
}

impl Textures {
    /// Applies a frame's texture changes (and marks them handled: egui checks, in debug
    /// builds, that no delta is dropped unapplied).
    pub fn apply(&mut self, mut delta: egui::TexturesDelta) {
        for (id, d) in delta
            .set
            .iter()
            .flat_map(|(id, ds)| ds.iter().map(move |d| (id, d)))
        {
            let egui::ImageData::Color(img) = &d.image;
            let (w, h) = (img.size[0], img.size[1]);
            let linear = d.options.magnification == egui::TextureFilter::Linear;
            match d.pos {
                Some([x0, y0]) => {
                    if let Some(t) = self.map.get_mut(id) {
                        let cw = (x0 + w).min(t.w).saturating_sub(x0);
                        let ch = (y0 + h).min(t.h).saturating_sub(y0);
                        for y in 0..ch {
                            let (src_row, dst_row) = (y * w, (y0 + y) * t.w + x0);
                            for x in 0..cw {
                                if let (Some(dst), Some(src)) =
                                    (t.rgba.get_mut(dst_row + x), img.pixels.get(src_row + x))
                                {
                                    *dst = src.to_array();
                                }
                            }
                        }
                    }
                }
                None => {
                    let rgba = img.pixels.iter().map(|c| c.to_array()).collect();
                    self.map.insert(*id, Texture { w, h, rgba, linear });
                }
            }
        }
        for id in &delta.free {
            self.map.remove(id);
        }
        delta.clear();
    }

    /// Draws the meshes. `ppp` is pixels per point; `origin` is the canvas's top-left
    /// in pixels of egui's screen (a toast drawn into a small canvas).
    pub fn draw(
        &self,
        canvas: &mut Canvas,
        prims: &[ClippedPrimitive],
        ppp: f32,
        origin: (f32, f32),
    ) {
        let all = [0, 0, canvas.w as i32, canvas.h as i32];
        self.draw_in(canvas, prims, ppp, origin, all);
    }

    /// Draws the meshes, touching only the pixels inside `limit` ([x0, y0, x1, y1]).
    pub fn draw_in(
        &self,
        canvas: &mut Canvas,
        prims: &[ClippedPrimitive],
        ppp: f32,
        origin: (f32, f32),
        limit: [i32; 4],
    ) {
        for p in prims {
            let Primitive::Mesh(mesh) = &p.primitive else {
                continue;
            };
            let tex = self.map.get(&mesh.texture_id);
            let clip = p.clip_rect;
            let cx0 = ((clip.min.x * ppp - origin.0).floor().max(0.0) as i32).max(limit[0]);
            let cy0 = ((clip.min.y * ppp - origin.1).floor().max(0.0) as i32).max(limit[1]);
            let cx1 = ((clip.max.x * ppp - origin.0).ceil() as i32)
                .min(canvas.w as i32)
                .min(limit[2]);
            let cy1 = ((clip.max.y * ppp - origin.1).ceil() as i32)
                .min(canvas.h as i32)
                .min(limit[3]);
            if cx0 >= cx1 || cy0 >= cy1 {
                continue;
            }
            for tri in mesh.indices.as_chunks::<3>().0 {
                let (Some(v0), Some(v1), Some(v2)) = (
                    mesh.vertices.get(tri[0] as usize),
                    mesh.vertices.get(tri[1] as usize),
                    mesh.vertices.get(tri[2] as usize),
                ) else {
                    continue;
                };
                triangle(canvas, tex, [v0, v1, v2], ppp, origin, (cx0, cy0, cx1, cy1));
            }
        }
    }
}

/// Fractional bits for fixed-point texel and vertex-colour coordinates in `triangle`.
const UV_SHIFT: u32 = 16;
const UV_ONE: i64 = 1 << UV_SHIFT;

/// Fast exact integer division by 255 for `x` in `0..=65535`.
#[inline]
fn div255(x: u32) -> u32 {
    (x + 1 + (x >> 8)) >> 8
}

#[inline]
fn to_q16(x: f64) -> i64 {
    if x.is_nan() {
        0
    } else {
        (x * UV_ONE as f64) as i64
    }
}

/// Bilinear-samples a pre-validated texture at clamped Q16 texel coordinates
/// representing `u * w - 0.5` and `v * h - 0.5`.
#[inline]
fn sample_bilinear_q16(
    rgba: &[[u8; 4]],
    tw: usize,
    max_x: usize,
    max_y: usize,
    tx_q16: i64,
    ty_q16: i64,
) -> [u8; 4] {
    let max_xq = (max_x as i64) << UV_SHIFT;
    let max_yq = (max_y as i64) << UV_SHIFT;
    let fx = tx_q16.clamp(0, max_xq);
    let fy = ty_q16.clamp(0, max_yq);
    let xi = (fx >> UV_SHIFT) as usize;
    let yi = (fy >> UV_SHIFT) as usize;
    let xj = (xi + 1).min(max_x);
    let yj = (yi + 1).min(max_y);
    let wx = ((fx >> 8) & 0xff) as u32;
    let wy = ((fy >> 8) & 0xff) as u32;
    let ix = 256 - wx;
    let iy = 256 - wy;
    let w00 = ix * iy;
    let w10 = wx * iy;
    let w01 = ix * wy;
    let w11 = wx * wy;
    let row0 = yi * tw;
    let row1 = yj * tw;
    let [r00, g00, b00, a00] = rgba.get(row0 + xi).copied().unwrap_or([0; 4]);
    let [r10, g10, b10, a10] = rgba.get(row0 + xj).copied().unwrap_or([0; 4]);
    let [r01, g01, b01, a01] = rgba.get(row1 + xi).copied().unwrap_or([0; 4]);
    let [r11, g11, b11, a11] = rgba.get(row1 + xj).copied().unwrap_or([0; 4]);
    let lerp = |c00: u8, c10: u8, c01: u8, c11: u8| -> u8 {
        let s = u32::from(c00) * w00
            + u32::from(c10) * w10
            + u32::from(c01) * w01
            + u32::from(c11) * w11;
        ((s + 32_768) >> 16) as u8
    };
    [
        lerp(r00, r10, r01, r11),
        lerp(g00, g10, g01, g11),
        lerp(b00, b10, b01, b11),
        lerp(a00, a10, a01, a11),
    ]
}

#[inline]
fn sample_nearest_q16(
    rgba: &[[u8; 4]],
    tw: usize,
    max_x: usize,
    max_y: usize,
    tx_q16: i64,
    ty_q16: i64,
) -> [u8; 4] {
    let xi = (tx_q16 >> UV_SHIFT).clamp(0, max_x as i64) as usize;
    let yi = (ty_q16 >> UV_SHIFT).clamp(0, max_y as i64) as usize;
    rgba.get(yi * tw + xi).copied().unwrap_or([0; 4])
}

#[inline]
fn sample(t: &Texture, u: f32, v: f32) -> [u8; 4] {
    if t.w == 0 || t.h == 0 || t.rgba.len() < t.w.saturating_mul(t.h) {
        return [0; 4];
    }
    let (max_x, max_y) = (t.w - 1, t.h - 1);
    if !t.linear {
        let tx = to_q16(f64::from(u) * t.w as f64);
        let ty = to_q16(f64::from(v) * t.h as f64);
        return sample_nearest_q16(&t.rgba, t.w, max_x, max_y, tx, ty);
    }
    let tx = to_q16(f64::from(u) * t.w as f64 - 0.5);
    let ty = to_q16(f64::from(v) * t.h as f64 - 0.5);
    sample_bilinear_q16(&t.rgba, t.w, max_x, max_y, tx, ty)
}

#[inline]
fn blend_u8(dst: &mut u32, r: u8, g: u8, b: u8, a: u8) {
    if a == 0 {
        return;
    }
    if a == 255 {
        *dst = pack(r, g, b, 255);
        return;
    }
    let inv_a = 255 - u32::from(a);
    let d = *dst;
    let db = d & 0xff;
    let dg = (d >> 8) & 0xff;
    let dr = (d >> 16) & 0xff;
    let da = d >> 24;
    let mix = |s: u8, dst_c: u32| -> u8 { (u32::from(s) + div255(dst_c * inv_a)).min(255) as u8 };
    *dst = pack(mix(r, dr), mix(g, dg), mix(b, db), mix(a, da));
}

#[inline]
fn mul_u8(a: [u8; 4], b: [u8; 4]) -> [u8; 4] {
    [
        div255(u32::from(a[0]) * u32::from(b[0])) as u8,
        div255(u32::from(a[1]) * u32::from(b[1])) as u8,
        div255(u32::from(a[2]) * u32::from(b[2])) as u8,
        div255(u32::from(a[3]) * u32::from(b[3])) as u8,
    ]
}

/// Sub-pixel steps per pixel: vertices snap to 1/256 of a pixel, so the edge functions
/// are exact integers and two triangles sharing an edge agree on every pixel along it.
const SUB: i64 = 256;

fn triangle(
    canvas: &mut Canvas,
    tex: Option<&Texture>,
    v: [&egui::epaint::Vertex; 3],
    ppp: f32,
    origin: (f32, f32),
    clip: (i32, i32, i32, i32),
) {
    let fix = |x: f32| (x * SUB as f32).round() as i64;
    let mut p: [(i64, i64); 3] = v.map(|vert| {
        (
            fix(vert.pos.x * ppp - origin.0),
            fix(vert.pos.y * ppp - origin.1),
        )
    });
    let mut v = v;
    let mut area = (p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[1].1 - p[0].1) * (p[2].0 - p[0].0);
    if area == 0 {
        return;
    }
    if area < 0 {
        p.swap(1, 2);
        v.swap(1, 2);
        area = -area;
    }
    let min_x = ((p[0].0.min(p[1].0).min(p[2].0)).div_euclid(SUB) as i32).max(clip.0);
    let min_y = ((p[0].1.min(p[1].1).min(p[2].1)).div_euclid(SUB) as i32).max(clip.1);
    let max_x = (((p[0].0.max(p[1].0).max(p[2].0)) + SUB - 1).div_euclid(SUB) as i32).min(clip.2);
    let max_y = (((p[0].1.max(p[1].1).max(p[2].1)) + SUB - 1).div_euclid(SUB) as i32).min(clip.3);
    if min_x >= max_x || min_y >= max_y {
        return;
    }
    // Edge functions, positive inside: e[0] is opposite vertex 0 (its weight), etc. Each
    // is E(x, y) = a * x + b * y + c at sub-pixel coordinates. A pixel whose centre lies
    // exactly on an edge belongs to the triangle only for a left or top edge (the
    // top-left rule), so no pixel is drawn twice where triangles meet.
    let edge = |a: (i64, i64), b: (i64, i64)| {
        let (ea, eb) = (a.1 - b.1, b.0 - a.0);
        let ec = -(ea * a.0 + eb * a.1);
        let top_left = ea > 0 || (ea == 0 && eb > 0);
        (ea, eb, ec, if top_left { 0 } else { 1 })
    };
    let e = [edge(p[1], p[2]), edge(p[2], p[0]), edge(p[0], p[1])];
    let inv = 1.0 / area as f64;
    let col_u8 = v.map(|x| x.color.to_array());
    let col = col_u8.map(|c| [c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64]);
    let uniform_color = col_u8[0] == col_u8[1] && col_u8[1] == col_u8[2];
    let is_white = uniform_color && col_u8[0] == [255; 4];
    let solid = uniform_color && v[0].uv == v[1].uv && v[1].uv == v[2].uv;
    let solid_color = if solid {
        let t = tex
            .map(|t| sample(t, v[0].uv.x, v[0].uv.y))
            .unwrap_or([255; 4]);
        Some(mul_u8(col_u8[0], t))
    } else {
        None
    };
    let opaque = solid_color
        .filter(|c| c[3] == 255)
        .map(|c| pack(c[0], c[1], c[2], 255));
    let valid_tex = tex.filter(|t| t.w > 0 && t.h > 0 && t.rgba.len() >= t.w.saturating_mul(t.h));
    if !solid && tex.is_some() && valid_tex.is_none() {
        return;
    }
    // Per-pixel steps of the weights along a row, for interpolating colour and texture.
    let dw = e.map(|edge| (edge.0 * SUB) as f64 * inv);
    let interp_col = |w: [f64; 3], off: [i64; 4]| {
        let ch = |i: usize, o: i64| {
            let v = col[0].get(i).copied().unwrap_or(0.0) * w[0]
                + col[1].get(i).copied().unwrap_or(0.0) * w[1]
                + col[2].get(i).copied().unwrap_or(0.0) * w[2];
            to_q16(v).wrapping_add(o)
        };
        [ch(0, off[0]), ch(1, off[1]), ch(2, off[2]), ch(3, off[3])]
    };
    let dcq = interp_col(dw, [0; 4]);
    let tex_info = valid_tex.map(|t| {
        let (tw, th) = (t.w, t.h);
        let (tw_f, th_f) = (tw as f64, th as f64);
        let bias = if t.linear { 0.5 } else { 0.0 };
        let du = f64::from(v[0].uv.x) * dw[0]
            + f64::from(v[1].uv.x) * dw[1]
            + f64::from(v[2].uv.x) * dw[2];
        let dv = f64::from(v[0].uv.y) * dw[0]
            + f64::from(v[1].uv.y) * dw[1]
            + f64::from(v[2].uv.y) * dw[2];
        (
            t.rgba.as_slice(),
            tw,
            tw - 1,
            th - 1,
            t.linear,
            tw_f,
            th_f,
            bias,
            to_q16(du * tw_f),
            to_q16(dv * th_f),
        )
    });
    let w = canvas.w;
    let half = SUB / 2;
    for y in min_y..max_y {
        let py = y as i64 * SUB + half;
        let (mut lo, mut hi) = (min_x as i64, max_x as i64 - 1);
        let mut row = [0i64; 3];
        for (slot_row, &(ea, eb, ec, bias)) in row.iter_mut().zip(e.iter()) {
            // E at the centre of pixel x: ea * (x * SUB + half) + eb * py + ec = r + s * x.
            let r = ea * half + eb * py + ec;
            let s = ea * SUB;
            *slot_row = r;
            // Inside: r + s * x >= bias.
            if s > 0 {
                lo = lo.max(ceil_div(bias - r, s));
            } else if s < 0 {
                hi = hi.min((r - bias).div_euclid(-s));
            } else if r < bias {
                lo = 1;
                hi = 0;
            }
        }
        if lo > hi {
            continue;
        }
        let (x0, x1) = (lo as usize, hi as usize + 1);
        let base = y as usize * w;
        let Some(span) = canvas.px.get_mut(base + x0..base + x1) else {
            continue;
        };
        if let Some(v) = opaque {
            span.fill(v);
            continue;
        }
        if let Some(c) = solid_color {
            // A solid colour over a run of equal pixels (a panel's background) blends to
            // the same pixel each time: worked out once for the run.
            let mut last: Option<(u32, u32)> = None;
            for dst in span {
                match last {
                    Some((under, over)) if under == *dst => *dst = over,
                    _ => {
                        let under = *dst;
                        blend_u8(dst, c[0], c[1], c[2], c[3]);
                        last = Some((under, *dst));
                    }
                }
            }
            continue;
        }
        // Anchor texel/colour interpolation at x = 0 so partial-rect draws produce the
        // exact same Q16 values at every pixel (x, y) as whole-frame draws.
        let w0r = row[0] as f64 * inv;
        let w1r = row[1] as f64 * inv;
        let w2r = row[2] as f64 * inv;
        if let Some((rgba, tw, t_max_x, t_max_y, linear, tw_f, th_f, bias, dtx, dty)) = tex_info {
            let mut tx = to_q16(
                (f64::from(v[0].uv.x) * w0r
                    + f64::from(v[1].uv.x) * w1r
                    + f64::from(v[2].uv.x) * w2r)
                    * tw_f
                    - bias,
            )
            .wrapping_add(dtx.wrapping_mul(lo));
            let mut ty = to_q16(
                (f64::from(v[0].uv.y) * w0r
                    + f64::from(v[1].uv.y) * w1r
                    + f64::from(v[2].uv.y) * w2r)
                    * th_f
                    - bias,
            )
            .wrapping_add(dty.wrapping_mul(lo));
            if is_white && linear {
                for dst in span.iter_mut() {
                    let s = sample_bilinear_q16(rgba, tw, t_max_x, t_max_y, tx, ty);
                    blend_u8(dst, s[0], s[1], s[2], s[3]);
                    tx = tx.wrapping_add(dtx);
                    ty = ty.wrapping_add(dty);
                }
            } else if is_white {
                for dst in span.iter_mut() {
                    let s = sample_nearest_q16(rgba, tw, t_max_x, t_max_y, tx, ty);
                    blend_u8(dst, s[0], s[1], s[2], s[3]);
                    tx = tx.wrapping_add(dtx);
                    ty = ty.wrapping_add(dty);
                }
            } else if uniform_color && linear {
                let uc = col_u8[0];
                for dst in span.iter_mut() {
                    let c = mul_u8(uc, sample_bilinear_q16(rgba, tw, t_max_x, t_max_y, tx, ty));
                    blend_u8(dst, c[0], c[1], c[2], c[3]);
                    tx = tx.wrapping_add(dtx);
                    ty = ty.wrapping_add(dty);
                }
            } else if uniform_color {
                let uc = col_u8[0];
                for dst in span.iter_mut() {
                    let c = mul_u8(uc, sample_nearest_q16(rgba, tw, t_max_x, t_max_y, tx, ty));
                    blend_u8(dst, c[0], c[1], c[2], c[3]);
                    tx = tx.wrapping_add(dtx);
                    ty = ty.wrapping_add(dty);
                }
            } else if linear {
                let mut cq = interp_col([w0r, w1r, w2r], dcq.map(|d| d.wrapping_mul(lo)));
                for dst in span.iter_mut() {
                    let vc = cq.map(|q| (q >> UV_SHIFT).clamp(0, 255) as u8);
                    let c = mul_u8(vc, sample_bilinear_q16(rgba, tw, t_max_x, t_max_y, tx, ty));
                    blend_u8(dst, c[0], c[1], c[2], c[3]);
                    tx = tx.wrapping_add(dtx);
                    ty = ty.wrapping_add(dty);
                    for (q, &dq) in cq.iter_mut().zip(dcq.iter()) {
                        *q = q.wrapping_add(dq);
                    }
                }
            } else {
                let mut cq = interp_col([w0r, w1r, w2r], dcq.map(|d| d.wrapping_mul(lo)));
                for dst in span.iter_mut() {
                    let vc = cq.map(|q| (q >> UV_SHIFT).clamp(0, 255) as u8);
                    let c = mul_u8(vc, sample_nearest_q16(rgba, tw, t_max_x, t_max_y, tx, ty));
                    blend_u8(dst, c[0], c[1], c[2], c[3]);
                    tx = tx.wrapping_add(dtx);
                    ty = ty.wrapping_add(dty);
                    for (q, &dq) in cq.iter_mut().zip(dcq.iter()) {
                        *q = q.wrapping_add(dq);
                    }
                }
            }
        } else {
            let mut cq = interp_col([w0r, w1r, w2r], dcq.map(|d| d.wrapping_mul(lo)));
            for dst in span.iter_mut() {
                let c = cq.map(|q| (q >> UV_SHIFT).clamp(0, 255) as u8);
                blend_u8(dst, c[0], c[1], c[2], c[3]);
                for (q, &dq) in cq.iter_mut().zip(dcq.iter()) {
                    *q = q.wrapping_add(dq);
                }
            }
        }
    }
}

/// `n / d` rounded up, for d > 0.
fn ceil_div(n: i64, d: i64) -> i64 {
    -((-n).div_euclid(d))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draws_a_frame_of_egui() {
        let ctx = egui::Context::default();
        let mut textures = Textures::default();
        let mut canvas = Canvas::new(200, 100);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(200.0, 100.0),
            )),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            ui.painter().rect_filled(
                egui::Rect::from_min_size(egui::pos2(10.0, 10.0), egui::vec2(50.0, 20.0)),
                0.0,
                egui::Color32::RED,
            );
            ui.label("Hello");
        });
        textures.apply(out.textures_delta);
        let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
        canvas.clear(egui::Color32::TRANSPARENT);
        textures.draw(&mut canvas, &prims, out.pixels_per_point, (0.0, 0.0));
        // Inside the red rectangle: opaque red.
        assert_eq!(canvas.px[20 * 200 + 30], 0xffff_0000);
        // Outside everything: still clear.
        assert_eq!(canvas.px[95 * 200 + 195], 0);
        // The label left some opaque text pixels.
        assert!(
            canvas
                .px
                .iter()
                .filter(|&&p| p >> 24 > 200 && p != 0xffff_0000)
                .count()
                > 10
        );
    }

    #[test]
    fn blending_is_premultiplied_over() {
        let mut d = pack(0, 0, 255, 255);
        blend_u8(&mut d, 128, 0, 0, 128);
        let (r, b, a) = ((d >> 16) & 0xff, d & 0xff, d >> 24);
        assert_eq!(a, 255);
        assert!((r as i32 - 128).abs() <= 1, "{r}");
        assert!((b as i32 - 127).abs() <= 1, "{b}");
    }

    fn mk_tex(w: usize, h: usize, rgba: Vec<[u8; 4]>, linear: bool) -> Texture {
        Texture { w, h, rgba, linear }
    }

    #[test]
    fn sample_empty_or_truncated_texture_returns_zero() {
        assert_eq!(sample(&mk_tex(0, 0, Vec::new(), true), 0.5, 0.5), [0; 4]);
        let truncated = mk_tex(4, 4, vec![[255; 4]; 2], false);
        assert_eq!(sample(&truncated, 0.5, 0.5), [0; 4]);
    }

    fn ref_sample(t: &Texture, u: f32, v: f32) -> [f32; 4] {
        if t.w == 0 || t.h == 0 || t.rgba.len() < t.w.saturating_mul(t.h) {
            return [0.0; 4];
        }
        if !t.linear {
            let x = ((u * t.w as f32) as isize).clamp(0, t.w as isize - 1) as usize;
            let y = ((v * t.h as f32) as isize).clamp(0, t.h as isize - 1) as usize;
            let p = t.rgba[y * t.w + x];
            return [p[0] as f32, p[1] as f32, p[2] as f32, p[3] as f32];
        }
        let fx = u * t.w as f32 - 0.5;
        let fy = v * t.h as f32 - 0.5;
        let (x0, y0) = (fx.floor(), fy.floor());
        let (ax, ay) = (fx - x0, fy - y0);
        let (max_x, max_y) = (t.w as isize - 1, t.h as isize - 1);
        let xi = (x0 as isize).clamp(0, max_x) as usize;
        let yi = (y0 as isize).clamp(0, max_y) as usize;
        let xj = (x0 as isize + 1).clamp(0, max_x) as usize;
        let yj = (y0 as isize + 1).clamp(0, max_y) as usize;
        let (p00, p10) = (t.rgba[yi * t.w + xi], t.rgba[yi * t.w + xj]);
        let (p01, p11) = (t.rgba[yj * t.w + xi], t.rgba[yj * t.w + xj]);
        let mut out = [0f32; 4];
        for c in 0..4 {
            let top = p00[c] as f32 * (1.0 - ax) + p10[c] as f32 * ax;
            let bot = p01[c] as f32 * (1.0 - ax) + p11[c] as f32 * ax;
            out[c] = top * (1.0 - ay) + bot * ay;
        }
        out
    }

    fn ref_blend(dst: &mut u32, r: f32, g: f32, b: f32, a: f32) {
        if a <= 0.5 {
            return;
        }
        if a >= 254.5 {
            *dst = pack(r as u8, g as u8, b as u8, 255);
            return;
        }
        let k = 1.0 - a / 255.0;
        let d = *dst;
        let c = |s: f32, dc: f32| (s + dc * k).min(255.0) as u8;
        *dst = pack(
            c(r, ((d >> 16) & 0xff) as f32),
            c(g, ((d >> 8) & 0xff) as f32),
            c(b, (d & 0xff) as f32),
            c(a, (d >> 24) as f32),
        );
    }

    fn assert_px_close(got: u32, want: u32, max_diff: i32, ctx: &str) {
        for shift in [0, 8, 16, 24] {
            let g = ((got >> shift) & 0xff) as i32;
            let w = ((want >> shift) & 0xff) as i32;
            assert!(
                (g - w).abs() <= max_diff,
                "{ctx} shift={shift}: got={g} want={w}"
            );
        }
    }

    fn make_grad_texture(w: usize, h: usize, linear: bool) -> Texture {
        let mut rgba = Vec::with_capacity(w * h);
        for y in 0..h {
            for x in 0..w {
                let a = ((x * 37 + y * 53) & 0xff) as u8;
                let r = (((x * 255) / w.max(1)) as u32 * a as u32 / 255) as u8;
                let g = (((y * 255) / h.max(1)) as u32 * a as u32 / 255) as u8;
                let b = (((x ^ y) & 0xff) as u32 * a as u32 / 255) as u8;
                rgba.push([r, g, b, a]);
            }
        }
        Texture { w, h, rgba, linear }
    }

    fn vert(x: f32, y: f32, u: f32, v: f32, color: egui::Color32) -> egui::epaint::Vertex {
        egui::epaint::Vertex {
            pos: egui::pos2(x, y),
            uv: egui::pos2(u, v),
            color,
        }
    }

    #[test]
    fn fixed_point_matches_reference_float_within_1_lsb() {
        let tex = make_grad_texture(32, 24, true);
        let bg = pack(40, 80, 120, 220);
        for &v in &[-0.25f32, 0.0, 0.13, 0.5, 0.87, 1.0, 1.25] {
            for &u in &[-0.25f32, 0.0, 0.19, 0.5, 0.81, 1.0, 1.25] {
                let s = sample(&tex, u, v);
                let rs = ref_sample(&tex, u, v);
                for c in 0..4 {
                    assert!(
                        (s[c] as i32 - rs[c] as i32).abs() <= 1,
                        "sample u={u} v={v} c={c}: got={} ref={}",
                        s[c],
                        rs[c]
                    );
                }
                let (mut got, mut want) = (bg, bg);
                blend_u8(&mut got, s[0], s[1], s[2], s[3]);
                ref_blend(&mut want, rs[0], rs[1], rs[2], rs[3]);
                assert_px_close(got, want, 1, &format!("blend u={u} v={v}"));
            }
        }
        // Check opaque and edge-clamped quads + tinted gradient vertices.
        let mut textures = Textures::default();
        textures.map.insert(TextureId::Managed(1), tex);
        let premul = egui::Color32::from_rgba_premultiplied;
        let verts = [
            vert(0.0, 0.0, -0.2, -0.2, premul(200, 180, 160, 220)),
            vert(64.0, 0.0, 1.2, -0.2, egui::Color32::WHITE),
            vert(64.0, 48.0, 1.2, 1.2, premul(128, 255, 192, 255)),
            vert(0.0, 48.0, -0.2, 1.2, premul(90, 90, 200, 180)),
        ];
        let mut canvas = Canvas::new(64, 48);
        canvas.px.fill(bg);
        let tex_ref = textures.map.get(&TextureId::Managed(1));
        for tri in [[0, 1, 2], [0, 2, 3]] {
            let v = tri.map(|i| &verts[i]);
            triangle(&mut canvas, tex_ref, v, 1.0, (0.0, 0.0), (0, 0, 64, 48));
        }
        assert!(canvas.px.iter().any(|&p| p != bg));
    }

    #[test]
    fn non_pow2_1x1_and_truncated_textures_are_safe() {
        let one = mk_tex(1, 1, vec![[100, 150, 200, 255]], true);
        assert_eq!(sample(&one, -5.0, 5.0), [100, 150, 200, 255]);
        assert_eq!(sample(&one, f32::NAN, 0.5), [100, 150, 200, 255]);

        let npot_lin = make_grad_texture(13, 17, true);
        let npot_near = make_grad_texture(13, 17, false);
        let verts = [
            vert(0.0, 0.0, -1.0, -1.0, egui::Color32::WHITE),
            vert(37.0, 0.0, 2.0, -1.0, egui::Color32::WHITE),
            vert(37.0, 29.0, 2.0, 2.0, egui::Color32::WHITE),
        ];
        let tri = [&verts[0], &verts[1], &verts[2]];
        for t in [&npot_lin, &npot_near] {
            let mut canvas = Canvas::new(37, 29);
            triangle(&mut canvas, Some(t), tri, 1.0, (0.0, 0.0), (0, 0, 37, 29));
        }

        let truncated = mk_tex(8, 8, vec![[255; 4]; 3], true);
        let mut canvas = Canvas::new(16, 16);
        let t = Some(&truncated);
        triangle(&mut canvas, t, tri, 1.0, (0.0, 0.0), (0, 0, 16, 16));
        assert!(canvas.px.iter().all(|&p| p == 0));
    }

    #[test]
    fn large_1280x720_and_1920x1080_quads_complete_cleanly() {
        let tex = make_grad_texture(256, 256, true);
        let mut textures = Textures::default();
        textures.map.insert(TextureId::Managed(1), tex);
        for (cw, ch) in [(1280usize, 720usize), (1920usize, 1080usize)] {
            let mut canvas = Canvas::new(cw, ch);
            let mut mesh = egui::Mesh::with_texture(TextureId::Managed(1));
            let (wf, hf) = (cw as f32, ch as f32);
            mesh.vertices = vec![
                vert(0.0, 0.0, 0.0, 0.0, egui::Color32::WHITE),
                vert(wf, 0.0, 1.0, 0.0, egui::Color32::WHITE),
                vert(wf, hf, 1.0, 1.0, egui::Color32::WHITE),
                vert(0.0, hf, 0.0, 1.0, egui::Color32::WHITE),
            ];
            mesh.indices = vec![0, 1, 2, 0, 2, 3];
            let prims = vec![ClippedPrimitive {
                clip_rect: egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(wf, hf)),
                primitive: Primitive::Mesh(mesh),
            }];
            textures.draw(&mut canvas, &prims, 1.0, (0.0, 0.0));
            assert_eq!(canvas.px.len(), cw * ch);
            assert!(canvas.px.iter().any(|&p| p != 0));
        }
    }
}

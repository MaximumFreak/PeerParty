//! Turning the overlay's frames into pixels quickly: a frame is drawn only where it
//! differs from the last one, over a kept copy of what never changes (the dimmed game
//! and the panel's background, whose lights are most of the drawing), and the pointer
//! moves without drawing anything else.
//!
//! A typical frame (the selection moving, a value changing) redraws two rows; the
//! pointer moving over nothing that reacts to it redraws only the pointer.

use eframe::egui::{self, Color32, Pos2, Rect, Shape, Stroke, Vec2, vec2};
use egui::epaint::ClippedShape;

use super::raster::{self, Canvas, Textures};
use crate::ui::theme::ACCENT_HI;

/// Hotspot offset (in points) inside the cached software cursor sprite, giving every
/// contextual cursor (pointing hand, crosshair, resize arrows, grab, default) room for
/// its outline and drop shadow without clipping.
const CURSOR_HOTSPOT_PT: f32 = 15.0;
const CURSOR_SIZE_PT: (f32, f32) = (34.0, 40.0);

pub struct Renderer {
    pub canvas: Canvas,
    pub textures: Textures,
    /// The dimmed game and the panel's background, at the canvas's size and scale.
    base: Canvas,
    base_key: Option<(usize, usize, u32)>,
    /// The last frame's shapes; None when the canvas needs drawing whole.
    shapes: Option<Vec<ClippedShape>>,
    /// The pointer, drawn once per (scale, icon), and what's under it on the canvas.
    sprite: Option<((u32, egui::CursorIcon), Canvas)>,
    under: Option<([usize; 4], Vec<u32>)>,
    /// True for full-screen shell/studio overlays that paint their own backdrop around a
    /// transparent Live Stage cutout (avoiding a 60% dark scrim over zoomed-out game panes).
    transparent_base: bool,
}

impl Default for Renderer {
    fn default() -> Renderer {
        Renderer {
            canvas: Canvas::new(0, 0),
            textures: Textures::default(),
            base: Canvas::new(0, 0),
            base_key: None,
            shapes: None,
            sprite: None,
            under: None,
            transparent_base: false,
        }
    }
}

impl Renderer {
    /// Creates a renderer whose cleared base layer is fully transparent (`Color32::TRANSPARENT`)
    /// so zoomed-out Layer 1 game panes shine through the Live Stage cutout un-dimmed.
    pub fn transparent() -> Renderer {
        Renderer { transparent_base: true, ..Renderer::default() }
    }
    /// The canvas holds something else now (or changed size): the next frame draws all
    /// of it.
    pub fn invalidate(&mut self) {
        self.shapes = None;
        self.under = None;
    }

    pub fn resize(&mut self, w: usize, h: usize) {
        if self.canvas.w != w || self.canvas.h != h {
            self.canvas.resize(w, h);
            self.invalidate();
        }
    }

    /// Whether the pointer is on the canvas.
    pub fn pointer_shown(&self) -> bool {
        self.under.is_some()
    }

    /// Takes the pointer off the canvas; adds where it was to `rects`.
    pub fn pointer_off(&mut self, rects: &mut Vec<[i32; 4]>) {
        if let Some(under) = self.under.take() {
            self.canvas.put(&under);
            let [x0, y0, x1, y1] = under.0;
            rects.push([x0 as i32, y0 as i32, x1 as i32, y1 as i32]);
        }
    }

    /// Draws a frame's output: only where it differs from the last frame. `background`
    /// gives the shapes that never change for a screen (in points). Adds what changed to
    /// `rects`. Take the pointer off first.
    pub fn draw(&mut self, ctx: &egui::Context, out: egui::FullOutput, background: impl FnOnce(egui::Rect) -> Vec<egui::Shape>, rects: &mut Vec<[i32; 4]>) {
        let (w, h) = (self.canvas.w, self.canvas.h);
        // A new font atlas moves every glyph: everything is drawn again.
        let atlas = out.textures_delta.set.values().flatten().any(|d| d.pos.is_none());
        self.textures.apply(out.textures_delta);
        let ppp = out.pixels_per_point;
        let shapes = raster::flatten(out.shapes);
        let key = (w, h, ppp.to_bits());
        if self.base_key != Some(key) {
            let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w as f32 / ppp, h as f32 / ppp));
            self.base.resize(w, h);
            self.base.clear(if self.transparent_base { egui::Color32::TRANSPARENT } else { egui::Color32::from_black_alpha(150) });
            let bg = background(screen).into_iter().map(|shape| raster::clipped(screen, shape)).collect();
            let prims = ctx.tessellate(bg, ppp);
            self.textures.draw(&mut self.base, &prims, ppp, (0.0, 0.0));
            self.base_key = Some(key);
            self.shapes = None;
        }
        let damage = match &self.shapes {
            Some(old) if !atlas => raster::damage(old, &shapes, ppp),
            _ => vec![[0, 0, w as i32, h as i32]],
        };
        if !damage.is_empty() {
            // Only the shapes that touch a changed part are drawn, and only there.
            let touching: Vec<ClippedShape> = shapes
                .iter()
                .filter(|s| {
                    let b = raster::shape_px(s, ppp);
                    damage.iter().any(|d| raster::overlaps(*d, b))
                })
                .cloned()
                .collect();
            let prims = ctx.tessellate(touching, ppp);
            for d in &damage {
                self.canvas.copy_rect(&self.base, *d);
                self.textures.draw_in(&mut self.canvas, &prims, ppp, (0.0, 0.0), *d);
            }
            rects.extend(damage);
        }
        self.shapes = Some(shapes);
    }

    /// Draws the pointer with its hotspot at `at` (points) using the requested contextual
    /// `icon`; adds the affected pixel rect to `rects`.
    pub fn pointer_on(&mut self, ctx: &egui::Context, at: egui::Pos2, ppp: f32, icon: egui::CursorIcon, rects: &mut Vec<[i32; 4]>) {
        if matches!(icon, egui::CursorIcon::None) {
            return;
        }
        let key = (ppp.to_bits(), icon);
        if self.sprite.as_ref().is_none_or(|(k, _)| *k != key) {
            self.sprite = Some((key, cursor_sprite(ctx, &mut self.textures, ppp, icon)));
        }
        let Some((_, sprite)) = &self.sprite else { return };
        let pad = (CURSOR_HOTSPOT_PT * ppp).round() as i32;
        let x = (at.x * ppp).round() as i32 - pad;
        let y = (at.y * ppp).round() as i32 - pad;
        let r = [x, y, x + sprite.w as i32, y + sprite.h as i32];
        let under = self.canvas.save(r);
        self.canvas.blend_in(sprite, x, y);
        self.under = Some(under);
        rects.push(r);
    }
}

fn push_double_arrows(out: &mut Vec<Shape>, center: Pos2, dirs: &[Vec2], half_len: f32, fill: Color32) {
    let shadow_off = vec2(1.1, 1.3);
    let shadow = Color32::from_rgba_unmultiplied(0, 0, 0, 140);
    let head_len = 4.6;
    let head_w = 3.6;
    let shaft_end = (half_len - head_len + 1.0).max(1.0);
    let tri = |dir: Vec2, sign: f32, off: Vec2| {
        let perp = vec2(-dir.y, dir.x);
        let tip = center + dir * (half_len * sign) + off;
        let base = center + dir * ((half_len - head_len) * sign) + off;
        vec![tip, base + perp * head_w, base - perp * head_w]
    };
    // Pass 1: all drop shadows so crossed axes never cast shadows over each other's fills.
    for &dir in dirs {
        let (a, b) = (center - dir * shaft_end, center + dir * shaft_end);
        out.push(Shape::line_segment([a + shadow_off, b + shadow_off], Stroke::new(3.8, shadow)));
        out.push(Shape::convex_polygon(tri(dir, 1.0, shadow_off), shadow, Stroke::NONE));
        out.push(Shape::convex_polygon(tri(dir, -1.0, shadow_off), shadow, Stroke::NONE));
    }
    // Pass 2: all black outlines and stroked arrowheads.
    for &dir in dirs {
        let (a, b) = (center - dir * shaft_end, center + dir * shaft_end);
        out.push(Shape::line_segment([a, b], Stroke::new(3.8, Color32::BLACK)));
        out.push(Shape::convex_polygon(tri(dir, 1.0, Vec2::ZERO), fill, Stroke::new(1.2, Color32::BLACK)));
        out.push(Shape::convex_polygon(tri(dir, -1.0, Vec2::ZERO), fill, Stroke::new(1.2, Color32::BLACK)));
    }
    // Pass 3: all inner shaft fills cleanly on top of the black outlines.
    for &dir in dirs {
        let (a, b) = (center - dir * shaft_end, center + dir * shaft_end);
        out.push(Shape::line_segment([a, b], Stroke::new(1.8, fill)));
    }
}

/// Shared contextual vector cursor geometry (used by both the GPU shell cursor and the
/// software-composited overlay cursor sprite). Returns an empty vec for `CursorIcon::None`.
pub(super) fn cursor_shapes(tip: Pos2, icon: egui::CursorIcon) -> Vec<Shape> {
    if matches!(icon, egui::CursorIcon::None) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(16);
    let shadow_off = vec2(1.2, 1.4);
    let shadow = Color32::from_rgba_unmultiplied(0, 0, 0, 140);
    match icon {
        egui::CursorIcon::PointingHand => {
            // Precision pointing hand with hotspot at the index fingertip (`tip`).
            let mut paint_hand = |off: Vec2, col: Color32, pad: f32| {
                let o = tip + off;
                // Index finger
                out.push(Shape::line_segment([o + vec2(0.0, 1.5), o + vec2(0.0, 10.5)], Stroke::new(3.6 + pad * 2.0, col)));
                out.push(Shape::circle_filled(o + vec2(0.0, 1.5), 1.8 + pad, col));
                // Curled fingers (middle, ring, pinky)
                out.push(Shape::circle_filled(o + vec2(3.1, 7.2), 1.65 + pad, col));
                out.push(Shape::circle_filled(o + vec2(5.8, 7.9), 1.55 + pad, col));
                out.push(Shape::circle_filled(o + vec2(8.1, 9.0), 1.4 + pad, col));
                // Palm
                let palm = Rect::from_min_max(o + vec2(-1.8 - pad, 7.4 - pad), o + vec2(9.4 + pad, 16.0 + pad));
                out.push(Shape::rect_filled(palm, 3.6 + pad, col));
                // Thumb
                out.push(Shape::line_segment([o + vec2(-1.4, 12.2), o + vec2(-4.4, 9.4)], Stroke::new(3.0 + pad * 2.0, col)));
                out.push(Shape::circle_filled(o + vec2(-4.4, 9.4), 1.5 + pad, col));
            };
            paint_hand(shadow_off, shadow, 1.2);
            paint_hand(Vec2::ZERO, Color32::BLACK, 1.2);
            paint_hand(Vec2::ZERO, Color32::WHITE, 0.0);
        }
        egui::CursorIcon::Text => {
            let mut paint_ibeam = |off: Vec2, col: Color32, w: f32, ext: f32| {
                let c = tip + off;
                out.push(Shape::line_segment([c + vec2(0.0, -7.5 - ext), c + vec2(0.0, 7.5 + ext)], Stroke::new(w, col)));
                out.push(Shape::line_segment([c + vec2(-3.5 - ext, -7.5), c + vec2(3.5 + ext, -7.5)], Stroke::new(w, col)));
                out.push(Shape::line_segment([c + vec2(-3.5 - ext, 7.5), c + vec2(3.5 + ext, 7.5)], Stroke::new(w, col)));
            };
            paint_ibeam(shadow_off, shadow, 3.4, 1.0);
            paint_ibeam(Vec2::ZERO, Color32::BLACK, 3.4, 1.0);
            paint_ibeam(Vec2::ZERO, Color32::WHITE, 1.4, 0.0);
        }
        egui::CursorIcon::Crosshair => {
            let mut paint_cross = |off: Vec2, col: Color32, w: f32, ext: f32| {
                let c = tip + off;
                for d in [vec2(1.0, 0.0), vec2(-1.0, 0.0), vec2(0.0, 1.0), vec2(0.0, -1.0)] {
                    out.push(Shape::line_segment([c + d * (3.5 - ext), c + d * (9.5 + ext)], Stroke::new(w, col)));
                }
            };
            paint_cross(shadow_off, shadow, 3.4, 1.0);
            paint_cross(Vec2::ZERO, Color32::BLACK, 3.4, 1.0);
            paint_cross(Vec2::ZERO, Color32::WHITE, 1.4, 0.0);
            out.push(Shape::circle_filled(tip, 2.2, Color32::BLACK));
            out.push(Shape::circle_filled(tip, 1.4, ACCENT_HI));
        }
        egui::CursorIcon::ResizeHorizontal | egui::CursorIcon::ResizeEast | egui::CursorIcon::ResizeWest | egui::CursorIcon::ResizeColumn => {
            push_double_arrows(&mut out, tip, &[vec2(1.0, 0.0)], 9.5, Color32::WHITE);
        }
        egui::CursorIcon::ResizeVertical | egui::CursorIcon::ResizeNorth | egui::CursorIcon::ResizeSouth | egui::CursorIcon::ResizeRow => {
            push_double_arrows(&mut out, tip, &[vec2(0.0, 1.0)], 9.5, Color32::WHITE);
        }
        egui::CursorIcon::ResizeNwSe | egui::CursorIcon::ResizeNorthWest | egui::CursorIcon::ResizeSouthEast => {
            let d = std::f32::consts::FRAC_1_SQRT_2;
            push_double_arrows(&mut out, tip, &[vec2(d, d)], 9.5, Color32::WHITE);
        }
        egui::CursorIcon::ResizeNeSw | egui::CursorIcon::ResizeNorthEast | egui::CursorIcon::ResizeSouthWest => {
            let d = std::f32::consts::FRAC_1_SQRT_2;
            push_double_arrows(&mut out, tip, &[vec2(d, -d)], 9.5, Color32::WHITE);
        }
        egui::CursorIcon::Grab | egui::CursorIcon::Move | egui::CursorIcon::AllScroll => {
            push_double_arrows(&mut out, tip, &[vec2(1.0, 0.0), vec2(0.0, 1.0)], 9.0, Color32::WHITE);
            out.push(Shape::circle_filled(tip, 2.0, Color32::WHITE));
        }
        egui::CursorIcon::Grabbing => {
            push_double_arrows(&mut out, tip, &[vec2(1.0, 0.0), vec2(0.0, 1.0)], 8.0, Color32::WHITE);
            out.push(Shape::circle_filled(tip, 3.2, Color32::BLACK));
            out.push(Shape::circle_filled(tip, 2.2, ACCENT_HI));
        }
        _ => {
            // Two convex parts so the arrow's notch stays sharp instead of being filled by a convex fan.
            let head = vec![tip, tip + vec2(0.0, 17.5), tip + vec2(5.0, 13.0), tip + vec2(12.5, 12.2)];
            let tail = vec![tip + vec2(4.4, 12.5), tip + vec2(7.6, 19.6), tip + vec2(10.3, 18.3), tip + vec2(7.1, 11.6)];
            out.push(Shape::convex_polygon(head.iter().map(|&v| v + shadow_off).collect(), shadow, Stroke::NONE));
            out.push(Shape::convex_polygon(tail.iter().map(|&v| v + shadow_off).collect(), shadow, Stroke::NONE));
            out.push(Shape::convex_polygon(tail, Color32::WHITE, Stroke::new(1.2, Color32::BLACK)));
            out.push(Shape::convex_polygon(head, Color32::WHITE, Stroke::new(1.4, Color32::BLACK)));
        }
    }
    out
}

/// The overlay's own pointer (the real cursor is held still while it shows), drawn once
/// per (scale, icon) with its hotspot at `(pad, pad)` pixels.
fn cursor_sprite(ctx: &egui::Context, textures: &mut Textures, ppp: f32, icon: egui::CursorIcon) -> Canvas {
    let pad = (CURSOR_HOTSPOT_PT * ppp).round() as i32;
    let at = Pos2::new(pad as f32 / ppp, pad as f32 / ppp);
    let size = ((CURSOR_SIZE_PT.0 * ppp).ceil() as usize, (CURSOR_SIZE_PT.1 * ppp).ceil() as usize);
    let clip = Rect::from_min_size(Pos2::ZERO, vec2(size.0 as f32 / ppp, size.1 as f32 / ppp));
    let shapes: Vec<ClippedShape> = cursor_shapes(at, icon).into_iter().map(|s| raster::clipped(clip, s)).collect();
    let prims = ctx.tessellate(shapes, ppp);
    let mut sprite = Canvas::new(size.0, size.1);
    textures.draw(&mut sprite, &prims, ppp, (0.0, 0.0));
    sprite
}

#[cfg(test)]
mod tests {
    use super::super::ui::{self, GameState, Nav, Overlay, Page};
    use super::*;
    use crate::ui::store::Prefs;

    fn state() -> GameState {
        GameState::from_json(&serde_json::json!({
            "t": "state",
            "me": {"id": "aa", "name": "Kim"},
            "peers": [
                {"id": "bb", "name": "Sam", "with_me": true, "ip": "192.168.1.20", "via": "lan"},
                {"id": "cc", "name": "Alex", "status": "In the menus", "ip": "192.168.1.31", "via": "lan"},
                {"id": "dd", "name": "Pat", "via": "room"}
            ],
            "pending": [{"id": 3, "from": "cc", "name": "Alex", "kind": "invited you"}],
            "can_invite": true,
            "lan_unreachable": 0,
            "sdks": ["Eos"],
            "internet": [{"mode": "room", "online": true, "nat": "hole-punch friendly", "peers": [{"name": "Pat", "rtt_ms": 23}]}]
        }))
    }

    /// One step of input for the overlay.
    enum Step {
        Nav(Nav),
        Move(egui::Pos2),
    }

    /// A run of frames drawn the fast way (only what changed, the pointer on its own)
    /// gives the same pixels as drawing each frame whole, and the fast frames are fast.
    #[test]
    fn partial_frames_match_whole_ones() {
        crate::ui::theme::set_effects(true);
        let (w, h, ppp) = (2560usize, 1440usize, 1.6f32);
        let ctx = egui::Context::default();
        crate::ui::theme::install_fonts(&ctx);
        ctx.set_pixels_per_point(ppp);
        let whole_ctx = egui::Context::default();
        crate::ui::theme::install_fonts(&whole_ctx);
        whole_ctx.set_pixels_per_point(ppp);
        let mut fast = Renderer::default();
        fast.resize(w, h);
        let mut whole = Renderer::default();
        whole.resize(w, h);
        let mut o = Overlay::new("Sample Game".into());
        o.state = state();
        o.paints_background = false;
        o.open(Page::Players, false);
        let mut o2 = Overlay::new("Sample Game".into());
        o2.state = state();
        o2.paints_background = false;
        o2.open(Page::Players, false);
        let (mut prefs, mut prefs2) = (Prefs::default(), Prefs::default());
        let screen = egui::vec2(w as f32 / ppp, h as f32 / ppp);
        let down = Nav { down: true, ..Nav::default() };
        let mut steps = vec![Step::Nav(Nav::default()), Step::Nav(Nav::default())];
        for _ in 0..3 {
            steps.push(Step::Nav(down));
        }
        steps.push(Step::Move(egui::pos2(screen.x * 0.5, screen.y * 0.45)));
        steps.push(Step::Move(egui::pos2(screen.x * 0.5 + 3.0, screen.y * 0.45 + 2.0)));
        steps.push(Step::Move(egui::pos2(screen.x * 0.5, screen.y * 0.62)));
        steps.push(Step::Nav(Nav { next_tab: true, ..Nav::default() }));
        steps.push(Step::Nav(down));
        steps.push(Step::Nav(Nav { next_tab: true, ..Nav::default() }));
        steps.push(Step::Nav(Nav { next_tab: true, ..Nav::default() }));
        for _ in 0..4 {
            steps.push(Step::Nav(down));
        }
        // The controller-button pictures, round and back.
        for _ in 0..4 {
            steps.push(Step::Nav(Nav { right: true, ..Nav::default() }));
        }
        steps.push(Step::Nav(Nav { up: true, ..Nav::default() }));
        steps.push(Step::Nav(Nav { select: true, ..Nav::default() }));
        let mut cursor: Option<egui::Pos2> = None;
        let mut slowest = std::time::Duration::ZERO;
        let mut total = std::time::Duration::ZERO;
        for (i, step) in steps.iter().enumerate() {
            let (nav, events) = match step {
                Step::Nav(n) => (*n, vec![]),
                Step::Move(p) => {
                    cursor = Some(*p);
                    (Nav::default(), vec![egui::Event::PointerMoved(*p)])
                }
            };
            let input = |events: Vec<egui::Event>| egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, screen)),
                time: Some(i as f64 * 0.1),
                events,
                ..Default::default()
            };
            let t = std::time::Instant::now();
            let mut rects = Vec::new();
            fast.pointer_off(&mut rects);
            let mut cmds = Vec::new();
            let out = ctx.run_ui(input(events.clone()), |ui| o.frame(ui, nav, &mut prefs, &mut cmds));
            let icon = out.platform_output.cursor_icon;
            fast.draw(&ctx, out, |s| ui::background(ui::panel_rect(s)), &mut rects);
            if let Some(c) = cursor {
                fast.pointer_on(&ctx, c, ppp, icon, &mut rects);
            }
            let took = t.elapsed();
            if i >= 2 {
                slowest = slowest.max(took);
                total += took;
            }
            // The same frame, drawn whole.
            whole.invalidate();
            let mut cmds = Vec::new();
            let out = whole_ctx.run_ui(input(events), |ui| o2.frame(ui, nav, &mut prefs2, &mut cmds));
            let icon2 = out.platform_output.cursor_icon;
            let mut r2 = Vec::new();
            whole.draw(&whole_ctx, out, |s| ui::background(ui::panel_rect(s)), &mut r2);
            if let Some(c) = cursor {
                whole.pointer_on(&whole_ctx, c, ppp, icon2, &mut r2);
            }
            assert_eq!(o.page, o2.page, "step {i}");
            let differ = fast.canvas.px.iter().zip(&whole.canvas.px).filter(|(a, b)| a != b).count();
            if differ > 0 {
                if let Some(d) = std::env::var_os("PEERPARTY_PREVIEW_DIR") {
                    for (name, c) in [("fast", &fast.canvas), ("whole", &whole.canvas)] {
                        let rgba: Vec<u8> = c.px.iter().flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, *p as u8, 255]).collect();
                        image::RgbaImage::from_raw(w as u32, h as u32, rgba).unwrap().save(std::path::Path::new(&d).join(format!("render-{name}.png"))).unwrap();
                    }
                }
            }
            assert_eq!(differ, 0, "step {i}: {differ} pixels differ from drawing the frame whole");
            eprintln!("step {i}: {took:?}, {} rects", rects.len());
        }
        eprintln!("slowest {slowest:?}, mean {:?}", total / (steps.len() as u32 - 2));
    }

    #[test]
    fn pointer_on_renders_contextual_icons_and_skips_none() {
        let ctx = egui::Context::default();
        crate::ui::theme::install_fonts(&ctx);
        ctx.run_ui(egui::RawInput::default(), |_| {}).textures_delta.clear();
        let mut r = Renderer::default();
        r.resize(160, 120);
        let mut rects = Vec::new();
        r.pointer_on(&ctx, Pos2::new(60.0, 50.0), 1.0, egui::CursorIcon::None, &mut rects);
        assert!(!r.pointer_shown() && rects.is_empty(), "CursorIcon::None should not draw");
        for icon in [egui::CursorIcon::PointingHand, egui::CursorIcon::ResizeHorizontal, egui::CursorIcon::Grabbing] {
            r.pointer_off(&mut rects);
            rects.clear();
            r.pointer_on(&ctx, Pos2::new(60.0, 50.0), 1.25, icon, &mut rects);
            assert!(r.pointer_shown() && rects.len() == 1, "{icon:?} should blit a cursor sprite");
        }
    }

    #[test]
    fn transparent_renderer_leaves_unpainted_stage_cutout_clear() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let out = ctx.run_ui(egui::RawInput::default(), |_| {});
        let mut t = Renderer::transparent();
        t.resize(16, 16);
        let mut rects = Vec::new();
        t.draw(&ctx, out, |_| Vec::new(), &mut rects);
        assert!(t.canvas.px.iter().all(|&px| (px >> 24) == 0), "transparent renderer must leave unpainted pixels at alpha=0");

        let out2 = ctx.run_ui(egui::RawInput::default(), |_| {});
        let mut d = Renderer::default();
        d.resize(16, 16);
        rects.clear();
        d.draw(&ctx, out2, |_| Vec::new(), &mut rects);
        assert!(d.canvas.px.iter().all(|&px| (px >> 24) == 150), "default renderer keeps alpha=150 dimming scrim");
    }
}

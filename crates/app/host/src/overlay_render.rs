//! Drawing the overlay and its corner notifications: the egui contexts, the software
//! canvas and its dirty rectangles (render.rs, raster.rs), and where a frame goes, into
//! the game's own frames (the copy's frame block) or a layered window over the game.

use std::time::{Duration, Instant};

use eframe::egui;

use peerparty_display::desktop::Rect;
use peerparty_gfx::gpu_egui::EguiLayer;
use peerparty_gfx::raster;
use peerparty_overlay::{Cmd, Nav, Overlay};

use super::instance::InstanceConn;
use super::{render, window};

/// The shortest time between two overlay frames (a mouse reports hundreds of moves a
/// second; each frame takes them all).
pub use peerparty_ui_kit::shared::{FRAME_GAP, scale_for};

pub struct OverlayRenderer {
    pub ctx: egui::Context,
    pub toast_ctx: egui::Context,
    /// The overlay's canvas and how it's drawn (render.rs).
    pub render: render::Renderer,
    toast_textures: raster::Textures,
    toast_canvas: raster::Canvas,
    window: Option<window::Layered>,
    toast_window: Option<window::Layered>,
    /// The fonts are loaded into both contexts (the first time anything is drawn: a
    /// game whose overlay never shows never reads them).
    fonts: bool,
    pub ppp: f32,
    /// When the last frame was drawn (frames are at most this often: `FRAME_GAP`).
    pub last_frame: Instant,
    /// Something changed: the next tick draws a frame.
    pub dirty: bool,
    /// Last contextual cursor icon requested by egui for this pane's overlay.
    pub cursor_icon: egui::CursorIcon,
    /// What the notifications last drawn showed, and where: drawn again only when it
    /// changes (or they were hidden meanwhile), not every tick.
    toast_key: Option<ToastKey>,
    /// Cached pixel origin `(x0, y0)` of `toast_canvas` from the last
    /// `rasterize_toast_for_pane` render so cache hits skip egui/rasterization.
    #[cfg(any(unix, test))]
    toast_origin: (i32, i32),
    /// Canonical CPU texture cache for GPU Layer 2 compositing so switching between
    /// Compact Overlay, Full Shell, or monitors always syncs the font atlas cleanly.
    pub(crate) gpu_tex_cache: peerparty_gfx::gpu_egui::EguiTextureCache,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ToastTarget {
    Window,
    InGame,
    #[cfg(windows)]
    Compositor,
    #[cfg(any(unix, test))]
    PaneCanvas,
}

#[derive(Clone, Debug, PartialEq)]
struct ToastKey {
    toasts: Vec<(String, String)>,
    rect: (i32, i32, i32, i32),
    size: (u32, u32),
    ppp: u32,
    target: ToastTarget,
}

/// Parameters for [`OverlayRenderer::toasts`].
pub struct ToastDrawArgs<'a> {
    pub inst: &'a mut InstanceConn,
    pub overlay: &'a mut Overlay,
    pub ingame: bool,
    pub r: Rect,
    pub frames: Option<(u32, u32)>,
    pub overlay_scale: f32,
    pub time: f64,
}

/// Parameters for [`OverlayRenderer::draw_gpu`].
pub struct GpuOverlayDrawArgs<'a> {
    pub overlay: &'a mut Overlay,
    pub pane_rect: [f32; 4],
    pub monitor_size: [u32; 2],
    pub scale: f32,
    pub time: f64,
    pub nav: Nav,
    pub events: Vec<egui::Event>,
    pub cursor: Option<egui::Pos2>,
    pub prefs: &'a mut peerparty_rt::store::Prefs,
    pub cmds: &'a mut Vec<Cmd>,
}

impl OverlayRenderer {
    pub fn new() -> OverlayRenderer {
        OverlayRenderer {
            ctx: egui::Context::default(),
            toast_ctx: egui::Context::default(),
            render: render::Renderer::default(),
            toast_textures: raster::Textures::default(),
            toast_canvas: raster::Canvas::new(0, 0),
            window: None,
            toast_window: None,
            fonts: false,
            ppp: 1.0,
            last_frame: Instant::now(),
            dirty: true,
            cursor_icon: egui::CursorIcon::Default,
            toast_key: None,
            #[cfg(any(unix, test))]
            toast_origin: (0, 0),
            gpu_tex_cache: peerparty_gfx::gpu_egui::EguiTextureCache::default(),
        }
    }

    /// Loads the interface fonts the first time the overlay or a notification draws.
    pub fn fonts(&mut self) {
        if !self.fonts {
            self.fonts = true;
            peerparty_ui_kit::theme::install_fonts(&self.ctx);
            peerparty_ui_kit::theme::install_fonts(&self.toast_ctx);
        }
    }

    /// The canvas's size in points.
    pub fn screen_points(&self) -> egui::Vec2 {
        egui::vec2(
            self.render.canvas.w as f32 / self.ppp,
            self.render.canvas.h as f32 / self.ppp,
        )
    }

    /// The canvas fits a game `w` by `h` at scale `ppp`: resized (and redrawn whole) when
    /// it didn't.
    pub fn fit(&mut self, w: usize, h: usize, ppp: f32) {
        if (ppp - self.ppp).abs() > 0.001 || self.render.canvas.w != w || self.render.canvas.h != h
        {
            self.ppp = ppp;
            self.render.resize(w, h);
            self.render.invalidate();
            self.dirty = true;
        }
    }

    /// The overlay closed: its window goes.
    pub fn hide_window(&mut self) {
        if let Some(w) = self.window.as_mut() {
            w.hide();
        }
    }

    pub fn hide_toast_window(&mut self) {
        self.toast_key = None;
        if let Some(w) = self.toast_window.as_mut() {
            w.hide();
        }
    }

    /// Shows the canvas: inside the game's frames when `ingame` (and the copy has a frame
    /// block), else in a window over it at (`x`, `y`). `dirty` is what changed.
    pub fn present(
        &mut self,
        inst: &mut InstanceConn,
        overlay: &Overlay,
        ingame: bool,
        x: i32,
        y: i32,
        dirty: &[[i32; 4]],
    ) {
        if ingame {
            inst.frame_for(self.render.canvas.w * self.render.canvas.h);
            if let Some(f) = inst.frame.as_mut() {
                let panel = overlay.panel_px(self.ppp);
                let rects = panel.as_slice();
                f.write(&self.render.canvas, 0, 0, true, rects, Some(dirty));
                self.hide_window();
                inst.unseen.handed(inst.ingame, Instant::now());
                return;
            }
        }
        if self.window.is_none() {
            self.window = window::Layered::new();
        }
        if let Some(w) = self.window.as_mut() {
            w.present(&self.render.canvas, x, y, dirty);
        }
    }

    /// Draws the corner notifications over the copy at `args.r` (its pane, or its window;
    /// `time`: seconds since the session started): inside its frames when `ingame` (the
    /// whole canvas, mostly clear, `frames` big when their size is known), else in a
    /// small window of their own. Only drawn again when what they show changed.
    pub fn toasts(&mut self, args: ToastDrawArgs<'_>) {
        let ToastDrawArgs {
            inst,
            overlay,
            ingame,
            r,
            frames,
            overlay_scale,
            time,
        } = args;
        self.fonts();
        let pane = (
            u32::try_from(r.right - r.left).unwrap_or(0),
            u32::try_from(r.bottom - r.top).unwrap_or(0),
        );
        let inside = ingame && {
            let (fw, fh) = frames.unwrap_or(pane);
            inst.frame_for(fw as usize * fh as usize);
            inst.frame.is_some()
        };
        let size = if inside { frames.unwrap_or(pane) } else { pane };
        let (w, h) = (size.0 as f32, size.1 as f32);
        let ppp = scale_for(h, overlay_scale);
        let target = if inside {
            ToastTarget::InGame
        } else {
            ToastTarget::Window
        };
        let key = ToastKey {
            toasts: overlay.toast_list(),
            rect: (r.left, r.top, r.right, r.bottom),
            size,
            ppp: (ppp * 1000.0) as u32,
            target,
        };
        if self.toast_key.as_ref() == Some(&key) {
            return;
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w / ppp, h / ppp),
            )),
            time: Some(time),
            ..Default::default()
        };
        self.toast_ctx.set_pixels_per_point(ppp);
        let mut area = None;
        let out = self
            .toast_ctx
            .run_ui(input, |ui| area = overlay.toasts_frame(ui));
        self.toast_textures.apply(out.textures_delta);
        let Some(area) = area else {
            self.hide_toast_window();
            return;
        };
        let prims = self.toast_ctx.tessellate(out.shapes, out.pixels_per_point);
        let x0 = (area.min.x * ppp).floor().max(0.0);
        let y0 = (area.min.y * ppp).floor().max(0.0);
        let cw = ((area.max.x * ppp).ceil() - x0).max(1.0) as usize;
        let ch = ((area.max.y * ppp).ceil() - y0).max(1.0) as usize;
        if inside {
            // Inside the game: the full-size canvas, mostly clear. A window of theirs
            // from before (drawing changed to inside) goes.
            self.hide_toast_window();
            self.toast_key = Some(key);
            self.render.resize(w as usize, h as usize);
            self.render.invalidate();
            let canvas = &mut self.render.canvas;
            canvas.clear(egui::Color32::TRANSPARENT);
            self.toast_textures
                .draw(canvas, &prims, out.pixels_per_point, (0.0, 0.0));
            let rect = [x0 as u32, y0 as u32, cw as u32, ch as u32];
            if let Some(f) = inst.frame.as_mut() {
                f.write(&self.render.canvas, 0, 0, true, &[rect], None);
            }
            return;
        }
        self.toast_canvas.resize(cw, ch);
        self.toast_canvas.clear(egui::Color32::TRANSPARENT);
        self.toast_textures.draw(
            &mut self.toast_canvas,
            &prims,
            out.pixels_per_point,
            (x0, y0),
        );
        if self.toast_window.is_none() {
            self.toast_window = window::Layered::new();
        }
        if let Some(win) = self.toast_window.as_mut() {
            let all = [0, 0, self.toast_canvas.w as i32, self.toast_canvas.h as i32];
            win.present(
                &self.toast_canvas,
                r.left + x0 as i32,
                r.top + y0 as i32,
                &[all],
            );
            self.toast_key = Some(key);
        }
    }

    /// Rasterizes corner notifications for pane `r` into a premultiplied BGRA8 bitmap for
    /// the GPU compositor to draw inside the pane in Layer 1 (under Shell UI). Returns
    /// `None` when nothing changed, `Some(None)` when toasts cleared, or `Some(Some(bmp))`.
    #[cfg(windows)]
    pub fn toasts_compositor(
        &mut self,
        overlay: &mut Overlay,
        r: Rect,
        overlay_scale: f32,
        time: f64,
    ) -> Option<Option<std::sync::Arc<super::gpu::PaneToast>>> {
        self.fonts();
        if let Some(w) = self.toast_window.as_mut() {
            w.hide();
        }
        let pane = (
            u32::try_from(r.right - r.left).unwrap_or(0),
            u32::try_from(r.bottom - r.top).unwrap_or(0),
        );
        if pane.0 == 0 || pane.1 == 0 {
            return self.toast_key.take().map(|_| None);
        }
        let (w, h) = (pane.0 as f32, pane.1 as f32);
        let ppp = scale_for(h, overlay_scale);
        let key = ToastKey {
            toasts: overlay.toast_list(),
            rect: (0, 0, pane.0 as i32, pane.1 as i32),
            size: pane,
            ppp: (ppp * 1000.0) as u32,
            target: ToastTarget::Compositor,
        };
        if self.toast_key.as_ref() == Some(&key) {
            return None;
        }
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(w / ppp, h / ppp),
            )),
            time: Some(time),
            ..Default::default()
        };
        self.toast_ctx.set_pixels_per_point(ppp);
        let mut area = None;
        let out = self
            .toast_ctx
            .run_ui(input, |ui| area = overlay.toasts_frame(ui));
        self.toast_textures.apply(out.textures_delta);
        let Some(area) = area else {
            self.toast_key = None;
            return Some(None);
        };
        let prims = self.toast_ctx.tessellate(out.shapes, out.pixels_per_point);
        let x0 = (area.min.x * ppp).floor().max(0.0);
        let y0 = (area.min.y * ppp).floor().max(0.0);
        let cw = ((area.max.x * ppp).ceil() - x0).max(1.0) as usize;
        let ch = ((area.max.y * ppp).ceil() - y0).max(1.0) as usize;
        self.toast_canvas.resize(cw, ch);
        self.toast_canvas.clear(egui::Color32::TRANSPARENT);
        self.toast_textures.draw(
            &mut self.toast_canvas,
            &prims,
            out.pixels_per_point,
            (x0, y0),
        );
        let mut bgra = Vec::with_capacity(self.toast_canvas.px.len() * 4);
        for &px in &self.toast_canvas.px {
            bgra.extend_from_slice(&px.to_le_bytes());
        }
        self.toast_key = Some(key);
        Some(Some(std::sync::Arc::new(super::gpu::PaneToast {
            x: x0 as i32,
            y: y0 as i32,
            width: cw as u32,
            height: ch as u32,
            bgra,
        })))
    }

    /// Rasterizes corner notifications for a pane into `self.toast_canvas` using the
    /// dedicated `toast_ctx` and `toast_textures`, returning `(x0, y0, &canvas)` when any
    /// toast is visible. Keeping CPU toast rendering on `toast_ctx` avoids consuming
    /// `self.ctx`'s font-atlas `TexturesDelta` before GPU overlay rendering runs.
    /// Caches the rendered canvas and origin keyed by `ToastKey` so unchanged frames skip
    /// egui layout, tessellation, and software rasterization.
    #[cfg(any(unix, test))]
    pub(crate) fn rasterize_toast_for_pane(
        &mut self,
        overlay: &mut Overlay,
        width: u32,
        height: u32,
        overlay_scale: f32,
        time: f64,
    ) -> Option<(i32, i32, &raster::Canvas)> {
        if width == 0 || height == 0 {
            self.toast_key = None;
            return None;
        }
        let toasts = overlay.toast_list();
        if toasts.is_empty() {
            self.toast_key = None;
            return None;
        }
        let (w, h) = (width as f32, height as f32);
        let ppp = scale_for(h, overlay_scale);
        let key = ToastKey {
            toasts,
            rect: (0, 0, width as i32, height as i32),
            size: (width, height),
            ppp: (ppp * 1000.0) as u32,
            target: ToastTarget::PaneCanvas,
        };
        if self.toast_key.as_ref() == Some(&key) {
            return Some((self.toast_origin.0, self.toast_origin.1, &self.toast_canvas));
        }
        self.fonts();
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w / ppp, h / ppp));
        let input = egui::RawInput {
            screen_rect: Some(screen),
            time: Some(time),
            ..Default::default()
        };
        self.toast_ctx.set_pixels_per_point(ppp);
        let mut area = None;
        let out = self.toast_ctx.run_ui(input, |ui| {
            let mut pane_ui = ui.new_child(egui::UiBuilder::new().max_rect(screen));
            area = overlay.toasts_frame(&mut pane_ui);
        });
        self.toast_textures.apply(out.textures_delta);
        let Some(area) = area else {
            self.toast_key = None;
            return None;
        };
        let prims = self.toast_ctx.tessellate(out.shapes, out.pixels_per_point);
        let x0 = (area.min.x * ppp).floor().max(0.0);
        let y0 = (area.min.y * ppp).floor().max(0.0);
        let cw = ((area.max.x * ppp).ceil() - x0).max(1.0) as usize;
        let ch = ((area.max.y * ppp).ceil() - y0).max(1.0) as usize;
        self.toast_canvas.resize(cw, ch);
        self.toast_canvas.clear(egui::Color32::TRANSPARENT);
        self.toast_textures.draw(
            &mut self.toast_canvas,
            &prims,
            out.pixels_per_point,
            (x0, y0),
        );
        self.toast_origin = (x0 as i32, y0 as i32);
        self.toast_key = Some(key);
        Some((self.toast_origin.0, self.toast_origin.1, &self.toast_canvas))
    }

    /// Renders `overlay` directly for GPU Layer 2 compositing (zero CPU rasterization,
    /// zero `window::Layered`), strictly scoped to `pane_rect` (`[x, y, w, h]` in physical
    /// pixels relative to the monitor of `monitor_size = [mon_w, mon_h]`).
    ///
    /// Paints a subtle localized scrim *only* over `pane_rect` so other panes on the same
    /// monitor stay completely un-dimmed, centers and clamps the compact overlay panel
    /// inside `pane_rect`, and returns `(EguiLayer, TexturesDelta)` for `D3d11Egui`.
    pub fn draw_gpu(
        &mut self,
        args: GpuOverlayDrawArgs<'_>,
    ) -> Option<(EguiLayer, egui::TexturesDelta)> {
        let GpuOverlayDrawArgs {
            overlay,
            pane_rect,
            monitor_size,
            scale,
            time,
            nav,
            events,
            cursor,
            prefs,
            cmds,
        } = args;
        if monitor_size[0] == 0
            || monitor_size[1] == 0
            || pane_rect[2] <= 0.0
            || pane_rect[3] <= 0.0
        {
            return None;
        }
        self.fonts();
        self.hide_window();
        let ppp = scale.clamp(0.5, 4.0);
        self.ppp = ppp;
        self.last_frame = Instant::now();
        let mon_rect = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(monitor_size[0] as f32 / ppp, monitor_size[1] as f32 / ppp),
        );
        let pane_pt = egui::Rect::from_min_size(
            egui::pos2(pane_rect[0] / ppp, pane_rect[1] / ppp),
            egui::vec2(pane_rect[2] / ppp, pane_rect[3] / ppp),
        )
        .intersect(mon_rect);
        if !pane_pt.is_positive() {
            return None;
        }
        let mut raw = egui::RawInput {
            screen_rect: Some(mon_rect),
            time: Some(time),
            focused: true,
            events,
            ..Default::default()
        };
        raw.viewports
            .entry(egui::ViewportId::ROOT)
            .or_default()
            .native_pixels_per_point = Some(ppp);
        self.ctx.set_pixels_per_point(ppp);
        overlay.paints_background = true;
        let out = self.ctx.run_ui(raw, |ui| {
            // Localized scrim strictly inside this pane (never dimming neighbouring panes).
            let scrim_painter = ui.painter().with_clip_rect(pane_pt);
            scrim_painter.rect_filled(pane_pt, 0.0, egui::Color32::from_black_alpha(145));
            let mut pane_ui = ui.new_child(egui::UiBuilder::new().max_rect(pane_pt));
            pane_ui.set_clip_rect(pane_pt);
            overlay.frame(&mut pane_ui, nav, prefs, cmds);
            if let Some(tip) = cursor {
                let icon = ui.ctx().output(|o| o.cursor_icon);
                let shapes = render::cursor_shapes(tip, icon);
                if !shapes.is_empty() {
                    let p = ui
                        .ctx()
                        .layer_painter(egui::LayerId::new(
                            egui::Order::Debug,
                            egui::Id::unique("overlay-gpu-cursor"),
                        ))
                        .with_clip_rect(pane_pt);
                    p.extend(shapes);
                }
            }
        });
        self.cursor_icon = out.platform_output.cursor_icon;
        self.dirty = out
            .viewport_output
            .values()
            .any(|v| v.repaint_delay < Duration::from_millis(100));
        let shapes = self.ctx.tessellate(out.shapes, ppp);
        let layer = EguiLayer {
            shapes,
            pixels_per_point: ppp,
        };
        Some((layer, out.textures_delta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scale_follows_the_games_height() {
        assert_eq!(scale_for(900.0, 1.0), 1.0);
        assert_eq!(scale_for(2160.0, 1.0), 2.4, "4K");
        assert_eq!(scale_for(400.0, 1.0), 0.8, "never smaller than 0.8");
        assert_eq!(scale_for(9000.0, 1.0), 3.0, "nor bigger than 3");
        assert_eq!(scale_for(1800.0, 1.25), 2.5, "the player's own on top");
    }

    /// A new size or scale redraws the canvas whole; the same one doesn't.
    #[test]
    fn the_canvas_fits_the_game() {
        let mut r = OverlayRenderer::new();
        r.dirty = false;
        r.fit(1920, 1080, 1.2);
        assert!(r.dirty);
        assert_eq!(
            (r.render.canvas.w, r.render.canvas.h, r.ppp),
            (1920, 1080, 1.2)
        );
        let points = r.screen_points();
        assert!(
            (points.x - 1600.0).abs() < 0.01 && (points.y - 900.0).abs() < 0.01,
            "{points:?}"
        );
        r.dirty = false;
        r.fit(1920, 1080, 1.2);
        assert!(!r.dirty, "nothing changed");
    }

    #[cfg(windows)]
    #[test]
    fn compositor_toasts_cache_and_clear() {
        let mut r = OverlayRenderer::new();
        let mut ov = Overlay::new("Game".into());
        let rect = Rect {
            left: 0,
            top: 0,
            right: 960,
            bottom: 1080,
        };
        ov.toast("Xbox Controller connected", "Assigned to Player 1");
        let first = r.toasts_compositor(&mut ov, rect, 1.0, 1.0);
        let bmp = first
            .expect("first render produces update")
            .expect("bitmap present");
        assert!(bmp.width > 0 && bmp.height > 0);
        assert_eq!(bmp.bgra.len(), (bmp.width * bmp.height * 4) as usize);
        assert!(bmp.x >= 0 && bmp.y >= 0);
        assert!(
            r.toasts_compositor(&mut ov, rect, 1.0, 1.1).is_none(),
            "unchanged toast is cached"
        );
        ov.toasts.clear();
        let cleared = r.toasts_compositor(&mut ov, rect, 1.0, 1.2);
        assert!(
            matches!(cleared, Some(None)),
            "clearing toasts emits Some(None)"
        );
    }

    #[test]
    fn draw_gpu_renders_localized_layer_strictly_inside_pane_rect() {
        let mut r = OverlayRenderer::new();
        let mut ov = Overlay::new("Sample Game".into());
        ov.can_open_full_menu = true;
        ov.monitor_label = Some("M2".into());
        ov.fps = Some(60.0);
        ov.frame_ms = Some(16.6);
        let mut prefs = peerparty_rt::store::Prefs::default();
        let mut cmds = Vec::new();
        let pane_rect = [960.0, 0.0, 960.0, 1080.0];
        let (layer, mut delta) = r
            .draw_gpu(GpuOverlayDrawArgs {
                overlay: &mut ov,
                pane_rect,
                monitor_size: [1920, 1080],
                scale: 1.0,
                time: 1.0,
                nav: Nav::default(),
                events: Vec::new(),
                cursor: None,
                prefs: &mut prefs,
                cmds: &mut cmds,
            })
            .expect("valid pane produces GPU EguiLayer");
        delta.clear();
        assert!(
            !layer.shapes.is_empty(),
            "GPU layer contains tessellated shapes"
        );
        assert!((layer.pixels_per_point - 1.0).abs() < 0.001);
        for clipped in &layer.shapes {
            assert!(
                clipped.clip_rect.min.x >= 959.5,
                "clip rect must not bleed left of pane: {:?}",
                clipped.clip_rect
            );
            assert!(
                clipped.clip_rect.max.x <= 1920.5,
                "clip rect must not bleed right of pane: {:?}",
                clipped.clip_rect
            );
        }
        assert!(
            r.draw_gpu(GpuOverlayDrawArgs {
                overlay: &mut ov,
                pane_rect: [0.0, 0.0, 0.0, 1080.0],
                monitor_size: [1920, 1080],
                scale: 1.0,
                time: 1.0,
                nav: Nav::default(),
                events: Vec::new(),
                cursor: None,
                prefs: &mut prefs,
                cmds: &mut cmds,
            })
            .is_none(),
            "empty pane returns None"
        );
    }

    #[test]
    fn cpu_toast_rasterization_does_not_consume_gpu_overlay_font_atlas() {
        let mut r = OverlayRenderer::new();
        let mut ov = Overlay::new("Sample Game".into());
        ov.toast("Controller connected", "Assigned to Player 1");
        let (ox, oy, canvas) = r
            .rasterize_toast_for_pane(&mut ov, 960, 1080, 1.0, 1.0)
            .expect("visible toast rasterizes to canvas");
        assert!(ox >= 0 && oy >= 0 && canvas.w > 0 && canvas.h > 0);
        let mut prefs = peerparty_rt::store::Prefs::default();
        let mut cmds = Vec::new();
        let (_, mut delta) = r
            .draw_gpu(GpuOverlayDrawArgs {
                overlay: &mut ov,
                pane_rect: [0.0, 0.0, 960.0, 1080.0],
                monitor_size: [1920, 1080],
                scale: 1.0,
                time: 2.0,
                nav: Nav::default(),
                events: Vec::new(),
                cursor: None,
                prefs: &mut prefs,
                cmds: &mut cmds,
            })
            .expect("GPU overlay renders after CPU toast");
        let has_font_atlas = delta
            .set
            .iter()
            .any(|(id, _)| *id == egui::TextureId::default());
        delta.clear();
        assert!(
            has_font_atlas,
            "first draw_gpu after CPU toast must still emit the font atlas texture delta"
        );
    }

    #[test]
    fn rasterize_toast_caches_steady_state_and_skips_redraw() {
        let mut r = OverlayRenderer::new();
        let mut ov = Overlay::new("Sample Game".into());
        ov.toast("Controller connected", "Assigned to Player 1");
        let (ox1, oy1, w1, h1) = {
            let (ox, oy, c) = r
                .rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.0)
                .expect("first render produces toast canvas");
            (ox, oy, c.w, c.h)
        };
        assert!(ox1 >= 0 && oy1 >= 0 && w1 > 0 && h1 > 0);
        // Mark a sentinel pixel to prove a cache hit returns the existing canvas without
        // clearing or re-rasterizing.
        let sentinel = 0xDEADBEEF_u32;
        r.toast_canvas.px[0] = sentinel;
        let (ox2, oy2, c2) = r
            .rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.5)
            .expect("cached render returns toast canvas");
        assert_eq!((ox2, oy2, c2.w, c2.h), (ox1, oy1, w1, h1));
        assert_eq!(
            c2.px[0], sentinel,
            "steady-state cache hit must skip clear/draw"
        );
    }

    #[test]
    fn rasterize_toast_lifecycle_transitions_and_expiry() {
        let mut r = OverlayRenderer::new();
        let mut ov = Overlay::new("Sample Game".into());
        assert!(
            r.rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.0)
                .is_none(),
            "empty toast list returns None"
        );
        assert!(r.toast_key.is_none());

        ov.toast("Controller connected", "Assigned to Player 1");
        let (ox1, oy1) = {
            let (ox, oy, c) = r
                .rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.0)
                .expect("added toast rasterizes");
            assert!(c.w > 0 && c.h > 0);
            (ox, oy)
        };
        assert!(r.toast_key.is_some());

        // Changing toast content must invalidate the cache and overwrite a sentinel pixel.
        let sentinel = 0xCAFEBABE_u32;
        r.toast_canvas.px[0] = sentinel;
        ov.toasts.clear();
        ov.toast("Controller disconnected", "Player 1 left");
        let (_, _, c_changed) = r
            .rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.2)
            .expect("changed toast rasterizes");
        assert_ne!(
            c_changed.px[0], sentinel,
            "changed toast content must redraw canvas"
        );

        // Clearing/expiring all toasts returns None and clears the cache key.
        ov.toasts.clear();
        assert!(
            r.rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.4)
                .is_none(),
            "expired/cleared toasts return None"
        );
        assert!(r.toast_key.is_none());

        // Re-adding the original toast text after clearing must redraw properly.
        r.toast_canvas.px[0] = sentinel;
        ov.toast("Controller connected", "Assigned to Player 1");
        let (ox3, oy3, c_readded) = r
            .rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.6)
            .expect("re-added toast redraws after empty");
        assert_eq!((ox3, oy3), (ox1, oy1));
        assert_ne!(
            c_readded.px[0], sentinel,
            "re-added toast after clear must redraw canvas"
        );
    }

    #[test]
    fn rasterize_toast_invalidates_on_resize_and_scale_change() {
        let mut r = OverlayRenderer::new();
        let mut ov = Overlay::new("Sample Game".into());
        ov.toast("Controller connected", "Assigned to Player 1");
        let (ox1, oy1, w1, h1) = {
            let (ox, oy, c) = r
                .rasterize_toast_for_pane(&mut ov, 1280, 720, 1.0, 1.0)
                .expect("initial 1280x720 toast renders");
            (ox, oy, c.w, c.h)
        };

        // Narrower pane must invalidate cache and update origin x0.
        let sentinel = 0x12345678_u32;
        r.toast_canvas.px[0] = sentinel;
        let (ox2, oy2, w2, h2) = {
            let (ox, oy, c) = r
                .rasterize_toast_for_pane(&mut ov, 960, 540, 1.0, 1.1)
                .expect("resized 960x540 toast renders");
            assert_ne!(c.px[0], sentinel, "pane resize must invalidate cache");
            (ox, oy, c.w, c.h)
        };
        assert_ne!((ox2, oy2, w2, h2), (ox1, oy1, w1, h1));
        assert!(ox2 < ox1, "narrower pane shifts toast origin left");

        // Changing overlay_scale (ppp) mid-toast must invalidate cache and scale canvas.
        r.toast_canvas.px[0] = sentinel;
        let (w3, h3) = {
            let (_, _, c) = r
                .rasterize_toast_for_pane(&mut ov, 960, 540, 1.5, 1.2)
                .expect("rescaled toast renders");
            assert_ne!(c.px[0], sentinel, "scale change must invalidate cache");
            (c.w, c.h)
        };
        assert!(
            w3 > w2 && h3 > h2,
            "higher overlay_scale enlarges rasterized toast canvas ({w2}x{h2} -> {w3}x{h3})"
        );

        // Zero-sized pane returns None and clears cached key.
        assert!(
            r.rasterize_toast_for_pane(&mut ov, 0, 540, 1.5, 1.3)
                .is_none(),
            "zero-width pane returns None"
        );
        assert!(r.toast_key.is_none());
    }
}

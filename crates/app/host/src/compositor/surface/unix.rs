use super::*;
use crate::dmabuf::DmabufReceiver;
use crate::x11::LinuxWindow;
use peerparty_gfx::ring::PixelFrames;

#[derive(Clone)]
pub struct FrameHandle(Arc<PixelFrames>);

impl FrameHandle {
    pub fn open(m: &peerparty_protocol::SurfaceMsg) -> Option<Self> {
        PixelFrames::open(m).map(Arc::new).map(Self)
    }
}

#[derive(Clone, Default)]
pub struct CachedPane {
    pub ring: Option<Arc<RingBlock>>,
    pub frames: Option<Arc<PixelFrames>>,
    pub dmabuf: Option<Arc<DmabufReceiver>>,
}

impl CachedPane {
    pub fn set_frame(&mut self, ring: Option<Arc<RingBlock>>, handle: Option<FrameHandle>) {
        self.ring = ring;
        self.frames = handle.map(|h| h.0);
    }

    pub fn clear_frame(&mut self) {
        self.ring = None;
        self.frames = None;
    }

    pub fn has_frame(&self) -> bool {
        self.ring.is_some() && (self.frames.is_some() || self.dmabuf.is_some())
    }

    pub fn has_companion_source(&self) -> bool {
        self.has_frame()
    }

    pub fn companion_source(
        &self,
        pane_index: usize,
        owns_pane: bool,
    ) -> Option<peerparty_companion::CompanionSource> {
        let ring = self.ring.clone()?;
        if self.frames.is_none() && self.dmabuf.is_none() {
            return None;
        }
        Some(peerparty_companion::CompanionSource {
            pane_index,
            ring: Some(ring),
            pixels: self.frames.clone(),
            dmabuf: self.dmabuf.clone(),
            owns_pane,
        })
    }

    pub fn set_dmabuf(
        &mut self,
        dmabuf: Option<Arc<DmabufReceiver>>,
        ring: Option<Arc<RingBlock>>,
    ) {
        self.dmabuf = dmabuf;
        if ring.is_some() && self.ring.is_none() {
            self.ring = ring;
        }
    }

    pub fn raw_source_size(&self) -> Option<(u32, u32)> {
        self.dmabuf
            .as_ref()
            .and_then(|d| d.surface())
            .map(|s| (s.surface.width, s.surface.height))
            .or_else(|| self.frames.as_ref().map(|f| (f.width, f.height)))
    }

    pub fn source_size(&self) -> Option<(u32, u32)> {
        self.dmabuf
            .as_ref()
            .and_then(|d| d.surface())
            .map(|s| (s.surface.width, s.surface.height))
            .filter(|&(w, h)| w > 0 && h > 0)
            .or_else(|| {
                self.frames
                    .as_ref()
                    .map(|f| (f.width, f.height))
                    .filter(|&(w, h)| w > 0 && h > 0)
            })
    }
}

pub struct PlatformState {
    pub unix_toast_keys: Vec<Option<u64>>,
    pub unix_toast_gpu_seeded: Vec<bool>,
    pub last_monitor_poll: std::time::Instant,
    pub unix_pressed_buttons: Vec<(u32, usize, i32, i32)>,
    pub unix_pressed_keys: Vec<(u8, usize)>,
    pub last_session_pids: Vec<u32>,
    pub scratch_session_pids: Vec<u32>,
}

impl PlatformState {
    pub fn new(n_mon: usize) -> Self {
        Self {
            unix_toast_keys: vec![None; n_mon],
            unix_toast_gpu_seeded: vec![false; n_mon],
            last_monitor_poll: std::time::Instant::now(),
            unix_pressed_buttons: Vec::new(),
            unix_pressed_keys: Vec::new(),
            last_session_pids: Vec::new(),
            scratch_session_pids: Vec::new(),
        }
    }

    pub fn resize_monitors(&mut self, n_mon: usize) {
        if self.unix_toast_keys.len() < n_mon {
            self.unix_toast_keys.resize(n_mon, None);
        }
        if self.unix_toast_gpu_seeded.len() < n_mon {
            self.unix_toast_gpu_seeded.resize(n_mon, false);
        }
    }

    pub fn truncate_monitors(&mut self, n_mon: usize) {
        if self.unix_toast_keys.len() > n_mon {
            self.unix_toast_keys.truncate(n_mon);
        }
        if self.unix_toast_gpu_seeded.len() > n_mon {
            self.unix_toast_gpu_seeded.truncate(n_mon);
        }
    }

    pub fn reset_monitor_toast(&mut self, m: usize) {
        if let Some(k) = self.unix_toast_keys.get_mut(m) {
            *k = None;
        }
        if let Some(s) = self.unix_toast_gpu_seeded.get_mut(m) {
            *s = false;
        }
    }

    pub fn clear_monitor_toast(&mut self, m: usize, output: Option<&CompositorOutput>) {
        if let Some(w) = output {
            w.0.set_toast_pixels(None);
        }
        self.reset_monitor_toast(m);
    }

    pub fn should_poll_monitors(
        &mut self,
        _outputs: &mut [Option<CompositorOutput>],
        poll_monitors: bool,
        open_windows: bool,
    ) -> bool {
        if poll_monitors
            && open_windows
            && self.last_monitor_poll.elapsed() >= Duration::from_secs(2)
        {
            self.last_monitor_poll = std::time::Instant::now();
            true
        } else {
            false
        }
    }
}

#[derive(Default)]
struct CachedPaneSource {
    frames: Option<std::sync::Weak<PixelFrames>>,
    ring: Option<std::sync::Weak<RingBlock>>,
    dmabuf: Option<std::sync::Weak<DmabufReceiver>>,
    preview: bool,
    initialized: bool,
    dmabuf_initialized: bool,
}

#[derive(Default)]
struct UnixOutputCache {
    panes_scratch: Vec<(PaneRect, [f32; 4], u8, u8)>,
    last_panes: Vec<(PaneRect, [f32; 4], u8, u8)>,
    panes_initialized: bool,
    sources: Vec<CachedPaneSource>,
}

fn weak_matches_arc<T>(slot: &Option<std::sync::Weak<T>>, val: Option<&Arc<T>>) -> bool {
    match (slot, val) {
        (None, None) => true,
        (Some(w), Some(a)) => w.as_ptr() == Arc::as_ptr(a),
        _ => false,
    }
}

fn weak_store_arc<T>(slot: &mut Option<std::sync::Weak<T>>, val: Option<&Arc<T>>) {
    *slot = val.map(Arc::downgrade);
}

pub struct CompositorOutput(LinuxWindow, UnixOutputCache);

impl CompositorOutput {
    pub fn open(cfg: &OutputOpenConfig<'_>) -> Option<Self> {
        let w = LinuxWindow::open_named(cfg.monitor, cfg.bounds, cfg.out_name, cfg.title)?;
        w.set_upscale(cfg.upscale);
        w.set_sync_interval(cfg.sync_interval);
        w.set_refresh_hz(cfg.refresh_hz);
        Some(Self(w, UnixOutputCache::default()))
    }

    fn source_entry(&mut self, i: usize) -> Option<&mut CachedPaneSource> {
        if self.1.sources.len() <= i {
            self.1.sources.resize_with(i + 1, CachedPaneSource::default);
        }
        self.1.sources.get_mut(i)
    }

    fn push_pixels(
        &mut self,
        i: usize,
        frames: Option<&Arc<PixelFrames>>,
        ring: Option<&Arc<RingBlock>>,
        preview: bool,
    ) {
        let same = self.1.sources.get(i).is_some_and(|e| {
            e.initialized
                && e.preview == preview
                && weak_matches_arc(&e.frames, frames)
                && weak_matches_arc(&e.ring, ring)
        });
        if same {
            return;
        }
        if preview {
            self.0.set_preview_pixels(i, frames.cloned(), ring.cloned());
        } else {
            self.0.set_pixels(i, frames.cloned(), ring.cloned());
        }
        if let Some(entry) = self.source_entry(i) {
            weak_store_arc(&mut entry.frames, frames);
            weak_store_arc(&mut entry.ring, ring);
            entry.preview = preview;
            entry.initialized = true;
        }
    }

    fn push_dmabuf(&mut self, i: usize, dmabuf: Option<&Arc<DmabufReceiver>>) {
        let same = self
            .1
            .sources
            .get(i)
            .is_some_and(|e| e.dmabuf_initialized && weak_matches_arc(&e.dmabuf, dmabuf));
        if same {
            return;
        }
        self.0.set_dmabuf(i, dmabuf.cloned());
        if let Some(entry) = self.source_entry(i) {
            weak_store_arc(&mut entry.dmabuf, dmabuf);
            entry.dmabuf_initialized = true;
        }
    }

    fn push_panes(&mut self, display_mon: usize, ctx: &MonitorSyncContext<'_>) {
        Self::build_unix_panes_into(&mut self.1.panes_scratch, display_mon, ctx);
        if !self.1.panes_initialized || self.1.panes_scratch != self.1.last_panes {
            let next = self.1.panes_scratch.clone();
            std::mem::swap(&mut self.1.last_panes, &mut self.1.panes_scratch);
            self.1.panes_initialized = true;
            self.0.show_panes(next);
        }
    }

    pub fn raw(&self) -> &LinuxWindow {
        &self.0
    }

    pub fn raw_mut(&mut self) -> &mut LinuxWindow {
        &mut self.0
    }

    pub fn window_handle(&self) -> u64 {
        self.0.xid()
    }

    pub fn client_bounds(&self) -> Option<MonitorBounds> {
        Some(self.0.client_bounds())
    }

    pub fn reconcile_primary_bounds(
        &mut self,
        old: Option<MonitorBounds>,
        new: MonitorBounds,
        _geom_shifted: bool,
        refresh_hz: u32,
    ) {
        if old != Some(new) {
            self.0.move_to_bounds(new);
        }
        self.0.set_refresh_hz(refresh_hz);
    }

    pub fn reconcile_kept_secondary_bounds(
        &self,
        old: Option<MonitorBounds>,
        new: MonitorBounds,
        refresh_hz: u32,
    ) {
        if old != Some(new) {
            self.0.move_to_bounds(new);
        }
        self.0.set_refresh_hz(refresh_hz);
    }

    pub fn set_upscale(&mut self, upscale: bool) {
        self.0.set_upscale(upscale);
    }

    pub fn set_sync_interval(&mut self, interval: u8) {
        self.0.set_sync_interval(interval);
    }

    pub fn set_refresh_hz(&self, hz: u32) {
        self.0.set_refresh_hz(hz);
    }

    pub fn set_dwm_mode(&mut self, _dwm: bool) {}

    pub fn set_session_any_visible(&self, any: bool) {
        self.0.set_session_any_visible(any);
    }

    pub fn request_quit(&self) {
        self.0.request_quit();
    }

    pub fn mark_surface_failed(&mut self, _i: usize) {}

    pub fn apply_frame(
        &mut self,
        i: usize,
        ring: Option<Arc<RingBlock>>,
        handle: Option<FrameHandle>,
        preview: bool,
    ) {
        let frames = handle.map(|h| h.0);
        self.push_pixels(i, frames.as_ref(), ring.as_ref(), preview);
    }

    pub fn clear_frame(&mut self, i: usize) {
        self.push_pixels(i, None, None, false);
    }

    pub fn clear_stage_preview_frames(&mut self, _count: usize) {}

    pub fn release_pane(&mut self, i: usize) {
        self.push_pixels(i, None, None, false);
        self.push_dmabuf(i, None);
    }

    pub fn release_pane_on_teardown(&mut self, i: usize) {
        if let Some(entry) = self.1.sources.get_mut(i) {
            *entry = CachedPaneSource::default();
        }
    }

    pub fn attach_migrated_pane(&mut self, i: usize, live: bool, cached: Option<&CachedPane>) {
        if live && let Some(c) = cached {
            if c.ring.is_some() || c.frames.is_some() {
                self.push_pixels(i, c.frames.as_ref(), c.ring.as_ref(), false);
            }
            if c.dmabuf.is_some() {
                self.push_dmabuf(i, c.dmabuf.as_ref());
            }
        }
    }

    pub fn is_gpu_live(&self, i: usize) -> bool {
        self.0.live(i)
    }

    pub fn is_dwm_fallback(&self, _i: usize) -> bool {
        false
    }

    pub fn draws_frames(&self) -> bool {
        true
    }

    pub fn supports_gpu_overlay(&self) -> bool {
        self.0.supports_gpu_overlay()
    }

    pub fn frame_event_name(&self) -> Option<String> {
        None
    }

    pub fn take_notes(&mut self) -> Vec<(usize, String)> {
        Vec::new()
    }

    pub fn set_overlay_ui(
        &self,
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
        delta: &mut eframe::egui::TexturesDelta,
    ) {
        self.0.set_overlay_ui(layer, std::mem::take(delta));
    }

    pub fn clear_overlay_ui(&self) {
        self.0.clear_overlay_ui();
    }

    pub fn queue_overlay_delta(&self, delta: &mut eframe::egui::TexturesDelta) -> bool {
        self.0.queue_overlay_delta(std::mem::take(delta));
        true
    }

    pub fn set_stage_transform(&mut self, stage: Option<StageTransformArg>) {
        self.0
            .set_stage_transform(stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect)));
    }

    pub fn swap_underlay_to_overlay(
        &mut self,
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
        delta: &mut eframe::egui::TexturesDelta,
        stage: Option<StageTransformArg>,
    ) -> bool {
        let st = stage.map(|(src, dest_rect)| ((src[0], src[1]), dest_rect));
        self.0
            .set_overlay_ui_and_stage(layer, std::mem::take(delta), st);
        true
    }

    pub fn present_seq(&self) -> u64 {
        0
    }

    pub fn wait_for_present(&self, _after: u64, _timeout: Duration) {}

    pub fn take_click(&mut self) -> Option<(i32, i32)> {
        self.0.take_click()
    }

    pub fn take_close_requested(&mut self) -> bool {
        self.0.take_close_requested()
    }

    pub fn take_resized_bounds(&mut self) -> Option<MonitorBounds> {
        self.0.take_resized().then(|| self.0.client_bounds())
    }

    pub fn pointer_into(&self, i: usize) -> bool {
        self.0.pointer_into(i)
    }

    pub fn take_cursor_dirty(&self) -> bool {
        false
    }

    pub fn update_unfocused_pointer(&mut self, overlay_owns: bool, idle_hide: bool) {
        self.0.set_cursor_hidden(overlay_owns, idle_hide);
    }

    pub fn update_focused_pointer(&mut self, u: &FocusedPointerUpdate<'_>) -> bool {
        self.0
            .set_cursor_hidden(u.overlay_owns || u.game_hide, u.idle_hide);
        false
    }

    pub fn set_shell_cursor(&mut self, _icon: Option<eframe::egui::CursorIcon>) {}

    pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
        None
    }

    pub fn source_hwnd(&self, _i: usize) -> Option<isize> {
        None
    }

    fn build_unix_panes_into(
        out: &mut Vec<(PaneRect, [f32; 4], u8, u8)>,
        display_mon: usize,
        ctx: &MonitorSyncContext<'_>,
    ) {
        out.clear();
        out.extend(ctx.shown.iter().enumerate().map(|(i, &p)| {
            let (fit, z, rot, aspect) = slot_meta(ctx.slots, i);
            if ctx.target_mons.get(i).copied().unwrap_or(0) != display_mon {
                return (HIDDEN, [0.0, 0.0, 1.0, 1.0], z, rot);
            }
            let (sw, sh) = ctx
                .cached_panes
                .get(i)
                .and_then(CachedPane::raw_source_size)
                .or_else(|| {
                    ctx.instances
                        .get(i)
                        .and_then(|inst| inst.viewport.as_ref())
                        .map(|v| (v.width, v.height))
                })
                .unwrap_or((0, 0));
            let (dest, uv) =
                crate::compositor::compute_fit_rotated_aspect(p, sw, sh, fit, rot, aspect);
            (dest, uv, z, rot)
        }));
    }

    pub fn apply_stage_output(
        &mut self,
        target_m: usize,
        preview: bool,
        ctx: &MonitorSyncContext<'_>,
    ) {
        for i in 0..ctx.shown.len() {
            let on_target = ctx.target_mons.get(i).copied().unwrap_or(0) == target_m;
            let cached = on_target.then(|| ctx.cached_panes.get(i)).flatten();
            let ring = cached.and_then(|c| c.ring.as_ref());
            let frames = cached.and_then(|c| c.frames.as_ref());
            if preview {
                self.push_pixels(i, frames, ring, true);
            } else {
                let gone = ctx.instances.get(i).is_some_and(|inst| inst.is_gone());
                let dmabuf = if gone {
                    None
                } else {
                    cached.and_then(|c| c.dmabuf.as_ref())
                };
                self.push_pixels(i, frames, ring, false);
                self.push_dmabuf(i, dmabuf);
            }
        }
        self.push_panes(target_m, ctx);
    }

    pub fn preview_monitor_panes(
        &mut self,
        m: usize,
        target_m: usize,
        pane_owner: &[Option<usize>],
        ctx: &MonitorSyncContext<'_>,
    ) {
        for (i, inst) in ctx.instances.iter().enumerate() {
            let on_target = ctx.target_mons.get(i).copied().unwrap_or(0) == target_m;
            let owned_here = pane_owner.get(i).copied().flatten() == Some(m);
            if !owned_here || target_m != m {
                if on_target && !inst.is_gone() {
                    let cached = ctx.cached_panes.get(i);
                    self.push_pixels(
                        i,
                        cached.and_then(|c| c.frames.as_ref()),
                        cached.and_then(|c| c.ring.as_ref()),
                        true,
                    );
                } else {
                    self.push_pixels(i, None, None, true);
                }
            }
        }
        self.push_panes(target_m, ctx);
    }

    pub fn sync_monitor_panes(
        &mut self,
        m: usize,
        display_mon: usize,
        previewing_other: bool,
        _bounds: MonitorBounds,
        ctx: &MonitorSyncContext<'_>,
    ) {
        for (i, inst) in ctx.instances.iter().enumerate() {
            let owner = ctx.target_mons.get(i).copied().unwrap_or(0);
            let on_this = owner == m;
            let on_display = owner == display_mon;
            if inst.is_gone() {
                self.push_pixels(i, None, None, false);
                self.push_dmabuf(i, None);
            } else if previewing_other {
                if on_display {
                    let cached = ctx.cached_panes.get(i);
                    self.push_pixels(
                        i,
                        cached.and_then(|c| c.frames.as_ref()),
                        cached.and_then(|c| c.ring.as_ref()),
                        true,
                    );
                } else {
                    // Clear non-displayed panes (including `on_this` panes moved onto
                    // `stage_host_monitor` while previewing another monitor) so they
                    // don't sit with `preview == false` + `HIDDEN` and trigger `FLAG_HIDDEN`.
                    self.push_pixels(i, None, None, true);
                }
            } else if on_this {
                let cached = ctx.cached_panes.get(i);
                self.push_pixels(
                    i,
                    cached.and_then(|c| c.frames.as_ref()),
                    cached.and_then(|c| c.ring.as_ref()),
                    false,
                );
                self.push_dmabuf(i, cached.and_then(|c| c.dmabuf.as_ref()));
            } else {
                self.push_pixels(i, None, None, true);
            }
        }
        self.push_panes(display_mon, ctx);
    }
}

pub fn maintain_outputs(
    platform: &mut PlatformState,
    _outputs: &mut [Option<CompositorOutput>],
    _monitors: &[MonitorBounds],
    _shown: &[PaneRect],
    _pane_mons: &[usize],
    instances: &[InstanceConn],
    _pending: &[u32],
) {
    platform.scratch_session_pids.clear();
    platform.scratch_session_pids.extend(
        instances
            .iter()
            .filter(|i| !i.is_gone() && i.launch_pid() != 0)
            .map(InstanceConn::launch_pid),
    );
    if platform.scratch_session_pids != platform.last_session_pids {
        crate::x11::set_session_pids(&platform.scratch_session_pids);
        std::mem::swap(
            &mut platform.last_session_pids,
            &mut platform.scratch_session_pids,
        );
    }
}

pub fn cursor_screen(
    output: Option<&CompositorOutput>,
    fallback: &PaneFallbackLayout,
    cached: Option<&CachedPane>,
    i: usize,
) -> Option<(i32, i32)> {
    let (bounds, dest, uv, rot) = if let Some(w) = output {
        let (d, uv, r) = w.0.pane_dest_uv_rot(i)?;
        (w.0.client_bounds(), d, uv, r)
    } else {
        (
            fallback.monitor_bounds?,
            fallback.display_pane?,
            [0.0, 0.0, 1.0, 1.0],
            fallback.rotation,
        )
    };
    if dest.width == 0 || dest.height == 0 {
        return None;
    }
    let (src_w, src_h) = cached
        .and_then(CachedPane::source_size)
        .unwrap_or((dest.width, dest.height));
    let cursor_pos = if let Some(w) = output {
        peerparty_display::unix::input::last_cursor_pos_on(w.0.monitor())
    } else {
        peerparty_display::unix::input::last_cursor_pos()
    };
    let (gx, gy) = if let Some((abs_x, abs_y)) = cursor_pos {
        let cx = abs_x.saturating_sub(bounds.x);
        let cy = abs_y.saturating_sub(bounds.y);
        crate::compositor::map_point_to_source_uv_rotated(cx, cy, dest, uv, src_w, src_h, rot)?
    } else {
        ((src_w / 2) as i32, (src_h / 2) as i32)
    };
    let (ox, oy) = fallback
        .screen_pane
        .map_or((bounds.x, bounds.y), |p| (p.x, p.y));
    Some((ox.saturating_add(gx), oy.saturating_add(gy)))
}

pub fn pane_projection(
    output: Option<&CompositorOutput>,
    fallback: &PaneFallbackLayout,
    i: usize,
    live_os: bool,
    front: bool,
) -> PaneProjection {
    use peerparty_protocol::input_shm::{POINTER_COMPOSITOR_FRONT, POINTER_LIVE_OS};

    let (xid, bounds, dest, uv, rot) = if let Some(w) = output {
        let xid = w.0.xid();
        let Some((d, uv, rot)) = w.0.pane_dest_uv_rot(i) else {
            return PaneProjection {
                compositor_hwnd: xid,
                ..Default::default()
            };
        };
        (xid, w.0.client_bounds(), d, uv, rot)
    } else {
        let Some(b) = fallback.monitor_bounds else {
            return PaneProjection::default();
        };
        let Some(d) = fallback.display_pane else {
            return PaneProjection::default();
        };
        (0, b, d, [0.0, 0.0, 1.0, 1.0], fallback.rotation)
    };
    if dest.width == 0 || dest.height == 0 {
        return PaneProjection {
            compositor_hwnd: xid,
            ..Default::default()
        };
    }
    let flags = if live_os { POINTER_LIVE_OS } else { 0 }
        | if front { POINTER_COMPOSITOR_FRONT } else { 0 }
        | PaneProjection::rotation_flags(rot);
    PaneProjection {
        dest_x: bounds.x.saturating_add(dest.x),
        dest_y: bounds.y.saturating_add(dest.y),
        dest_w: dest.width,
        dest_h: dest.height,
        uv_bits: PaneProjection::uv_to_bits(uv),
        compositor_hwnd: xid,
        flags,
    }
}

pub fn activate_window(_hwnd: u64) {}

pub fn post_close(_hwnd: u64) {}

pub fn terminate_process(_pid: u32) {}

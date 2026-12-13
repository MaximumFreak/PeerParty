use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use peerparty_protocol::input_shm::{CursorBitmapSlot, PaneProjection};
use peerparty_protocol::session::{PaneFit, PaneRect, PaneSlot, VirtualAspect};

use super::{HIDDEN, MonitorBounds};
use crate::host::instance::InstanceConn;
use crate::host::ring::RingBlock;

pub(super) type StageTransformArg = ([u32; 2], [f32; 4]);

#[allow(dead_code)]
pub(super) struct OutputOpenConfig<'a> {
    pub(super) monitor: usize,
    pub(super) bounds: MonitorBounds,
    pub(super) out_name: Option<&'a str>,
    pub(super) title: &'a str,
    pub(super) exe: &'a Path,
    pub(super) upscale: bool,
    pub(super) sync_interval: u8,
    pub(super) dwm_mode: bool,
    pub(super) refresh_hz: u32,
}

#[allow(dead_code)]
pub(super) struct MonitorSyncContext<'a> {
    pub(super) instances: &'a [InstanceConn],
    pub(super) target_mons: &'a [usize],
    pub(super) layout_sizes: &'a [PaneRect],
    pub(super) shown: &'a [PaneRect],
    pub(super) slots: &'a [PaneSlot],
    pub(super) cached_panes: &'a [CachedPane],
}

#[allow(dead_code)]
pub(super) struct FocusedPointerUpdate<'a> {
    pub(super) focus: usize,
    pub(super) confine: Option<usize>,
    pub(super) clip_norm: Option<[f32; 4]>,
    pub(super) overlay_owns: bool,
    pub(super) game_hide: bool,
    pub(super) idle_hide: bool,
    pub(super) shape: u64,
    pub(super) shape_gen: u32,
    pub(super) cursor_bmp: Option<&'a CursorBitmapSlot>,
}

#[allow(dead_code)]
pub(super) struct PaneFallbackLayout {
    pub(super) monitor_bounds: Option<MonitorBounds>,
    pub(super) display_pane: Option<PaneRect>,
    pub(super) rotation: u8,
    pub(super) screen_pane: Option<PaneRect>,
}

fn slot_meta(slots: &[PaneSlot], i: usize) -> (PaneFit, u8, u8, VirtualAspect) {
    slots
        .get(i)
        .map_or((PaneFit::Fit, 0, 0, VirtualAspect::MatchPane), |s| {
            (s.fit, s.z, s.rotation, s.aspect)
        })
}

#[cfg(windows)]
mod imp {
    use super::*;
    use crate::host::compositor::win;
    use crate::host::gpu::{Gpu, PaneToast, SharedSurface, StageTransform, WakeHandle};

    #[derive(Clone)]
    pub struct FrameHandle(Arc<SharedSurface>);

    impl FrameHandle {
        pub fn open(m: &peerparty_protocol::SurfaceMsg) -> Option<Self> {
            SharedSurface::duplicate(m).map(Arc::new).map(Self)
        }
    }

    #[derive(Clone, Default)]
    pub struct CachedPane {
        ring: Option<Arc<RingBlock>>,
        surface: Option<Arc<SharedSurface>>,
        toast: Option<Arc<PaneToast>>,
        hud: Option<Arc<PaneToast>>,
    }

    impl CachedPane {
        pub fn set_frame(&mut self, ring: Option<Arc<RingBlock>>, handle: Option<FrameHandle>) {
            self.ring = ring;
            self.surface = handle.map(|h| h.0);
        }

        pub fn clear_frame(&mut self) {
            self.ring = None;
            self.surface = None;
        }

        pub fn set_toast(&mut self, toast: Option<Arc<PaneToast>>) -> bool {
            let same = match (&self.toast, &toast) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if same {
                return false;
            }
            self.toast = toast;
            true
        }

        pub fn set_hud(&mut self, hud: Option<Arc<PaneToast>>) -> bool {
            let same = match (&self.hud, &hud) {
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                (None, None) => true,
                _ => false,
            };
            if same {
                return false;
            }
            self.hud = hud;
            true
        }
    }

    pub struct PlatformState;

    impl PlatformState {
        pub fn new(_n_mon: usize) -> Self {
            Self
        }

        pub fn resize_monitors(&mut self, _n_mon: usize) {}

        pub fn truncate_monitors(&mut self, _n_mon: usize) {}

        pub fn reset_monitor_toast(&mut self, _m: usize) {}

        pub fn clear_monitor_toast(&mut self, _m: usize, _output: Option<&CompositorOutput>) {}

        pub fn should_poll_monitors(
            &mut self,
            outputs: &mut [Option<CompositorOutput>],
            poll_monitors: bool,
            open_windows: bool,
        ) -> bool {
            let mut display_changed = false;
            for w in outputs.iter_mut().flatten() {
                if w.0.take_display_changed() {
                    display_changed = true;
                }
            }
            poll_monitors && display_changed && open_windows
        }
    }

    pub struct CompositorOutput(win::HostWindow);

    impl CompositorOutput {
        pub fn open(cfg: &OutputOpenConfig<'_>) -> Option<Self> {
            let mut w = if cfg.monitor == 0 {
                let persistent = crate::host::persistent_shell_hwnd();
                if persistent != 0 {
                    win::HostWindow::attach_persistent(
                        cfg.monitor,
                        persistent as windows_sys::Win32::Foundation::HWND,
                        cfg.bounds,
                        cfg.title,
                        cfg.exe,
                    )
                    .or_else(|| {
                        win::HostWindow::create_for_monitor(
                            cfg.monitor,
                            cfg.bounds,
                            cfg.title,
                            cfg.exe,
                            false,
                        )
                    })
                } else {
                    win::HostWindow::create_for_monitor(
                        cfg.monitor,
                        cfg.bounds,
                        cfg.title,
                        cfg.exe,
                        false,
                    )
                }
            } else {
                win::HostWindow::create_for_monitor(
                    cfg.monitor,
                    cfg.bounds,
                    cfg.title,
                    cfg.exe,
                    true,
                )
            }?;
            w.set_upscale(cfg.upscale);
            w.set_sync_interval(cfg.sync_interval);
            w.set_dwm_mode(cfg.dwm_mode);
            Some(Self(w))
        }

        pub fn raw(&self) -> &win::HostWindow {
            &self.0
        }

        pub fn raw_mut(&mut self) -> &mut win::HostWindow {
            &mut self.0
        }

        pub fn window_handle(&self) -> u64 {
            self.0.hwnd as u64
        }

        pub fn client_bounds(&self) -> Option<MonitorBounds> {
            self.0.client_bounds()
        }

        pub fn reconcile_primary_bounds(
            &mut self,
            _old: Option<MonitorBounds>,
            new: MonitorBounds,
            geom_shifted: bool,
            _refresh_hz: u32,
        ) {
            if geom_shifted {
                self.0.move_to_bounds(new);
            }
        }

        pub fn reconcile_kept_secondary_bounds(
            &self,
            _old: Option<MonitorBounds>,
            _new: MonitorBounds,
            _refresh_hz: u32,
        ) {
        }

        pub fn set_upscale(&mut self, upscale: bool) {
            self.0.set_upscale(upscale);
        }

        pub fn set_sync_interval(&mut self, interval: u8) {
            self.0.set_sync_interval(interval);
        }

        pub fn set_refresh_hz(&self, _hz: u32) {}

        pub fn set_dwm_mode(&mut self, dwm: bool) {
            self.0.set_dwm_mode(dwm);
        }

        pub fn set_session_any_visible(&self, any: bool) {
            if let Some(gpu) = &self.0.gpu {
                gpu.set_session_any_visible(any);
            }
        }

        pub fn request_quit(&self) {}

        pub fn mark_surface_failed(&mut self, i: usize) {
            self.0.mark_surface_failed(i);
        }

        pub fn apply_frame(
            &mut self,
            i: usize,
            ring: Option<Arc<RingBlock>>,
            handle: Option<FrameHandle>,
            preview: bool,
        ) {
            let surf = handle.map(|h| h.0);
            if preview {
                self.0.set_preview_surface(i, surf, ring);
            } else {
                self.0.set_surface(i, surf, ring);
            }
        }

        pub fn clear_frame(&mut self, i: usize) {
            self.0.set_surface(i, None, None);
        }

        pub fn clear_stage_preview_frames(&mut self, count: usize) {
            for i in 0..count {
                self.0.set_surface(i, None, None);
            }
        }

        pub fn release_pane(&mut self, i: usize) {
            self.0.release_pane(i);
        }

        pub fn release_pane_on_teardown(&mut self, i: usize) {
            self.0.release_pane(i);
        }

        pub fn attach_migrated_pane(&mut self, i: usize, live: bool, cached: Option<&CachedPane>) {
            if live
                && let Some(c) = cached
                && (c.ring.is_some() || c.surface.is_some())
            {
                self.0.set_surface(i, c.surface.clone(), c.ring.clone());
            }
            self.0
                .set_pane_toast(i, cached.and_then(|c| c.toast.clone()));
            self.0.set_pane_hud(i, cached.and_then(|c| c.hud.clone()));
        }

        pub fn set_pane_toast_and_push(&mut self, i: usize, toast: Option<Arc<PaneToast>>) {
            if self.0.set_pane_toast(i, toast) {
                self.0.push_panes();
            }
        }

        pub fn set_pane_hud_and_push(&mut self, i: usize, hud: Option<Arc<PaneToast>>) {
            if self.0.set_pane_hud(i, hud) {
                self.0.push_panes();
            }
        }

        pub fn has_gpu_toast(&self) -> bool {
            self.0.gpu.as_ref().is_some_and(|g| !g.device_failed())
        }

        pub fn gpu_wake_handle(&self) -> Option<Arc<WakeHandle>> {
            self.0.gpu.as_ref().map(Gpu::wake_handle)
        }

        pub fn is_gpu_live(&self, i: usize) -> bool {
            self.0.gpu.as_ref().is_some_and(|g| g.live(i))
        }

        pub fn is_dwm_fallback(&self, i: usize) -> bool {
            self.0.is_dwm_fallback(i)
        }

        pub fn draws_frames(&self) -> bool {
            self.0.gpu.is_some()
        }

        pub fn supports_gpu_overlay(&self) -> bool {
            self.0.gpu.is_some()
        }

        pub fn frame_event_name(&self) -> Option<String> {
            self.0.gpu.as_ref().map(|g| g.event_name.clone())
        }

        pub fn take_notes(&mut self) -> Vec<(usize, String)> {
            std::mem::take(&mut self.0.notes)
        }

        pub fn set_overlay_ui(
            &self,
            layer: Option<crate::host::gpu_egui::EguiLayer>,
            delta: &mut eframe::egui::TexturesDelta,
        ) {
            if let Some(gpu) = self.0.gpu.as_ref() {
                gpu.set_overlay(layer, std::mem::take(delta));
            } else {
                delta.clear();
            }
        }

        pub fn clear_overlay_ui(&self) {
            if let Some(gpu) = self.0.gpu.as_ref() {
                gpu.clear_overlay();
            }
        }

        pub fn queue_overlay_delta(&self, delta: &mut eframe::egui::TexturesDelta) -> bool {
            if let Some(gpu) = self.0.gpu.as_ref() {
                gpu.queue_overlay_delta(std::mem::take(delta));
                true
            } else {
                false
            }
        }

        pub fn set_stage_transform(&mut self, stage: Option<StageTransformArg>) {
            self.0
                .set_stage_transform(stage.map(|(src, dest_rect)| StageTransform {
                    source_size: (src[0], src[1]),
                    dest_rect,
                }));
        }

        pub fn swap_underlay_to_overlay(
            &mut self,
            layer: Option<crate::host::gpu_egui::EguiLayer>,
            delta: &mut eframe::egui::TexturesDelta,
            stage: Option<StageTransformArg>,
        ) -> bool {
            let st = stage.map(|(src, dest_rect)| StageTransform {
                source_size: (src[0], src[1]),
                dest_rect,
            });
            self.0.apply_stage_local(st);
            if let Some(gpu) = self.0.gpu.as_ref() {
                gpu.swap_underlay_to_overlay(layer, std::mem::take(delta), st);
                true
            } else {
                false
            }
        }

        pub fn present_seq(&self) -> u64 {
            self.0.gpu.as_ref().map_or(0, Gpu::present_seq)
        }

        pub fn wait_for_present(&self, after: u64, timeout: Duration) {
            if let Some(gpu) = self.0.gpu.as_ref() {
                gpu.wait_for_present(after, timeout);
            }
        }

        pub fn take_click(&mut self) -> Option<(i32, i32)> {
            self.0.take_click()
        }

        pub fn take_close_requested(&mut self) -> bool {
            self.0.take_close_requested()
        }

        pub fn take_resized_bounds(&mut self) -> Option<MonitorBounds> {
            self.0.take_resized()?;
            self.0.client_bounds()
        }

        pub fn pointer_into(&self, i: usize) -> bool {
            self.0.pointer_into(i)
        }

        pub fn take_cursor_dirty(&self) -> bool {
            self.0.take_cursor_dirty()
        }

        pub fn update_unfocused_pointer(&mut self, overlay_owns: bool, idle_hide: bool) {
            self.0.clear_focused_dest();
            self.0.set_window_pointer_flags(overlay_owns, idle_hide);
        }

        pub fn update_focused_pointer(&mut self, u: &FocusedPointerUpdate<'_>) -> bool {
            self.0.update_pointer(
                u.focus,
                u.confine,
                u.clip_norm,
                u.overlay_owns,
                u.game_hide,
                u.idle_hide,
                u.shape,
                u.shape_gen,
                u.cursor_bmp,
            )
        }

        pub fn set_shell_cursor(&mut self, icon: Option<eframe::egui::CursorIcon>) {
            self.0.set_shell_cursor(icon);
        }

        pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
            self.0.take_pointer_change()
        }

        pub fn source_hwnd(&self, i: usize) -> Option<isize> {
            self.0.source_hwnd(i)
        }

        pub fn apply_stage_output(
            &mut self,
            target_m: usize,
            preview: bool,
            ctx: &MonitorSyncContext<'_>,
        ) {
            for (i, inst) in ctx.instances.iter().enumerate() {
                let on_target = ctx.target_mons.get(i).copied().unwrap_or(0) == target_m;
                let cached = on_target.then(|| ctx.cached_panes.get(i)).flatten();
                let ring = cached.and_then(|c| c.ring.clone());
                let surf = cached.and_then(|c| c.surface.clone());
                if preview {
                    self.0.set_preview_surface(i, surf, ring);
                } else {
                    self.0.set_surface(i, surf, ring);
                }
                let live_on_target = on_target && !inst.is_gone();
                let toast = live_on_target
                    .then(|| cached.and_then(|c| c.toast.clone()))
                    .flatten();
                self.0.set_pane_toast(i, toast);
                let hud = live_on_target
                    .then(|| cached.and_then(|c| c.hud.clone()))
                    .flatten();
                self.0.set_pane_hud(i, hud);
                let (fit, z, rot, aspect) = slot_meta(ctx.slots, i);
                let display_pane = if on_target {
                    ctx.shown.get(i).copied().unwrap_or(HIDDEN)
                } else {
                    HIDDEN
                };
                let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                self.0
                    .preview_pane(i, display_pane, fit, z, rot, aspect, vp);
            }
            self.0.push_panes();
        }

        pub fn preview_monitor_panes(
            &mut self,
            m: usize,
            target_m: usize,
            pane_owner: &[Option<usize>],
            ctx: &MonitorSyncContext<'_>,
        ) {
            for (i, inst) in ctx.instances.iter().enumerate() {
                let (fit, z, rot, aspect) = slot_meta(ctx.slots, i);
                let on_target = ctx.target_mons.get(i).copied().unwrap_or(0) == target_m;
                let owned_here = pane_owner.get(i).copied().flatten() == Some(m);
                if !owned_here || target_m != m {
                    if on_target && !inst.is_gone() {
                        let cached = ctx.cached_panes.get(i);
                        self.0.set_preview_surface(
                            i,
                            cached.and_then(|c| c.surface.clone()),
                            cached.and_then(|c| c.ring.clone()),
                        );
                    } else {
                        self.0.set_preview_surface(i, None, None);
                    }
                }
                let display_pane = if on_target {
                    ctx.shown.get(i).copied().unwrap_or(HIDDEN)
                } else {
                    HIDDEN
                };
                let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                self.0
                    .preview_pane(i, display_pane, fit, z, rot, aspect, vp);
            }
            self.0.push_panes();
        }

        pub fn sync_monitor_panes(
            &mut self,
            m: usize,
            display_mon: usize,
            previewing_other: bool,
            bounds: MonitorBounds,
            ctx: &MonitorSyncContext<'_>,
        ) {
            for (i, inst) in ctx.instances.iter().enumerate() {
                let owner = ctx.target_mons.get(i).copied().unwrap_or(0);
                let on_this = owner == m;
                let on_display = owner == display_mon;
                let source = if on_this && !inst.is_gone() {
                    inst.best_hwnd()
                } else {
                    0
                };
                let layout_pane = if on_this {
                    ctx.layout_sizes.get(i).copied().unwrap_or(HIDDEN)
                } else {
                    HIDDEN
                };
                let display_pane = if on_display {
                    ctx.shown.get(i).copied().unwrap_or(HIDDEN)
                } else {
                    HIDDEN
                };
                let (fit, z, rot, aspect) = slot_meta(ctx.slots, i);
                let vp = inst.viewport.as_ref().map(|v| (v.width, v.height));
                let cached = ctx.cached_panes.get(i);
                if previewing_other {
                    self.0.contain_only(i, source, layout_pane, bounds);
                    let show_live = on_display && !inst.is_gone();
                    let ring = show_live
                        .then(|| cached.and_then(|c| c.ring.clone()))
                        .flatten();
                    let surf = show_live
                        .then(|| cached.and_then(|c| c.surface.clone()))
                        .flatten();
                    self.0.set_preview_surface(i, surf, ring);
                    let toast = show_live
                        .then(|| cached.and_then(|c| c.toast.clone()))
                        .flatten();
                    self.0.set_pane_toast(i, toast);
                    let hud = show_live
                        .then(|| cached.and_then(|c| c.hud.clone()))
                        .flatten();
                    self.0.set_pane_hud(i, hud);
                    self.0
                        .preview_pane(i, display_pane, fit, z, rot, aspect, vp);
                } else {
                    let show_live = on_this && !inst.is_gone();
                    let toast = show_live
                        .then(|| cached.and_then(|c| c.toast.clone()))
                        .flatten();
                    self.0.set_pane_toast(i, toast);
                    let hud = show_live
                        .then(|| cached.and_then(|c| c.hud.clone()))
                        .flatten();
                    self.0.set_pane_hud(i, hud);
                    self.0.show(
                        i,
                        source,
                        layout_pane,
                        display_pane,
                        fit,
                        z,
                        rot,
                        aspect,
                        bounds,
                        vp,
                    );
                    if inst.is_gone() {
                        self.0.set_surface(i, None, None);
                    }
                }
            }
            self.0.push_panes();
        }
    }

    pub fn maintain_outputs(
        outputs: &mut [Option<CompositorOutput>],
        monitors: &[MonitorBounds],
        shown: &[PaneRect],
        pane_mons: &[usize],
        instances: &[InstanceConn],
        pending: &[u32],
    ) {
        let any_visible = shown.iter().any(|p| p.width > 0 && p.height > 0);
        let primary_minimized = outputs
            .first()
            .and_then(Option::as_ref)
            .is_some_and(|w| w.0.is_minimized());
        for m in 0..outputs.len() {
            if outputs[m].is_none() {
                continue;
            }
            let waiting: Vec<PaneRect> = shown
                .iter()
                .enumerate()
                .skip(instances.len())
                .map(|(i, &p)| {
                    if pending.contains(&(i as u32)) && pane_mons.get(i).copied().unwrap_or(0) == m
                    {
                        p
                    } else {
                        HIDDEN
                    }
                })
                .collect();
            let bounds = monitors[m];
            let Some(w) = outputs[m].as_mut() else {
                continue;
            };
            if m > 0 {
                w.0.set_parent_minimized(primary_minimized);
            }
            w.set_session_any_visible(any_visible);
            w.0.maintain(bounds, instances, &waiting);
        }
    }

    pub fn cursor_screen(
        output: Option<&CompositorOutput>,
        _fallback: &PaneFallbackLayout,
        _cached: Option<&CachedPane>,
        i: usize,
    ) -> Option<(i32, i32)> {
        output.and_then(|w| w.0.cursor_for(i))
    }

    pub fn pane_projection(
        output: Option<&CompositorOutput>,
        _fallback: &PaneFallbackLayout,
        i: usize,
        live_os: bool,
        front: bool,
    ) -> PaneProjection {
        output
            .map(|w| w.0.pane_projection(i, live_os, front))
            .unwrap_or_default()
    }

    pub fn activate_window(hwnd: u64) {
        if hwnd != 0 {
            win::notify_active(hwnd);
        }
    }

    pub fn post_close(hwnd: u64) {
        win::post_close(hwnd);
    }

    pub fn terminate_process(pid: u32) {
        win::terminate(pid);
    }
}

#[cfg(unix)]
mod imp {
    use super::*;
    use crate::host::dmabuf::DmabufReceiver;
    use crate::host::ring::PixelFrames;
    use crate::host::x11::LinuxWindow;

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
    }

    impl PlatformState {
        pub fn new(n_mon: usize) -> Self {
            Self {
                unix_toast_keys: vec![None; n_mon],
                unix_toast_gpu_seeded: vec![false; n_mon],
                last_monitor_poll: std::time::Instant::now(),
                unix_pressed_buttons: Vec::new(),
                unix_pressed_keys: Vec::new(),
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

    pub struct CompositorOutput(LinuxWindow);

    impl CompositorOutput {
        pub fn open(cfg: &OutputOpenConfig<'_>) -> Option<Self> {
            let w = LinuxWindow::open_named(cfg.monitor, cfg.bounds, cfg.out_name, cfg.title)?;
            w.set_upscale(cfg.upscale);
            w.set_sync_interval(cfg.sync_interval);
            w.set_refresh_hz(cfg.refresh_hz);
            Some(Self(w))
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
            if preview {
                self.0.set_preview_pixels(i, frames, ring);
            } else {
                self.0.set_pixels(i, frames, ring);
            }
        }

        pub fn clear_frame(&mut self, i: usize) {
            self.0.set_pixels(i, None, None);
        }

        pub fn clear_stage_preview_frames(&mut self, _count: usize) {}

        pub fn release_pane(&mut self, i: usize) {
            self.0.set_pixels(i, None, None);
            self.0.set_dmabuf(i, None);
        }

        pub fn release_pane_on_teardown(&mut self, _i: usize) {}

        pub fn attach_migrated_pane(&mut self, i: usize, live: bool, cached: Option<&CachedPane>) {
            if live && let Some(c) = cached {
                if c.ring.is_some() || c.frames.is_some() {
                    self.0.set_pixels(i, c.frames.clone(), c.ring.clone());
                }
                if let Some(dmabuf) = c.dmabuf.clone() {
                    self.0.set_dmabuf(i, Some(dmabuf));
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
            layer: Option<crate::host::gpu_egui::EguiLayer>,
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
            layer: Option<crate::host::gpu_egui::EguiLayer>,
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

        fn build_unix_panes(
            display_mon: usize,
            ctx: &MonitorSyncContext<'_>,
        ) -> Vec<(PaneRect, [f32; 4], u8, u8)> {
            ctx.shown
                .iter()
                .enumerate()
                .map(|(i, &p)| {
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
                    let (dest, uv) = crate::host::compositor::compute_fit_rotated_aspect(
                        p, sw, sh, fit, rot, aspect,
                    );
                    (dest, uv, z, rot)
                })
                .collect()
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
                let ring = cached.and_then(|c| c.ring.clone());
                let frames = cached.and_then(|c| c.frames.clone());
                if preview {
                    self.0.set_preview_pixels(i, frames, ring);
                } else {
                    self.0.set_pixels(i, frames, ring);
                }
            }
            let mon_panes = Self::build_unix_panes(target_m, ctx);
            self.0.show_panes(mon_panes);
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
                        self.0.set_preview_pixels(
                            i,
                            cached.and_then(|c| c.frames.clone()),
                            cached.and_then(|c| c.ring.clone()),
                        );
                    } else {
                        self.0.set_preview_pixels(i, None, None);
                    }
                }
            }
            let mon_panes = Self::build_unix_panes(target_m, ctx);
            self.0.show_panes(mon_panes);
        }

        pub fn sync_monitor_panes(
            &mut self,
            m: usize,
            display_mon: usize,
            previewing_other: bool,
            _bounds: MonitorBounds,
            ctx: &MonitorSyncContext<'_>,
        ) {
            let mon_panes = Self::build_unix_panes(display_mon, ctx);
            for (i, inst) in ctx.instances.iter().enumerate() {
                let owner = ctx.target_mons.get(i).copied().unwrap_or(0);
                let on_this = owner == m;
                let on_display = owner == display_mon;
                if inst.is_gone() {
                    self.0.set_pixels(i, None, None);
                    self.0.set_dmabuf(i, None);
                } else if previewing_other {
                    if on_display {
                        let cached = ctx.cached_panes.get(i);
                        self.0.set_preview_pixels(
                            i,
                            cached.and_then(|c| c.frames.clone()),
                            cached.and_then(|c| c.ring.clone()),
                        );
                    } else {
                        // Clear non-displayed panes (including `on_this` panes moved onto
                        // `stage_host_monitor` while previewing another monitor) so they
                        // don't sit with `preview == false` + `HIDDEN` and trigger `FLAG_HIDDEN`.
                        self.0.set_preview_pixels(i, None, None);
                    }
                } else if on_this {
                    let cached = ctx.cached_panes.get(i);
                    self.0.set_pixels(
                        i,
                        cached.and_then(|c| c.frames.clone()),
                        cached.and_then(|c| c.ring.clone()),
                    );
                    self.0.set_dmabuf(i, cached.and_then(|c| c.dmabuf.clone()));
                } else {
                    self.0.set_preview_pixels(i, None, None);
                }
            }
            self.0.show_panes(mon_panes);
        }
    }

    pub fn maintain_outputs(
        _outputs: &mut [Option<CompositorOutput>],
        _monitors: &[MonitorBounds],
        _shown: &[PaneRect],
        _pane_mons: &[usize],
        instances: &[InstanceConn],
        _pending: &[u32],
    ) {
        let pids: Vec<u32> = instances
            .iter()
            .filter(|i| !i.is_gone() && i.launch_pid() != 0)
            .map(InstanceConn::launch_pid)
            .collect();
        crate::host::x11::set_session_pids(&pids);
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
        let (gx, gy) = if let Some((abs_x, abs_y)) = crate::host::unix::input::last_cursor_pos() {
            let cx = abs_x.saturating_sub(bounds.x);
            let cy = abs_y.saturating_sub(bounds.y);
            crate::host::compositor::map_point_to_source_uv_rotated(
                cx, cy, dest, uv, src_w, src_h, rot,
            )?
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

        let (xid, bounds, dest, uv) = if let Some(w) = output {
            let xid = w.0.xid();
            let Some((d, uv, _)) = w.0.pane_dest_uv_rot(i) else {
                return PaneProjection {
                    compositor_hwnd: xid,
                    ..Default::default()
                };
            };
            (xid, w.0.client_bounds(), d, uv)
        } else {
            let Some(b) = fallback.monitor_bounds else {
                return PaneProjection::default();
            };
            let Some(d) = fallback.display_pane else {
                return PaneProjection::default();
            };
            (0, b, d, [0.0, 0.0, 1.0, 1.0])
        };
        if dest.width == 0 || dest.height == 0 {
            return PaneProjection {
                compositor_hwnd: xid,
                ..Default::default()
            };
        }
        let flags = if live_os { POINTER_LIVE_OS } else { 0 }
            | if front { POINTER_COMPOSITOR_FRONT } else { 0 };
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
}

#[cfg(not(any(windows, unix)))]
mod imp {
    use super::*;

    #[derive(Clone)]
    pub struct FrameHandle;

    impl FrameHandle {
        pub fn open(_m: &peerparty_protocol::SurfaceMsg) -> Option<Self> {
            Some(Self)
        }
    }

    #[derive(Clone, Default)]
    pub struct CachedPane;

    impl CachedPane {
        pub fn set_frame(&mut self, _ring: Option<Arc<RingBlock>>, _handle: Option<FrameHandle>) {}

        pub fn clear_frame(&mut self) {}
    }

    pub struct PlatformState;

    impl PlatformState {
        pub fn new(_n_mon: usize) -> Self {
            Self
        }

        pub fn resize_monitors(&mut self, _n_mon: usize) {}

        pub fn truncate_monitors(&mut self, _n_mon: usize) {}

        pub fn reset_monitor_toast(&mut self, _m: usize) {}

        pub fn clear_monitor_toast(&mut self, _m: usize, _output: Option<&CompositorOutput>) {}

        pub fn should_poll_monitors(
            &mut self,
            _outputs: &mut [Option<CompositorOutput>],
            _poll_monitors: bool,
            _open_windows: bool,
        ) -> bool {
            false
        }
    }

    pub struct CompositorOutput;

    impl CompositorOutput {
        pub fn open(_cfg: &OutputOpenConfig<'_>) -> Option<Self> {
            None
        }

        pub fn window_handle(&self) -> u64 {
            0
        }

        pub fn client_bounds(&self) -> Option<MonitorBounds> {
            None
        }

        pub fn reconcile_primary_bounds(
            &mut self,
            _old: Option<MonitorBounds>,
            _new: MonitorBounds,
            _geom_shifted: bool,
            _refresh_hz: u32,
        ) {
        }

        pub fn reconcile_kept_secondary_bounds(
            &self,
            _old: Option<MonitorBounds>,
            _new: MonitorBounds,
            _refresh_hz: u32,
        ) {
        }

        pub fn set_upscale(&mut self, _upscale: bool) {}

        pub fn set_sync_interval(&mut self, _interval: u8) {}

        pub fn set_refresh_hz(&self, _hz: u32) {}

        pub fn set_dwm_mode(&mut self, _dwm: bool) {}

        pub fn set_session_any_visible(&self, _any: bool) {}

        pub fn request_quit(&self) {}

        pub fn mark_surface_failed(&mut self, _i: usize) {}

        pub fn apply_frame(
            &mut self,
            _i: usize,
            _ring: Option<Arc<RingBlock>>,
            _handle: Option<FrameHandle>,
            _preview: bool,
        ) {
        }

        pub fn clear_frame(&mut self, _i: usize) {}

        pub fn clear_stage_preview_frames(&mut self, _count: usize) {}

        pub fn release_pane(&mut self, _i: usize) {}

        pub fn release_pane_on_teardown(&mut self, _i: usize) {}

        pub fn attach_migrated_pane(
            &mut self,
            _i: usize,
            _live: bool,
            _cached: Option<&CachedPane>,
        ) {
        }

        pub fn is_gpu_live(&self, _i: usize) -> bool {
            false
        }

        pub fn is_dwm_fallback(&self, _i: usize) -> bool {
            false
        }

        pub fn draws_frames(&self) -> bool {
            false
        }

        pub fn supports_gpu_overlay(&self) -> bool {
            false
        }

        pub fn frame_event_name(&self) -> Option<String> {
            None
        }

        pub fn take_notes(&mut self) -> Vec<(usize, String)> {
            Vec::new()
        }

        pub fn set_overlay_ui(
            &self,
            _layer: Option<crate::host::gpu_egui::EguiLayer>,
            delta: &mut eframe::egui::TexturesDelta,
        ) {
            delta.clear();
        }

        pub fn clear_overlay_ui(&self) {}

        pub fn queue_overlay_delta(&self, _delta: &mut eframe::egui::TexturesDelta) -> bool {
            false
        }

        pub fn set_stage_transform(&mut self, _stage: Option<StageTransformArg>) {}

        pub fn swap_underlay_to_overlay(
            &mut self,
            _layer: Option<crate::host::gpu_egui::EguiLayer>,
            _delta: &mut eframe::egui::TexturesDelta,
            _stage: Option<StageTransformArg>,
        ) -> bool {
            false
        }

        pub fn present_seq(&self) -> u64 {
            0
        }

        pub fn wait_for_present(&self, _after: u64, _timeout: Duration) {}

        pub fn take_click(&mut self) -> Option<(i32, i32)> {
            None
        }

        pub fn take_close_requested(&mut self) -> bool {
            false
        }

        pub fn take_resized_bounds(&mut self) -> Option<MonitorBounds> {
            None
        }

        pub fn pointer_into(&self, _i: usize) -> bool {
            false
        }

        pub fn take_cursor_dirty(&self) -> bool {
            false
        }

        pub fn update_unfocused_pointer(&mut self, _overlay_owns: bool, _idle_hide: bool) {}

        pub fn update_focused_pointer(&mut self, _u: &FocusedPointerUpdate<'_>) -> bool {
            false
        }

        pub fn set_shell_cursor(&mut self, _icon: Option<eframe::egui::CursorIcon>) {}

        pub fn take_pointer_change(&mut self) -> Option<(bool, u64)> {
            None
        }

        pub fn source_hwnd(&self, _i: usize) -> Option<isize> {
            None
        }

        pub fn apply_stage_output(
            &mut self,
            _target_m: usize,
            _preview: bool,
            _ctx: &MonitorSyncContext<'_>,
        ) {
        }

        pub fn preview_monitor_panes(
            &mut self,
            _m: usize,
            _target_m: usize,
            _pane_owner: &[Option<usize>],
            _ctx: &MonitorSyncContext<'_>,
        ) {
        }

        pub fn sync_monitor_panes(
            &mut self,
            _m: usize,
            _display_mon: usize,
            _previewing_other: bool,
            _bounds: MonitorBounds,
            _ctx: &MonitorSyncContext<'_>,
        ) {
        }
    }

    pub fn maintain_outputs(
        _outputs: &mut [Option<CompositorOutput>],
        _monitors: &[MonitorBounds],
        _shown: &[PaneRect],
        _pane_mons: &[usize],
        _instances: &[InstanceConn],
        _pending: &[u32],
    ) {
    }

    pub fn cursor_screen(
        _output: Option<&CompositorOutput>,
        _fallback: &PaneFallbackLayout,
        _cached: Option<&CachedPane>,
        _i: usize,
    ) -> Option<(i32, i32)> {
        None
    }

    pub fn pane_projection(
        _output: Option<&CompositorOutput>,
        _fallback: &PaneFallbackLayout,
        _i: usize,
        _live_os: bool,
        _front: bool,
    ) -> PaneProjection {
        PaneProjection::default()
    }

    pub fn activate_window(_hwnd: u64) {}

    pub fn post_close(_hwnd: u64) {}

    pub fn terminate_process(_pid: u32) {}
}

pub(super) use imp::*;

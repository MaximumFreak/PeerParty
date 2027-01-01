use super::*;
use crate::compositor::win;
use crate::gpu::{Gpu, PaneToast, SharedSurface, StageTransform, WakeHandle};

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

/// Replaces `slot` with `next` when the `Arc<PaneToast>` pointer identity differs.
/// Returns `true` when `slot` was updated.
pub(in crate::compositor) fn replace_pane_bitmap(
    slot: &mut Option<Arc<PaneToast>>,
    next: Option<Arc<PaneToast>>,
) -> bool {
    let same = match (&*slot, &next) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    if same {
        return false;
    }
    *slot = next;
    true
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

    pub fn has_frame(&self) -> bool {
        self.ring.is_some() && self.surface.is_some()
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
        let surface = self.surface.clone()?;
        Some(peerparty_companion::CompanionSource {
            pane_index,
            ring: Some(ring),
            surface: Some(surface),
            owns_pane,
        })
    }

    pub fn set_toast(&mut self, toast: Option<Arc<PaneToast>>) -> bool {
        replace_pane_bitmap(&mut self.toast, toast)
    }

    pub fn set_hud(&mut self, hud: Option<Arc<PaneToast>>) -> bool {
        replace_pane_bitmap(&mut self.hud, hud)
    }
}

pub struct PlatformState {
    waiting_scratch: Vec<PaneRect>,
}

impl PlatformState {
    pub fn new(_n_mon: usize) -> Self {
        Self {
            waiting_scratch: Vec::new(),
        }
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
            let persistent = crate::persistent_shell_hwnd();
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
            win::HostWindow::create_for_monitor(cfg.monitor, cfg.bounds, cfg.title, cfg.exe, true)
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
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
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
        layer: Option<peerparty_gfx::gpu_egui::EguiLayer>,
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
        self.0.update_pointer(u)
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
            self.0.preview_pane(super::super::win::PreviewPaneArgs {
                i,
                display_pane,
                fit,
                z,
                rotation: rot,
                aspect,
                viewport: vp,
            });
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
            self.0.preview_pane(super::super::win::PreviewPaneArgs {
                i,
                display_pane,
                fit,
                z,
                rotation: rot,
                aspect,
                viewport: vp,
            });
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
                self.0.preview_pane(super::super::win::PreviewPaneArgs {
                    i,
                    display_pane,
                    fit,
                    z,
                    rotation: rot,
                    aspect,
                    viewport: vp,
                });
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
                self.0.show(super::super::win::ShowPaneArgs {
                    i,
                    source,
                    layout_pane,
                    display_pane,
                    fit,
                    z,
                    rotation: rot,
                    aspect,
                    bounds,
                    viewport: vp,
                });
                if inst.is_gone() {
                    self.0.set_surface(i, None, None);
                }
            }
        }
        self.0.push_panes();
    }
}

pub fn maintain_outputs(
    platform: &mut PlatformState,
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
        if outputs.get(m).is_none_or(Option::is_none) {
            continue;
        }
        let waiting: &[PaneRect] =
            if pending.is_empty() {
                &[]
            } else {
                platform.waiting_scratch.clear();
                platform.waiting_scratch.extend(
                    shown
                        .iter()
                        .enumerate()
                        .skip(instances.len())
                        .map(|(i, &p)| {
                            if pending.contains(&(i as u32))
                                && pane_mons.get(i).copied().unwrap_or(0) == m
                            {
                                p
                            } else {
                                HIDDEN
                            }
                        }),
                );
                &platform.waiting_scratch
            };
        let Some(&bounds) = monitors.get(m) else {
            continue;
        };
        let Some(w) = outputs.get_mut(m).and_then(Option::as_mut) else {
            continue;
        };
        if m > 0 {
            w.0.set_parent_minimized(primary_minimized);
        }
        w.set_session_any_visible(any_visible);
        w.0.maintain(bounds, instances, waiting);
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

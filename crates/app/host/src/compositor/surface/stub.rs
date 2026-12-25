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

    pub fn has_frame(&self) -> bool {
        false
    }

    pub fn companion_source(
        &self,
        _pane_index: usize,
        _owns_pane: bool,
    ) -> Option<peerparty_companion::CompanionSource> {
        None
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

    pub fn attach_migrated_pane(&mut self, _i: usize, _live: bool, _cached: Option<&CachedPane>) {}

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
        _layer: Option<crate::gpu_egui::EguiLayer>,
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
        _layer: Option<crate::gpu_egui::EguiLayer>,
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

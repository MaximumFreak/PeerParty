//! Windows Studio, Shell UI, and Overlay hooks.

use peerparty_layout::LayoutStudio;
use peerparty_shell_ui as shell_ui;

use crate::SessionHost;
use crate::compositor::CompositorWindow;

#[derive(Default)]
pub(crate) struct StudioPlatformState;

impl StudioPlatformState {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn reset(&mut self) {}

    pub(crate) fn clear_other_monitor(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
    ) {
    }

    pub(crate) fn clear_if_changed(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
        _studio: &mut LayoutStudio,
    ) {
    }

    pub(crate) fn record_gpu_monitor(&mut self, _active_mon: usize) {}

    pub(crate) fn on_monitor_recreated(&mut self, _mon: usize, _studio: &mut LayoutStudio) {}

    pub(crate) fn remap_monitors(&mut self, _map_mon: impl Fn(usize) -> Option<usize>) {}

    pub(crate) fn present_software_studio(
        &mut self,
        _compositor: Option<&CompositorWindow>,
        _active_mon: usize,
        _monitor_count: usize,
        _studio: &mut LayoutStudio,
    ) {
    }
}

#[derive(Default)]
pub(crate) struct PerfHudPlatformState {
    pub(crate) hud_gen: Option<u64>,
    pub(crate) hud_pushed: bool,
}

impl PerfHudPlatformState {
    pub(crate) fn invalidate_hud(&mut self) {
        self.hud_gen = None;
    }
}

pub(crate) fn mark_shell_dirty_if_needed(
    _ui: &mut shell_ui::ShellUi,
    _use_gpu: bool,
    _need_snapshot: bool,
) {
}

pub(crate) fn present_shell_frame(
    c: &mut CompositorWindow,
    _ui: &mut shell_ui::ShellUi,
    shell_mon: usize,
    use_gpu: bool,
    gpu_frame: Option<(
        peerparty_gfx::gpu_egui::EguiLayer,
        eframe::egui::TexturesDelta,
    )>,
    stage_arg: Option<([u32; 2], [f32; 4])>,
) -> bool {
    c.set_stage_transform(shell_mon, stage_arg);
    if use_gpu && let Some((layer, delta)) = gpu_frame {
        c.set_overlay_ui(shell_mon, Some(layer), delta);
    }
    false
}

pub(crate) fn clear_pane_toast(compositor: Option<&mut CompositorWindow>, i: usize) {
    if let Some(c) = compositor {
        c.set_pane_toast(i, None);
    }
}

pub(crate) fn uses_compositor_overlay(
    _compositor: Option<&CompositorWindow>,
    _shell_monitor: Option<usize>,
    _i: usize,
) -> bool {
    false
}

pub(crate) fn needs_software_recomposite(_host: &SessionHost, _i: usize) -> bool {
    false
}

pub(crate) fn present_composited_panes(_host: &SessionHost, _i: usize) -> Option<usize> {
    None
}

pub(crate) fn on_pane_overlay_hidden_fallback(_host: &mut SessionHost, _i: usize) {}

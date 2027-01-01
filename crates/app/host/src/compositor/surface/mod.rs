use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use peerparty_protocol::input_shm::{CursorBitmapSlot, PaneProjection};
use peerparty_protocol::session::{PaneFit, PaneRect, PaneSlot, VirtualAspect};

use super::{HIDDEN, MonitorBounds};
use crate::instance::InstanceConn;
use peerparty_gfx::ring::RingBlock;

pub(super) type StageTransformArg = ([u32; 2], [f32; 4]);

#[expect(dead_code, reason = "shared config fields used per platform backend")]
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

#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "shared config fields used per platform backend")
)]
pub(super) struct MonitorSyncContext<'a> {
    pub(super) instances: &'a [InstanceConn],
    pub(super) target_mons: &'a [usize],
    pub(super) layout_sizes: &'a [PaneRect],
    pub(super) shown: &'a [PaneRect],
    pub(super) slots: &'a [PaneSlot],
    pub(super) cached_panes: &'a [CachedPane],
}

#[cfg_attr(
    not(windows),
    expect(dead_code, reason = "shared config fields used per platform backend")
)]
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

#[cfg_attr(
    windows,
    expect(dead_code, reason = "shared config fields used per platform backend")
)]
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
mod windows;
#[cfg(windows)]
pub(super) use windows::{
    CachedPane, CompositorOutput, FrameHandle, PlatformState, activate_window, cursor_screen,
    maintain_outputs, pane_projection, post_close, replace_pane_bitmap, terminate_process,
};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub(super) use unix::{
    CachedPane, CompositorOutput, FrameHandle, PlatformState, activate_window, cursor_screen,
    maintain_outputs, pane_projection, post_close, terminate_process,
};

#[cfg(not(any(windows, unix)))]
compile_error!("peerparty_host requires Windows or Unix");

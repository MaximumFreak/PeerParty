//! Shared Linux compositor state types and pure helpers used by `x11`, `wayland`,
//! and `linux_present` without introducing import cycles between display backends.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};

use peerparty_base::sync::Mutex;
use peerparty_gfx::dmabuf::{DmabufHostCaps, DmabufReceiver};
use peerparty_gfx::gpu_egui::{EguiLayer, EguiTextureCache, TexturesDelta};
use peerparty_gfx::ring::{PixelFrames, RingBlock};
use peerparty_gfx::vkblit::OverlayPixels;
use peerparty_protocol::session::PaneRect;
use peerparty_rt::display::MonitorBounds;

use crate::x11::common::lock;
use crate::x11::input::WakePipe;

/// Syncs `shared.bounds` and `shared.resized` to the realized Vulkan swapchain extent after
/// an `OUT_OF_DATE` or `SUBOPTIMAL` rebuild so `CompositorWindow::tick()` recalculates pane
/// and overlay dimensions without waiting for a separate `ConfigureNotify`.
pub(crate) fn sync_swap_extent(shared: &Shared, size: (u32, u32)) -> bool {
    let mut bnd = lock(&shared.bounds);
    if bnd.width != size.0 || bnd.height != size.1 {
        bnd.width = size.0;
        bnd.height = size.1;
        drop(bnd);
        shared.resized.store(true, Ordering::Release);
        return true;
    }
    false
}

/// Whether replacing `old` with `new` should clear `FLAG_COMPOSITOR_LIVE` and stop reading
/// `old.ring`. Never detaches rings owned by another monitor (`old_preview`) or live host
/// rings temporarily hidden while previewing another monitor (`new_preview`).
pub(crate) fn should_detach_old_ring(
    old_preview: bool,
    new_preview: bool,
    same_frames: bool,
    new_has_frames: bool,
) -> bool {
    !old_preview && !new_preview && !same_frames && !new_has_frames
}

/// A pane the window draws: where, its UV crop, Z-order, clockwise 90° rotation, and the copy's frames and ring.
#[derive(Clone)]
pub(crate) struct Want {
    pub(crate) dest: PaneRect,
    pub(crate) uv: [f32; 4],
    pub(crate) z: u8,
    pub(crate) rotation: u8,
    pub(crate) ring: Option<Arc<RingBlock>>,
    pub(crate) frames: Option<Arc<PixelFrames>>,
    pub(crate) dmabuf: Option<Arc<DmabufReceiver>>,
    /// True when borrowing another monitor's pane for cross-monitor Live Stage preview:
    /// never mutates ring ownership flags (`FLAG_COMPOSITOR_LIVE`/`FLAG_HIDDEN`/`stop_reading`/`presented`).
    pub(crate) preview: bool,
}

/// Maximum queued `egui` texture deltas before dropping the oldest entry so a stalled
/// render thread cannot grow memory unboundedly.
pub(crate) const MAX_PENDING_DELTAS: usize = 64;

#[derive(Default)]
pub(crate) struct EguiOverlayState {
    pub(crate) rev: u64,
    pub(crate) layer: Option<Arc<EguiLayer>>,
    pub(crate) deltas: Vec<TexturesDelta>,
}

impl EguiOverlayState {
    pub(crate) fn push_delta(&mut self, delta: TexturesDelta) {
        if delta.is_empty() {
            return;
        }
        if self.deltas.len() >= MAX_PENDING_DELTAS {
            let drop_count = self.deltas.len() - MAX_PENDING_DELTAS + 1;
            self.deltas.drain(0..drop_count);
        }
        self.deltas.push(delta);
    }
}

#[derive(Default)]
pub(crate) struct OverlayStageState {
    pub(crate) overlay: (u64, Option<Arc<OverlayPixels>>),
    pub(crate) egui_overlay: EguiOverlayState,
    pub(crate) stage: StageState,
}

#[derive(Default)]
pub(crate) struct ToastState {
    pub(crate) toast: (u64, Option<Arc<OverlayPixels>>),
    pub(crate) egui_toast: EguiOverlayState,
}

pub(crate) type StageState = (u64, Option<((u32, u32), [f32; 4])>);

pub(crate) struct Shared {
    pub(crate) want_rev: AtomicU64,
    pub(crate) want: Mutex<(u64, Vec<Want>)>,
    pub(crate) live: Mutex<Vec<bool>>,
    pub(crate) overlay_stage_rev: AtomicU64,
    pub(crate) overlay_stage: Mutex<OverlayStageState>,
    pub(crate) toast_state_rev: AtomicU64,
    pub(crate) toast_state: Mutex<ToastState>,
    pub(crate) supports_gpu_egui: AtomicBool,
    pub(crate) host_dmabuf_caps: Mutex<Option<DmabufHostCaps>>,
    pub(crate) bounds: Mutex<MonitorBounds>,
    pub(crate) origin_x: AtomicI32,
    pub(crate) origin_y: AtomicI32,
    pub(crate) pending_bounds: Mutex<Option<MonitorBounds>>,
    pub(crate) pending_warp: Mutex<Option<(i32, i32)>>,
    pub(crate) xid: AtomicU64,
    /// Live Wayland `wp_fractional_scale_v1` numerator in 120ths (`0` = X11/unknown).
    pub(crate) live_scale_120: AtomicU32,
    pub(crate) click: Mutex<Option<(i32, i32)>>,
    pub(crate) session_any_visible: AtomicBool,
    pub(crate) hide_cursor: AtomicBool,
    pub(crate) idle_hide_cursor: AtomicBool,
    pub(crate) sync_interval: AtomicU8,
    pub(crate) upscale: AtomicBool,
    pub(crate) refresh_hz: AtomicU32,
    pub(crate) resized: AtomicBool,
    pub(crate) close: AtomicBool,
    pub(crate) quit: AtomicBool,
    pub(crate) wake: Option<WakePipe>,
}

impl Shared {
    pub(crate) fn cached_origin(&self) -> (i32, i32) {
        (
            self.origin_x.load(Ordering::Acquire),
            self.origin_y.load(Ordering::Acquire),
        )
    }

    pub(crate) fn wake(&self) {
        if let Some(w) = &self.wake {
            w.wake();
        }
    }
}

/// Resolves the active RGBA overlay layer for Vulkan compositing: a full UI overlay
/// (`ShellUi`, `LayoutStudio`, or Compact Overlay) always takes precedence over the
/// lightweight corner-toast fallback.
pub(crate) fn effective_overlay<'a>(
    overlay: Option<&'a OverlayPixels>,
    toast: Option<&'a OverlayPixels>,
) -> Option<&'a OverlayPixels> {
    overlay.or(toast)
}

/// Resolves the active native GPU `egui` layer for Vulkan compositing: a full UI overlay
/// (`ShellUi`, `LayoutStudio`, or Compact Overlay — GPU or CPU fallback) always takes
/// precedence over the lightweight GPU Performance HUD / corner-toast layer.
pub(crate) fn effective_egui_layer<'a>(
    overlay: Option<(&'a EguiLayer, u64, &'a EguiTextureCache)>,
    overlay_pixels_active: bool,
    toast: Option<(&'a EguiLayer, u64, &'a EguiTextureCache)>,
) -> Option<(&'a EguiLayer, u64, &'a EguiTextureCache)> {
    if overlay.is_some() {
        overlay
    } else if overlay_pixels_active {
        None
    } else {
        toast
    }
}

/// Applies non-extent fields of a `pending_bounds` update (`dpi`, plus `x`/`y` when moved)
/// without overwriting `(width, height)` before the WM processes the resize and delivers
/// `ConfigureNotify` or `VK_ERROR_OUT_OF_DATE_KHR`.
pub(crate) fn apply_pending_bounds_update(
    shared: &Shared,
    next: MonitorBounds,
    geom_changed: bool,
) {
    let mut bnd = lock(&shared.bounds);
    let origin_changed = geom_changed && (bnd.x != next.x || bnd.y != next.y);
    if geom_changed {
        bnd.x = next.x;
        bnd.y = next.y;
        shared.origin_x.store(next.x, Ordering::Release);
        shared.origin_y.store(next.y, Ordering::Release);
    }
    bnd.dpi = next.dpi;
    drop(bnd);
    if origin_changed {
        shared.resized.store(true, Ordering::Release);
    }
}

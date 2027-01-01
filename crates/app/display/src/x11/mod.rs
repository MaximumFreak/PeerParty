//! The Linux session's window (compositor.rs): an X11 borderless/fullscreen window per
//! active monitor that draws its copies' frames itself via Vulkan (vkblit.rs), supporting
//! multi-monitor placement, Fit/Fill UV crops, Picture-in-Picture Z-order, RingHeader
//! frame pacing, alpha-composited Layout Studio overlays, and X11 keyboard/mouse events.
//!
//! Under Gamescope (SteamOS Game Mode) and Wayland desktops (KDE Plasma / GNOME), it runs
//! via XWayland cleanly alongside Proton games. libX11 and libvulkan are loaded dynamically
//! at run time.

mod common;
mod event_loop;
mod ffi;
mod focus;
mod gamescope;
mod gamescope_types;
mod input;
mod swapchain;
#[cfg(test)]
mod tests;

use peerparty_base::sync::Mutex;
use std::ffi::CString;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use peerparty_protocol::session::PaneRect;

use peerparty_gfx::dmabuf::{DmabufHostCaps, DmabufReceiver};
use peerparty_gfx::gpu_egui::{EguiLayer, EguiTextureCache, TexturesDelta};
use peerparty_gfx::ring::{PixelFrames, RingBlock};
use peerparty_gfx::vkblit::OverlayPixels;
use peerparty_rt::display::MonitorBounds;

pub(super) use focus::{
    WaylandWindowGuard, set_wayland_focus, should_hide_x11_cursor, wayland_any_focused,
};
pub use focus::{peer_focused, set_session_pids};
pub use gamescope::gamescope_steam_overlay_active;
pub(super) use gamescope::{demote_xwayland_game_windows, pane_became_live};
pub use gamescope::{minimize_steam_windows, set_gamescope_app_focus};
use input::WakePipe;
pub(super) use input::push_forwarded;
pub use input::{ForwardedInput, discard_input_for_monitor, drain_input};
pub(super) use swapchain::{
    OUT_OF_DATE, PresentInfo, SUBOPTIMAL, Swap, SwapFns, VK_PRESENT_MODE_MAILBOX_KHR, drop_swap,
    make_swap_for, present_mode_name, vsync_divisor_interval_for,
};

pub(super) use common::lock;

/// Syncs `shared.bounds` and `shared.resized` to the realized Vulkan swapchain extent after
/// an `OUT_OF_DATE` or `SUBOPTIMAL` rebuild so `CompositorWindow::tick()` recalculates pane
/// and overlay dimensions without waiting for a separate `ConfigureNotify`.
pub(super) fn sync_swap_extent(shared: &Shared, size: (u32, u32)) -> bool {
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

/// Syncs `shared.bounds.(x, y)` and flags `shared.resized` when the window's root-relative
/// origin changes (covering both synthetic ICCCM and unreparented XWayland `ConfigureNotify`).
fn update_bounds_origin(shared: &Shared, x: i32, y: i32) -> bool {
    let mut bnd = lock(&shared.bounds);
    if bnd.x != x || bnd.y != y {
        bnd.x = x;
        bnd.y = y;
        shared.origin_x.store(x, Ordering::Release);
        shared.origin_y.store(y, Ordering::Release);
        drop(bnd);
        shared.resized.store(true, Ordering::Release);
        return true;
    }
    false
}

/// Whether replacing `old` with `new` should clear `FLAG_COMPOSITOR_LIVE` and stop reading
/// `old.ring`. Never detaches rings owned by another monitor (`old_preview`) or live host
/// rings temporarily hidden while previewing another monitor (`new_preview`).
pub(super) fn should_detach_old_ring(
    old_preview: bool,
    new_preview: bool,
    same_frames: bool,
    new_has_frames: bool,
) -> bool {
    !old_preview && !new_preview && !same_frames && !new_has_frames
}

/// A pane the window draws: where, its UV crop, Z-order, clockwise 90° rotation, and the copy's frames and ring.
#[derive(Clone)]
pub(super) struct Want {
    pub(super) dest: PaneRect,
    pub(super) uv: [f32; 4],
    pub(super) z: u8,
    pub(super) rotation: u8,
    pub(super) ring: Option<Arc<RingBlock>>,
    pub(super) frames: Option<Arc<PixelFrames>>,
    pub(super) dmabuf: Option<Arc<DmabufReceiver>>,
    /// True when borrowing another monitor's pane for cross-monitor Live Stage preview:
    /// never mutates ring ownership flags (`FLAG_COMPOSITOR_LIVE`/`FLAG_HIDDEN`/`stop_reading`/`presented`).
    pub(super) preview: bool,
}

/// Maximum queued `egui` texture deltas before dropping the oldest entry so a stalled
/// render thread cannot grow memory unboundedly.
pub(super) const MAX_PENDING_DELTAS: usize = 64;

#[derive(Default)]
pub(super) struct EguiOverlayState {
    pub(super) rev: u64,
    pub(super) layer: Option<Arc<EguiLayer>>,
    pub(super) deltas: Vec<TexturesDelta>,
}

impl EguiOverlayState {
    pub(super) fn push_delta(&mut self, delta: TexturesDelta) {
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
pub(super) struct OverlayStageState {
    pub(super) overlay: (u64, Option<Arc<OverlayPixels>>),
    pub(super) egui_overlay: EguiOverlayState,
    pub(super) stage: StageState,
}

#[derive(Default)]
pub(super) struct ToastState {
    pub(super) toast: (u64, Option<Arc<OverlayPixels>>),
    pub(super) egui_toast: EguiOverlayState,
}

pub(super) struct Shared {
    pub(super) want_rev: AtomicU64,
    pub(super) want: Mutex<(u64, Vec<Want>)>,
    pub(super) live: Mutex<Vec<bool>>,
    pub(super) overlay_stage_rev: AtomicU64,
    pub(super) overlay_stage: Mutex<OverlayStageState>,
    pub(super) toast_state_rev: AtomicU64,
    pub(super) toast_state: Mutex<ToastState>,
    pub(super) supports_gpu_egui: AtomicBool,
    pub(super) host_dmabuf_caps: Mutex<Option<DmabufHostCaps>>,
    pub(super) bounds: Mutex<MonitorBounds>,
    pub(super) origin_x: AtomicI32,
    pub(super) origin_y: AtomicI32,
    pub(super) pending_bounds: Mutex<Option<MonitorBounds>>,
    pub(super) pending_warp: Mutex<Option<(i32, i32)>>,
    pub(super) xid: AtomicU64,
    /// Live Wayland `wp_fractional_scale_v1` numerator in 120ths (`0` = X11/unknown).
    pub(super) live_scale_120: AtomicU32,
    pub(super) click: Mutex<Option<(i32, i32)>>,
    pub(super) session_any_visible: AtomicBool,
    pub(super) hide_cursor: AtomicBool,
    pub(super) idle_hide_cursor: AtomicBool,
    pub(super) sync_interval: AtomicU8,
    pub(super) upscale: AtomicBool,
    pub(super) refresh_hz: AtomicU32,
    pub(super) resized: AtomicBool,
    pub(super) close: AtomicBool,
    pub(super) quit: AtomicBool,
    pub(super) wake: Option<WakePipe>,
}

impl Shared {
    pub(super) fn cached_origin(&self) -> (i32, i32) {
        (
            self.origin_x.load(Ordering::Acquire),
            self.origin_y.load(Ordering::Acquire),
        )
    }

    fn wake(&self) {
        if let Some(w) = &self.wake {
            w.wake();
        }
    }
}

pub(super) type StageState = (u64, Option<((u32, u32), [f32; 4])>);
type SurfaceEntry = (Option<Arc<RingBlock>>, Option<Arc<PixelFrames>>, bool);

/// The window and its drawing thread.
pub struct LinuxWindow {
    monitor: usize,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    surfaces: Vec<SurfaceEntry>,
    dmabufs: Vec<Option<Arc<DmabufReceiver>>>,
    panes: Vec<(PaneRect, [f32; 4], u8, u8)>,
}

impl LinuxWindow {
    /// A borderless/fullscreen window placed on `bounds` titled `title`, trying native
    /// Wayland (`VK_KHR_wayland_surface` + `wp_fractional_scale_v1` + `wp_viewporter`)
    /// when available and falling back seamlessly to X11/XWayland.
    pub fn open_named(
        monitor: usize,
        bounds: MonitorBounds,
        output_name: Option<&str>,
        title: &str,
    ) -> Option<LinuxWindow> {
        let make_shared = || {
            Arc::new(Shared {
                want_rev: AtomicU64::new(0),
                want: Mutex::new((0, Vec::new())),
                live: Mutex::new(Vec::new()),
                overlay_stage_rev: AtomicU64::new(0),
                overlay_stage: Mutex::new(OverlayStageState::default()),
                toast_state_rev: AtomicU64::new(0),
                toast_state: Mutex::new(ToastState::default()),
                supports_gpu_egui: AtomicBool::new(false),
                host_dmabuf_caps: Mutex::new(None),
                bounds: Mutex::new(bounds),
                origin_x: AtomicI32::new(bounds.x),
                origin_y: AtomicI32::new(bounds.y),
                pending_bounds: Mutex::new(None),
                pending_warp: Mutex::new(None),
                xid: AtomicU64::new(0),
                live_scale_120: AtomicU32::new(0),
                click: Mutex::new(None),
                session_any_visible: AtomicBool::new(false),
                hide_cursor: AtomicBool::new(false),
                idle_hide_cursor: AtomicBool::new(false),
                sync_interval: AtomicU8::new(1),
                upscale: AtomicBool::new(true),
                refresh_hz: AtomicU32::new(60),
                resized: AtomicBool::new(false),
                close: AtomicBool::new(false),
                quit: AtomicBool::new(false),
                wake: WakePipe::new(),
            })
        };
        if peerparty_rt::linux_display::use_native_wayland() {
            let shared = make_shared();
            let (tx, rx) = mpsc::channel::<bool>();
            let s = shared.clone();
            let title_owned = title.replace('\0', "");
            let out_owned = output_name.map(str::to_string);
            if let Ok(thread) = std::thread::Builder::new()
                .name("peerparty-wayland".into())
                .spawn(move || {
                    super::wayland::run(
                        &s,
                        monitor,
                        bounds,
                        out_owned.as_deref(),
                        &title_owned,
                        &tx,
                    );
                })
            {
                if rx.recv_timeout(Duration::from_secs(5)).unwrap_or(false) {
                    return Some(LinuxWindow {
                        monitor,
                        shared,
                        thread: Some(thread),
                        surfaces: Vec::new(),
                        dmabufs: Vec::new(),
                        panes: Vec::new(),
                    });
                }
                shared.quit.store(true, Ordering::Release);
                shared.wake();
                let _ = thread.join();
                eprintln!(
                    "peerparty: session: native Wayland compositor unavailable on mon {monitor}; falling back to X11/XWayland"
                );
            }
        }
        let shared = make_shared();
        let (tx, rx) = mpsc::channel::<bool>();
        let s = shared.clone();
        let title = CString::new(title.replace('\0', "")).unwrap_or_default();
        let thread = std::thread::Builder::new()
            .name("peerparty-compositor".into())
            .spawn(move || event_loop::run(&s, monitor, bounds, &title, &tx))
            .ok()?;
        if !rx.recv_timeout(Duration::from_secs(10)).unwrap_or(false) {
            shared.quit.store(true, Ordering::Release);
            shared.wake();
            let _ = thread.join();
            eprintln!(
                "peerparty: session: no window of its own (no X display, or no Vulkan device that can show one); the copies show themselves"
            );
            return None;
        }
        Some(LinuxWindow {
            monitor,
            shared,
            thread: Some(thread),
            surfaces: Vec::new(),
            dmabufs: Vec::new(),
            panes: Vec::new(),
        })
    }

    /// Index of the monitor hosting this compositor window.
    pub fn monitor(&self) -> usize {
        self.monitor
    }

    /// Returns live Wayland `wp_fractional_scale_v1` scale factor (`Some(scale)`) when
    /// running natively on Wayland, or `None` on X11/XWayland.
    pub fn live_scale(&self) -> Option<f32> {
        let s120 = self.shared.live_scale_120.load(Ordering::Acquire);
        (s120 > 0).then_some(s120 as f32 / 120.0)
    }

    /// X11 Window ID or opaque native Wayland surface token (0 if closed).
    pub fn xid(&self) -> u64 {
        self.shared.xid.load(Ordering::Acquire)
    }

    /// Drawn `(dest_rect, uv, rotation)` of pane `i` inside this window's client area.
    pub fn pane_dest_uv_rot(&self, i: usize) -> Option<(PaneRect, [f32; 4], u8)> {
        self.panes.get(i).map(|&(dest, uv, _, rot)| (dest, uv, rot))
    }

    /// Warps the real X11 pointer into the middle of pane `i` on this monitor when it is
    /// currently outside pane `i`'s screen rectangle.
    pub fn pointer_into(&self, i: usize) -> bool {
        let Some(&(dest, _, _, _)) = self.panes.get(i) else {
            return false;
        };
        if dest.width == 0 || dest.height == 0 {
            return false;
        }
        let bnd = self.client_bounds();
        let left = bnd.x.saturating_add(dest.x);
        let top = bnd.y.saturating_add(dest.y);
        let right = left.saturating_add(dest.width as i32);
        let bottom = top.saturating_add(dest.height as i32);
        if let Some((ax, ay)) = crate::unix::input::last_cursor_pos_on(self.monitor)
            && (left..right).contains(&ax)
            && (top..bottom).contains(&ay)
        {
            return false;
        }
        let cx = dest.x.saturating_add((dest.width / 2) as i32);
        let cy = dest.y.saturating_add((dest.height / 2) as i32);
        *lock(&self.shared.pending_warp) = Some((cx, cy));
        crate::unix::input::record_cursor_pos_on(
            self.monitor,
            bnd.x.saturating_add(cx),
            bnd.y.saturating_add(cy),
        );
        self.shared.wake();
        true
    }

    /// The window's bounds now (preserving its monitor's origin and DPI).
    pub fn client_bounds(&self) -> MonitorBounds {
        *lock(&self.shared.bounds)
    }

    /// Repositions and resizes this compositor window in place when its hosting monitor's
    /// bounds shift (e.g., Steam Deck docking/undocking) without tearing down the X11
    /// window, Vulkan device, or live game rings.
    pub fn move_to_bounds(&self, bounds: MonitorBounds) {
        *lock(&self.shared.pending_bounds) = Some(bounds);
        self.shared.wake();
    }

    /// Whether it was resized since the last look.
    pub fn take_resized(&self) -> bool {
        self.shared.resized.swap(false, Ordering::AcqRel)
    }

    /// Last primary mouse click in client coordinates on this window (if any).
    pub fn take_click(&self) -> Option<(i32, i32)> {
        lock(&self.shared.click).take()
    }

    /// Returns `true` if a window-close request was received since the last call.
    pub fn take_close_requested(&self) -> bool {
        self.shared.close.swap(false, Ordering::AcqRel)
    }

    /// Whether this window's Vulkan swap chain supports native GPU `egui` compositing.
    pub fn supports_gpu_overlay(&self) -> bool {
        self.shared.supports_gpu_egui.load(Ordering::Acquire)
    }

    /// Sets or clears the native GPU `egui` UI overlay layer (`ShellUi`, `LayoutStudio`,
    /// or Compact Overlay) and queues any associated texture deltas.
    pub fn set_overlay_ui(&self, layer: Option<EguiLayer>, delta: TexturesDelta) {
        let layer = layer.map(Arc::new);
        let render_alive = self.shared.xid.load(Ordering::Acquire) != 0;
        let _prev = {
            let mut os = lock(&self.shared.overlay_stage);
            if layer.is_some() && os.overlay.1.is_some() {
                os.overlay.0 = os.overlay.0.wrapping_add(1);
                os.overlay.1 = None;
            }
            if render_alive {
                os.egui_overlay.push_delta(delta);
            }
            os.egui_overlay.rev = os.egui_overlay.rev.wrapping_add(1);
            let prev = std::mem::replace(&mut os.egui_overlay.layer, layer);
            self.shared
                .overlay_stage_rev
                .fetch_add(1, Ordering::Release);
            prev
        };
        self.shared.wake();
    }

    /// Atomically updates both the native GPU `egui` overlay layer and the stage zoom
    /// transform before a single wake so zoomed game panes and `ShellUi` never tear by a frame.
    pub fn set_overlay_ui_and_stage(
        &self,
        layer: Option<EguiLayer>,
        delta: TexturesDelta,
        stage: Option<((u32, u32), [f32; 4])>,
    ) {
        let layer = layer.map(Arc::new);
        let render_alive = self.shared.xid.load(Ordering::Acquire) != 0;
        let _prev = {
            let mut os = lock(&self.shared.overlay_stage);
            if os.stage.1 != stage {
                os.stage.0 = os.stage.0.wrapping_add(1);
                os.stage.1 = stage;
            }
            if layer.is_some() && os.overlay.1.is_some() {
                os.overlay.0 = os.overlay.0.wrapping_add(1);
                os.overlay.1 = None;
            }
            if render_alive {
                os.egui_overlay.push_delta(delta);
            }
            os.egui_overlay.rev = os.egui_overlay.rev.wrapping_add(1);
            let prev = std::mem::replace(&mut os.egui_overlay.layer, layer);
            self.shared
                .overlay_stage_rev
                .fetch_add(1, Ordering::Release);
            prev
        };
        self.shared.wake();
    }

    /// Queues an `egui` texture delta without waking the render thread (offscreen warmup).
    pub fn queue_overlay_delta(&self, delta: TexturesDelta) {
        if delta.is_empty() || self.shared.xid.load(Ordering::Acquire) == 0 {
            return;
        }
        let mut os = lock(&self.shared.overlay_stage);
        os.egui_overlay.push_delta(delta);
        self.shared
            .overlay_stage_rev
            .fetch_add(1, Ordering::Release);
    }

    /// Clears both the native GPU `egui` overlay and any CPU pixel overlay fallback.
    pub fn clear_overlay_ui(&self) {
        let mut changed = false;
        {
            let mut os = lock(&self.shared.overlay_stage);
            if os.overlay.1.is_some() {
                os.overlay.0 = os.overlay.0.wrapping_add(1);
                os.overlay.1 = None;
                changed = true;
            }
            if os.egui_overlay.layer.is_some() {
                os.egui_overlay.rev = os.egui_overlay.rev.wrapping_add(1);
                os.egui_overlay.layer = None;
                changed = true;
            }
            if changed {
                self.shared
                    .overlay_stage_rev
                    .fetch_add(1, Ordering::Release);
            }
        }
        if changed {
            self.shared.wake();
        }
    }

    /// Sets or clears the alpha-blended UI overlay (Layout Studio / Overlay) drawn on top
    /// of all panes on this window's Vulkan swap chain.
    pub fn set_overlay_pixels(&self, overlay: Option<Arc<OverlayPixels>>) {
        {
            let mut os = lock(&self.shared.overlay_stage);
            if overlay.is_some() && os.egui_overlay.layer.is_some() {
                os.egui_overlay.rev = os.egui_overlay.rev.wrapping_add(1);
                os.egui_overlay.layer = None;
            }
            os.overlay.0 = os.overlay.0.wrapping_add(1);
            os.overlay.1 = overlay;
            self.shared
                .overlay_stage_rev
                .fetch_add(1, Ordering::Release);
        }
        self.shared.wake();
    }

    /// Sets or clears the lightweight native GPU `egui` Performance HUD / corner-toast
    /// layer drawn when no full `ShellUi`, `LayoutStudio`, or Compact Overlay is active.
    pub fn set_toast_ui(&self, layer: Option<EguiLayer>, delta: TexturesDelta) {
        set_shared_toast_ui(&self.shared, layer, delta);
    }

    /// Sets or clears the lightweight corner-toast fallback layer drawn when no full
    /// `ShellUi`, `LayoutStudio`, or Compact Overlay (`overlay`) is active on this window.
    pub fn set_toast_pixels(&self, toast: Option<Arc<OverlayPixels>>) {
        set_shared_toast_pixels(&self.shared, toast);
    }

    /// Sets or clears the zoomed-out stage viewport transform for Layer 1 panes without
    /// resizing the running games.
    pub fn set_stage_transform(&self, stage: Option<((u32, u32), [f32; 4])>) {
        let mut os = lock(&self.shared.overlay_stage);
        if os.stage.1 != stage {
            os.stage.0 = os.stage.0.wrapping_add(1);
            os.stage.1 = stage;
            self.shared
                .overlay_stage_rev
                .fetch_add(1, Ordering::Release);
            drop(os);
            self.shared.wake();
        }
    }

    /// Updates both the overlay pixel layer and the stage zoom transform before a single
    /// wake so zoomed game panes and the ShellUi stage bezel never desync by a frame.
    pub fn set_overlay_and_stage(
        &self,
        overlay: Option<Arc<OverlayPixels>>,
        stage: Option<((u32, u32), [f32; 4])>,
    ) {
        {
            let mut os = lock(&self.shared.overlay_stage);
            if os.stage.1 != stage {
                os.stage.0 = os.stage.0.wrapping_add(1);
                os.stage.1 = stage;
            }
            if overlay.is_some() && os.egui_overlay.layer.is_some() {
                os.egui_overlay.rev = os.egui_overlay.rev.wrapping_add(1);
                os.egui_overlay.layer = None;
            }
            os.overlay.0 = os.overlay.0.wrapping_add(1);
            os.overlay.1 = overlay;
            self.shared
                .overlay_stage_rev
                .fetch_add(1, Ordering::Release);
        }
        self.shared.wake();
    }

    /// Updates whether any pane across the whole session is currently visible (so zooming
    /// on Monitor 0 still sets `FLAG_HIDDEN` on Monitor 1's hidden panes).
    pub fn set_session_any_visible(&self, any: bool) {
        self.shared
            .session_any_visible
            .store(any, Ordering::Release);
    }

    /// Hides or restores the native X11 cursor over this monitor's compositor window
    /// (preventing a double cursor when `ShellUi` / `LayoutStudio` draws its own pointer
    /// or hiding the desktop arrow during controller-idle / hidden-cursor gameplay).
    pub fn set_cursor_hidden(&self, hidden: bool, idle_hide: bool) {
        let hide_changed = self.shared.hide_cursor.swap(hidden, Ordering::AcqRel) != hidden;
        let idle_changed = self
            .shared
            .idle_hide_cursor
            .swap(idle_hide, Ordering::AcqRel)
            != idle_hide;
        if hide_changed || idle_changed {
            self.shared.wake();
        }
    }

    /// Sets the Vulkan swapchain VSync preference (`0` = IMMEDIATE/MAILBOX when supported,
    /// `1` = FIFO VSync, `2`/`3`/`4` = FIFO VSync paced to 1/2, 1/3, or 1/4 of refresh).
    pub fn set_sync_interval(&self, interval: u8) {
        self.shared
            .sync_interval
            .store(interval.min(4), Ordering::Release);
        self.shared.wake();
    }

    /// Enables or disables GPU Contrast Adaptive Sharpening (CAS) on upscaled panes.
    pub fn set_upscale(&self, upscale: bool) {
        if self.shared.upscale.swap(upscale, Ordering::AcqRel) != upscale {
            self.shared.wake();
        }
    }

    /// Updates the hosting monitor's refresh rate (Hz) used to pace fractional VSync
    /// divisors (`1/2`, `1/3`, `1/4`) in FIFO present mode.
    pub fn set_refresh_hz(&self, hz: u32) {
        self.shared
            .refresh_hz
            .store(hz.clamp(30, 480), Ordering::Release);
    }

    /// Copy `i`'s frames (None: it has none to show), and its ring block.
    pub fn set_pixels(
        &mut self,
        i: usize,
        frames: Option<Arc<PixelFrames>>,
        ring: Option<Arc<RingBlock>>,
    ) {
        self.set_pixels_inner(i, frames, ring, false);
    }

    /// Borrows or clears another monitor's copy `i` for cross-monitor Live Stage preview
    /// without altering the owning monitor's ring flags or reader state.
    pub fn set_preview_pixels(
        &mut self,
        i: usize,
        frames: Option<Arc<PixelFrames>>,
        ring: Option<Arc<RingBlock>>,
    ) {
        self.set_pixels_inner(i, frames, ring, true);
    }

    /// Attaches or clears pane `i`'s zero-copy DMA-BUF receiver, binding any already-attached
    /// `RingBlock` and registering a wake callback so incoming frames render immediately.
    pub fn set_dmabuf(&mut self, i: usize, dmabuf: Option<Arc<DmabufReceiver>>) {
        if self.dmabufs.len() <= i {
            self.dmabufs.resize(i + 1, None);
        }
        let Some(slot) = self.dmabufs.get_mut(i) else {
            return;
        };
        let same = match (slot.as_ref(), &dmabuf) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        if let Some(old) = slot.take() {
            old.set_wake(None);
            old.bind_ring(None);
        }
        if let Some(d) = &dmabuf {
            let ring = self
                .surfaces
                .get(i)
                .filter(|(_, _, preview)| !preview)
                .and_then(|(r, _, _)| r.clone());
            d.bind_ring(ring);
            if let Some(caps) = lock(&self.shared.host_dmabuf_caps).clone() {
                d.set_host_caps(Some(caps));
            }
            let s = self.shared.clone();
            d.set_wake(Some(Arc::new(move || s.wake())));
        }
        *slot = dmabuf;
        self.push();
    }

    fn set_pixels_inner(
        &mut self,
        i: usize,
        frames: Option<Arc<PixelFrames>>,
        ring: Option<Arc<RingBlock>>,
        preview: bool,
    ) {
        if self.surfaces.len() <= i {
            self.surfaces.resize(i + 1, (None, None, false));
        }
        let Some(slot) = self.surfaces.get_mut(i) else {
            return;
        };
        let same_ring = match (&slot.0, &ring) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        let same_frames = match (&slot.1, &frames) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if same_ring && same_frames && slot.2 == preview {
            return;
        }
        *slot = (ring, frames, preview);
        if !preview && let Some(d) = self.dmabufs.get(i).and_then(Option::as_ref) {
            d.bind_ring(slot.0.clone());
        }
        self.push();
    }

    /// Where each copy is shown (in the window), with full UV crop, Z-order, and rotation.
    pub fn show_panes(&mut self, panes: Vec<(PaneRect, [f32; 4], u8, u8)>) {
        if panes != self.panes {
            self.panes = panes;
            self.push();
        }
    }

    fn push(&self) {
        let n = self
            .panes
            .len()
            .max(self.surfaces.len())
            .max(self.dmabufs.len());
        let wants: Vec<Want> = (0..n)
            .map(|i| {
                let (ring, frames, preview) =
                    self.surfaces.get(i).cloned().unwrap_or((None, None, false));
                let dmabuf = self.dmabufs.get(i).cloned().flatten();
                let (dest, uv, z, rotation) = self.panes.get(i).copied().unwrap_or((
                    PaneRect {
                        x: 0,
                        y: 0,
                        width: 0,
                        height: 0,
                    },
                    [0.0, 0.0, 1.0, 1.0],
                    0,
                    0,
                ));
                Want {
                    dest,
                    uv,
                    z,
                    rotation,
                    ring,
                    frames,
                    dmabuf,
                    preview,
                }
            })
            .collect();
        let mut w = lock(&self.shared.want);
        w.0 += 1;
        w.1 = wants;
        self.shared.want_rev.fetch_add(1, Ordering::Release);
        drop(w);
        self.shared.wake();
    }

    /// Signals the window's render thread to exit without waiting for it to join.
    /// Used by `CompositorWindow::drop` so multi-monitor windows tear down in parallel.
    pub fn request_quit(&self) {
        self.shared.quit.store(true, Ordering::Release);
        self.shared.wake();
    }

    /// Whether pane `i` is drawn (its copy's frames have come).
    pub fn live(&self, i: usize) -> bool {
        lock(&self.shared.live).get(i).copied().unwrap_or(false)
    }
}

impl Drop for LinuxWindow {
    fn drop(&mut self) {
        const DROP_JOIN_TIMEOUT: Duration = Duration::from_millis(1500);
        for d in self.dmabufs.drain(..).flatten() {
            d.set_wake(None);
        }
        self.request_quit();
        if let Some(t) = self.thread.take() {
            let until = Instant::now() + DROP_JOIN_TIMEOUT;
            while !t.is_finished() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(5));
            }
            if t.is_finished() {
                let _ = t.join();
            } else {
                peerparty_rt::logging::shell_note(&format!(
                    "compositor: window thread did not exit within {}ms; detaching",
                    DROP_JOIN_TIMEOUT.as_millis()
                ));
            }
        }
    }
}

fn set_shared_toast_ui(shared: &Shared, layer: Option<EguiLayer>, delta: TexturesDelta) -> bool {
    let layer = layer.map(Arc::new);
    let render_alive = shared.xid.load(Ordering::Acquire) != 0;
    let mut changed = false;
    let _prev = {
        let mut ts = lock(&shared.toast_state);
        if ts.toast.1.is_some() {
            ts.toast.0 = ts.toast.0.wrapping_add(1);
            ts.toast.1 = None;
            changed = true;
        }
        if render_alive && !delta.is_empty() {
            ts.egui_toast.push_delta(delta);
            changed = true;
        }
        let prev = if ts.egui_toast.layer.is_some() || layer.is_some() {
            ts.egui_toast.rev = ts.egui_toast.rev.wrapping_add(1);
            changed = true;
            std::mem::replace(&mut ts.egui_toast.layer, layer)
        } else {
            None
        };
        if changed {
            shared.toast_state_rev.fetch_add(1, Ordering::Release);
        }
        prev
    };
    if changed {
        shared.wake();
    }
    changed
}

fn set_shared_toast_pixels(shared: &Shared, toast: Option<Arc<OverlayPixels>>) -> bool {
    let mut cleared_egui = false;
    {
        let mut ts = lock(&shared.toast_state);
        if ts.egui_toast.layer.is_some() {
            ts.egui_toast.rev = ts.egui_toast.rev.wrapping_add(1);
            ts.egui_toast.layer = None;
            cleared_egui = true;
        }
        if ts.toast.1.is_none() && toast.is_none() {
            if cleared_egui {
                shared.toast_state_rev.fetch_add(1, Ordering::Release);
            }
            drop(ts);
            if cleared_egui {
                shared.wake();
            }
            return cleared_egui;
        }
        ts.toast.0 = ts.toast.0.wrapping_add(1);
        ts.toast.1 = toast;
        shared.toast_state_rev.fetch_add(1, Ordering::Release);
    }
    shared.wake();
    true
}

/// Resolves the active RGBA overlay layer for Vulkan compositing: a full UI overlay
/// (`ShellUi`, `LayoutStudio`, or Compact Overlay) always takes precedence over the
/// lightweight corner-toast fallback.
pub(super) fn effective_overlay<'a>(
    overlay: Option<&'a OverlayPixels>,
    toast: Option<&'a OverlayPixels>,
) -> Option<&'a OverlayPixels> {
    overlay.or(toast)
}

/// Resolves the active native GPU `egui` layer for Vulkan compositing: a full UI overlay
/// (`ShellUi`, `LayoutStudio`, or Compact Overlay — GPU or CPU fallback) always takes
/// precedence over the lightweight GPU Performance HUD / corner-toast layer.
pub(super) fn effective_egui_layer<'a>(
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

/// Whether a `pending_bounds` update changes window geometry (`x`, `y`, `width`, `height`)
/// and therefore needs an X11 `XMoveResizeWindow` + EWMH fullscreen cycle, rather than a
/// DPI-only update that can be applied in place without flickering.
fn pending_bounds_moves_window(cur: MonitorBounds, next: MonitorBounds) -> bool {
    let nw = next.width.max(1);
    let nh = next.height.max(1);
    next.x != cur.x || next.y != cur.y || nw != cur.width || nh != cur.height
}

/// Applies non-extent fields of a `pending_bounds` update (`dpi`, plus `x`/`y` when moved)
/// without overwriting `(width, height)` before the WM processes the resize and delivers
/// `ConfigureNotify` or `VK_ERROR_OUT_OF_DATE_KHR`.
pub(super) fn apply_pending_bounds_update(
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

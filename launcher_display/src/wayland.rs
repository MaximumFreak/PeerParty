//! Native Wayland compositor window backend (`VK_KHR_wayland_surface`):
//!
//! Used automatically on Wayland desktops (SteamOS 3.8+ KDE Plasma 6 Wayland, GNOME,
//! Sway, Hyprland) whenever `WAYLAND_DISPLAY` is set and PeerParty is not inside
//! Gamescope's single-output XWayland session (override with `PEERPARTY_BACKEND=x11`).
//!
//! Advantages over XWayland (`x11.rs`):
//! - Per-monitor fullscreen placement via `xdg_toplevel::set_fullscreen(Some(wl_output))`
//!   matched directly by connector name (`HDMI-A-1`, `eDP-1`, `DP-1`).
//! - Exact live per-surface fractional scaling via `wp_fractional_scale_v1` (1/120ths).
//! - 1:1 native physical-pixel Vulkan swapchains via `wp_viewporter`, eliminating
//!   compositor bitmap blur on fractionally scaled 4K/HiDPI displays.
//! - Native Wayland keyboard (`wl_keyboard` evdev scancodes), pointer (`wl_pointer`),
//!   unaccelerated relative mouse deltas (`zwp_relative_pointer_v1`), and pointer warp
//!   (`wp_pointer_warp_v1`).
//!
//! Pure coordinate/scale/output-selection helpers compile and run unit tests on both
//! Windows and Linux; the Wayland event loop and Vulkan surface creation are Unix-only.

#![cfg_attr(not(unix), allow(dead_code))]

use peerparty_protocol::input_shm::{MOUSE_LEFT, MOUSE_MIDDLE, MOUSE_RIGHT, MOUSE_X1, MOUSE_X2};

use peerparty_launcher_rt::display::MonitorBounds;

/// Linux `input-event-codes.h` mouse button constants delivered by `wl_pointer.button`.
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_EXTRA: u32 = 0x114;

/// Computes the native physical Vulkan swapchain extent for a Wayland surface of logical
/// size `(logical_w, logical_h)` under `wp_fractional_scale_v1` scale `scale_120 / 120.0`,
/// using the protocol's halfway-away-from-zero rounding rule.
pub fn physical_extent_for_fractional_scale(logical_w: u32, logical_h: u32, scale_120: u32) -> (u32, u32) {
    let s = u64::from(scale_120.clamp(60, 480));
    let pw = ((u64::from(logical_w.max(1)) * s + 60) / 120).max(1) as u32;
    let ph = ((u64::from(logical_h.max(1)) * s + 60) / 120).max(1) as u32;
    (pw, ph)
}

/// Computes the physical Vulkan swapchain extent for a fullscreen Wayland surface pinned to
/// an output whose native rotated physical mode is `output_phys` and logical size is
/// `output_log`. Snaps to `output_phys` whenever `xdg_toplevel.configure` matches
/// `output_log` or fractional rounding lands within ±2 px of `output_phys`, eliminating
/// off-by-1 heights (such as `1280x801` on a `1280x800` panel at 110%/135%/150% scale)
/// and preserving direct scanout. Returns `(extent, snapped)`.
pub fn fullscreen_physical_extent(
    logical_w: u32,
    logical_h: u32,
    scale_120: u32,
    output_phys: Option<(u32, u32)>,
    output_log: Option<(u32, u32)>,
) -> ((u32, u32), bool) {
    let raw = physical_extent_for_fractional_scale(logical_w, logical_h, scale_120);
    if let Some((ow, oh)) = output_phys
        && ow > 0
        && oh > 0
    {
        let exact_logical = output_log.is_some_and(|(lw, lh)| lw == logical_w && lh == logical_h);
        let near_phys = raw.0.abs_diff(ow) <= 2 && raw.1.abs_diff(oh) <= 2;
        if exact_logical || near_phys {
            return ((ow, oh), raw != (ow, oh));
        }
    }
    (raw, false)
}

/// On low-power handhelds (e.g. SteamOS) with `wp_viewporter` available, caps oversized
/// external-display Vulkan swapchains (such as 4K `3840x2160` TVs) to fit within
/// `1920x1080` (aspect-preserving, even pixels). KWin's hardware DRM plane scaler upscales
/// 1080p -> 4K at 0% GPU shader cost, slashing compositor swapchain VRAM and CAS fragment
/// shading by 4x without triggering TV mode switches. Returns `(swap_extent, capped)`.
pub fn handheld_swapchain_extent(phys: (u32, u32), has_viewport: bool, low_power: bool) -> ((u32, u32), bool) {
    if !low_power || !has_viewport || phys.0 == 0 || phys.1 == 0 {
        return (phys, false);
    }
    const MAX_W: u32 = 1920;
    const MAX_H: u32 = 1080;
    if u64::from(phys.0) * u64::from(phys.1) <= u64::from(MAX_W) * u64::from(MAX_H) {
        return (phys, false);
    }
    let scale = (f64::from(MAX_W) / f64::from(phys.0)).min(f64::from(MAX_H) / f64::from(phys.1)).min(1.0);
    let w = (((f64::from(phys.0) * scale).round() as u32) & !1).max(2).min(phys.0);
    let h = (((f64::from(phys.1) * scale).round() as u32) & !1).max(2).min(phys.1);
    ((w, h), (w, h) != phys)
}

/// Effective scale numerator (in 120ths) mapping Wayland surface-local logical coordinates
/// into actual swapchain pixels. Matches `fallback_scale_120` normally, and automatically
/// reflects a `wp_viewporter`-capped 1080p swapchain on a 4K output (`1.0x` = 120/120).
pub fn swapchain_scale_120(swap_size: (u32, u32), logical_size: (u32, u32), fallback_scale_120: u32) -> u32 {
    if swap_size.0 == 0 || logical_size.0 == 0 {
        return fallback_scale_120.clamp(60, 480);
    }
    ((f64::from(swap_size.0) / f64::from(logical_size.0)) * 120.0).round().clamp(60.0, 480.0) as u32
}

/// Present-mode bucket for detecting when a `sync_interval` change requires recreating the
/// Wayland Vulkan swapchain (`0` = unsynced `IMMEDIATE`/`MAILBOX`, `>=1` = synced `MAILBOX`).
fn wayland_sync_bucket(sync_interval: u8) -> u8 {
    u8::from(sync_interval != 0)
}

/// Pure update helper for the per-monitor Wayland keyboard focus bitmask.
pub fn wayland_focus_mask_update(mask: u64, monitor: usize, entered: bool) -> u64 {
    let bit = 1u64 << monitor.min(63);
    if entered { mask | bit } else { mask & !bit }
}

/// Pure decision predicate for whether PeerParty remains logically foreground when all
/// native Wayland surfaces report `wl_keyboard::Leave` (`focus_mask == 0`).
pub fn wayland_effective_focus(focus_mask: u64, xwayland_session_focused: bool, couch_fullscreen: bool) -> bool {
    focus_mask != 0 || xwayland_session_focused || couch_fullscreen
}

/// Converts Wayland surface-local logical pointer coordinates to physical swapchain pixels.
pub fn logical_to_physical_pos(surface_x: f64, surface_y: f64, scale_120: u32) -> (i32, i32) {
    let scale = f64::from(scale_120.clamp(60, 480)) / 120.0;
    ((surface_x * scale).round() as i32, (surface_y * scale).round() as i32)
}

/// Converts physical swapchain client coordinates back to Wayland surface-local logical
/// coordinates (for `wp_pointer_warp_v1`).
pub fn physical_to_logical_pos(px: i32, py: i32, scale_120: u32) -> (f64, f64) {
    let scale = f64::from(scale_120.clamp(60, 480)) / 120.0;
    (f64::from(px) / scale, f64::from(py) / scale)
}

/// Maps a Linux `wl_pointer.button` code to `(input_shm_mouse_bit, shell_ui_left_or_right)`.
pub fn wayland_button_to_mouse(btn: u32) -> Option<(u32, Option<bool>)> {
    match btn {
        BTN_LEFT => Some((MOUSE_LEFT, Some(true))),
        BTN_RIGHT => Some((MOUSE_RIGHT, Some(false))),
        BTN_MIDDLE => Some((MOUSE_MIDDLE, None)),
        BTN_SIDE => Some((MOUSE_X1, None)),
        BTN_EXTRA => Some((MOUSE_X2, None)),
        _ => None,
    }
}

/// Converts a Wayland `wl_pointer.axis` vertical scroll value (`+` = scroll down, ~10..15
/// logical units per wheel detent) to `(egui_wheel_steps, win32_wheel_delta)` where
/// positive is scroll up.
pub fn wayland_axis_to_wheel(value: f64) -> (f32, i32) {
    if !value.is_finite() || value.abs() < 1e-4 {
        return (0.0, 0);
    }
    let steps = (-value / 15.0).clamp(-10.0, 10.0) as f32;
    let delta = (steps * 120.0).round().clamp(-32_768.0, 32_767.0) as i32;
    let delta = if delta == 0 {
        if value < 0.0 { 120 } else { -120 }
    } else {
        delta
    };
    (steps, delta)
}

/// Matches a compositor output list `(connector_name, log_x, log_y, phys_w, phys_h)` to
/// the target monitor by connector name -> logical origin -> physical dimensions -> index.
pub fn select_target_output_index(
    outputs: &[(String, i32, i32, u32, u32)],
    target_name: Option<&str>,
    target_bounds: MonitorBounds,
    fallback_idx: usize,
) -> Option<usize> {
    if outputs.is_empty() {
        return None;
    }
    if let Some(name) = target_name.filter(|s| !s.is_empty())
        && let Some(idx) = outputs.iter().position(|(n, _, _, _, _)| n.eq_ignore_ascii_case(name))
    {
        return Some(idx);
    }
    if let Some(idx) = outputs.iter().position(|(_, x, y, _, _)| *x == target_bounds.x && *y == target_bounds.y) {
        return Some(idx);
    }
    if let Some(idx) = outputs.iter().position(|(_, _, _, w, h)| *w == target_bounds.width && *h == target_bounds.height) {
        return Some(idx);
    }
    Some(fallback_idx.min(outputs.len() - 1))
}

#[cfg(unix)]
pub(crate) use imp::run;

#[cfg(unix)]
mod imp {
    use std::ffi::{CStr, c_char, c_void};
    use std::os::fd::AsRawFd;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    use peerparty_protocol::input_shm::MOUSE_LEFT;
    use wayland_client::protocol::{wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_surface};
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
    use wayland_protocols::wp::cursor_shape::v1::client::{wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1};
    use wayland_protocols::wp::fractional_scale::v1::client::{wp_fractional_scale_manager_v1, wp_fractional_scale_v1};
    use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1;
    use wayland_protocols::wp::relative_pointer::zv1::client::{zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1};
    use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
    use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
    use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

    use super::{
        fullscreen_physical_extent, handheld_swapchain_extent, logical_to_physical_pos, physical_extent_for_fractional_scale, physical_to_logical_pos,
        select_target_output_index, swapchain_scale_120, wayland_axis_to_wheel, wayland_button_to_mouse, wayland_sync_bucket,
    };
    use peerparty_launcher_rt::linux_display::{scale_to_dpi, wayland_fractional_scale};
    use peerparty_launcher_rt::display::MonitorBounds;
    use crate::linux_present;
    use peerparty_launcher_gfx::gpu_egui::{EguiLayer, EguiTextureCache};
    use peerparty_launcher_gfx::vkblit::{BlitPane, Blitter, OverlayPixels, PRESENT_SRC, Pfn, UNDEFINED, vkfn};
    use crate::x11::{
        ForwardedInput, OUT_OF_DATE, PresentInfo, SUBOPTIMAL, Shared, SwapFns, Want, WaylandWindowGuard, apply_pending_bounds_update,
        demote_xwayland_game_windows, drop_swap, effective_egui_layer, effective_overlay, lock, make_swap_for, minimize_steam_windows, present_mode_name,
        push_forwarded, set_wayland_focus, should_hide_x11_cursor, sync_swap_extent,
        wayland_any_focused,
    };

    #[repr(C)]
    #[allow(dead_code)]
    struct WaylandSurfaceCreateInfo {
        s_type: u32,
        p_next: usize,
        flags: u32,
        display: *mut c_void,
        surface: *mut c_void,
    }

    #[derive(Default)]
    struct OutputRec {
        wl: Option<wl_output::WlOutput>,
        xdg: Option<zxdg_output_v1::ZxdgOutputV1>,
        name: String,
        phys_w: u32,
        phys_h: u32,
        transform: u32,
        int_scale: i32,
        log_x: i32,
        log_y: i32,
        log_w: i32,
        log_h: i32,
    }

    struct WlState {
        monitor: usize,
        shared: Arc<Shared>,
        compositor: Option<wl_compositor::WlCompositor>,
        wm_base: Option<xdg_wm_base::XdgWmBase>,
        xdg_output_mgr: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
        frac_scale_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
        viewporter: Option<wp_viewporter::WpViewporter>,
        rel_ptr_mgr: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
        ptr_warp: Option<wp_pointer_warp_v1::WpPointerWarpV1>,
        cursor_shape_mgr: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
        cursor_shape_dev: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
        outputs: Vec<OutputRec>,
        target_output_idx: Option<usize>,
        seat: Option<wl_seat::WlSeat>,
        keyboard: Option<wl_keyboard::WlKeyboard>,
        pointer: Option<wl_pointer::WlPointer>,
        rel_pointer: Option<zwp_relative_pointer_v1::ZwpRelativePointerV1>,
        /// True once the initial `xdg_surface::configure` has been acknowledged.
        configured: bool,
        /// Latest pending `xdg_toplevel::configure` size staged until the next `xdg_surface::configure`
        /// commit (orthogonal to `configured`: Wayland keeps sending configure resizes after init).
        pending_logical: Option<(u32, u32)>,
        logical_size: (u32, u32),
        swap_size: (u32, u32),
        has_viewport: bool,
        low_power: bool,
        scale_120: u32,
        scale_changed: bool,
        size_changed: bool,
        pointer_enter_serial: Option<u32>,
        pointer_pos_phys: (i32, i32),
        last_ptr_phys: Option<(i32, i32)>,
        last_mouse_at: Instant,
        rel_rem_x: f64,
        rel_rem_y: f64,
        cur_cursor_hidden: bool,
    }

    impl WlState {
        fn target_output_modes(&self) -> (Option<(u32, u32)>, Option<(u32, u32)>) {
            let Some(o) = self.target_output_idx.and_then(|i| self.outputs.get(i)) else {
                return (None, None);
            };
            let rot = matches!(o.transform, 1 | 3 | 5 | 7);
            let phys = if o.phys_w > 0 && o.phys_h > 0 {
                Some(if rot { (o.phys_h, o.phys_w) } else { (o.phys_w, o.phys_h) })
            } else {
                None
            };
            let log = (o.log_w > 0 && o.log_h > 0).then_some((o.log_w as u32, o.log_h as u32));
            (phys, log)
        }

        fn resolve_swapchain_extent(&self) -> ((u32, u32), (u32, u32), (u32, u32), bool, bool) {
            let raw = physical_extent_for_fractional_scale(self.logical_size.0, self.logical_size.1, self.scale_120);
            let (out_phys, out_log) = self.target_output_modes();
            let (phys, snapped) = fullscreen_physical_extent(self.logical_size.0, self.logical_size.1, self.scale_120, out_phys, out_log);
            let (swap_ext, capped) = handheld_swapchain_extent(phys, self.has_viewport, self.low_power);
            (swap_ext, phys, raw, snapped, capped)
        }

        fn effective_scale_120(&self) -> u32 {
            swapchain_scale_120(self.swap_size, self.logical_size, self.scale_120)
        }

        fn sync_cursor_visibility(&mut self) {
            let want_hidden = should_hide_x11_cursor(
                self.shared.hide_cursor.load(Ordering::Acquire),
                self.shared.idle_hide_cursor.load(Ordering::Acquire),
                self.last_mouse_at.elapsed(),
            );
            if want_hidden != self.cur_cursor_hidden {
                self.cur_cursor_hidden = want_hidden;
                if let (Some(ptr), Some(serial)) = (&self.pointer, self.pointer_enter_serial) {
                    if want_hidden {
                        ptr.set_cursor(serial, None, 0, 0);
                    } else if let Some(dev) = &self.cursor_shape_dev {
                        dev.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                    }
                }
            }
        }
    }

    delegate_noop!(WlState: ignore wl_compositor::WlCompositor);
    delegate_noop!(WlState: ignore wl_surface::WlSurface);
    delegate_noop!(WlState: ignore zxdg_output_manager_v1::ZxdgOutputManagerV1);
    delegate_noop!(WlState: ignore wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1);
    delegate_noop!(WlState: ignore wp_viewporter::WpViewporter);
    delegate_noop!(WlState: ignore wp_viewport::WpViewport);
    delegate_noop!(WlState: ignore zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1);
    delegate_noop!(WlState: ignore wp_pointer_warp_v1::WpPointerWarpV1);
    delegate_noop!(WlState: ignore wp_cursor_shape_manager_v1::WpCursorShapeManagerV1);
    delegate_noop!(WlState: ignore wp_cursor_shape_device_v1::WpCursorShapeDeviceV1);

    impl Dispatch<wl_registry::WlRegistry, ()> for WlState {
        fn event(
            state: &mut Self,
            registry: &wl_registry::WlRegistry,
            event: wl_registry::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_registry::Event::Global { name, interface, version } = event {
                match interface.as_str() {
                    "wl_compositor" if state.compositor.is_none() => {
                        state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(name, version.min(4), qh, ()));
                    }
                    "xdg_wm_base" if state.wm_base.is_none() => {
                        state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(name, version.min(2), qh, ()));
                    }
                    "wl_seat" if state.seat.is_none() => {
                        state.seat = Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                    }
                    "wl_output" => {
                        let idx = state.outputs.len();
                        let out = registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, idx);
                        let xdg = state.xdg_output_mgr.as_ref().map(|m| m.get_xdg_output(&out, qh, idx));
                        state.outputs.push(OutputRec { wl: Some(out), xdg, int_scale: 1, ..Default::default() });
                    }
                    "zxdg_output_manager_v1" if state.xdg_output_mgr.is_none() => {
                        let mgr = registry.bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(name, version.min(3), qh, ());
                        for (idx, o) in state.outputs.iter_mut().enumerate() {
                            if o.xdg.is_none()
                                && let Some(wl) = &o.wl
                            {
                                o.xdg = Some(mgr.get_xdg_output(wl, qh, idx));
                            }
                        }
                        state.xdg_output_mgr = Some(mgr);
                    }
                    "wp_fractional_scale_manager_v1" if state.frac_scale_mgr.is_none() => {
                        state.frac_scale_mgr = Some(registry.bind::<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1, _, _>(name, 1, qh, ()));
                    }
                    "wp_viewporter" if state.viewporter.is_none() => {
                        state.viewporter = Some(registry.bind::<wp_viewporter::WpViewporter, _, _>(name, 1, qh, ()));
                    }
                    "zwp_relative_pointer_manager_v1" if state.rel_ptr_mgr.is_none() => {
                        let mgr = registry.bind::<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1, _, _>(name, 1, qh, ());
                        if let Some(ptr) = &state.pointer
                            && state.rel_pointer.is_none()
                        {
                            state.rel_pointer = Some(mgr.get_relative_pointer(ptr, qh, ()));
                        }
                        state.rel_ptr_mgr = Some(mgr);
                    }
                    "wp_pointer_warp_v1" if state.ptr_warp.is_none() => {
                        state.ptr_warp = Some(registry.bind::<wp_pointer_warp_v1::WpPointerWarpV1, _, _>(name, 1, qh, ()));
                    }
                    "wp_cursor_shape_manager_v1" if state.cursor_shape_mgr.is_none() => {
                        let mgr = registry.bind::<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1, _, _>(name, 1, qh, ());
                        if let Some(ptr) = &state.pointer
                            && state.cursor_shape_dev.is_none()
                        {
                            state.cursor_shape_dev = Some(mgr.get_pointer(ptr, qh, ()));
                        }
                        state.cursor_shape_mgr = Some(mgr);
                    }
                    _ => {}
                }
            }
        }
    }

    impl Dispatch<wl_output::WlOutput, usize> for WlState {
        fn event(
            state: &mut Self,
            _: &wl_output::WlOutput,
            event: wl_output::Event,
            &idx: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(o) = state.outputs.get_mut(idx) else { return };
            match event {
                wl_output::Event::Geometry { x, y, transform, .. } => {
                    if o.log_x == 0 && o.log_y == 0 {
                        o.log_x = x;
                        o.log_y = y;
                    }
                    o.transform = match transform {
                        WEnum::Value(v) => v as u32,
                        WEnum::Unknown(u) => u,
                    };
                }
                wl_output::Event::Mode { flags, width, height, .. } => {
                    let current = match flags {
                        WEnum::Value(m) => m.contains(wl_output::Mode::Current),
                        WEnum::Unknown(u) => (u & 1) != 0,
                    };
                    if (current || o.phys_w == 0) && width > 0 && height > 0 {
                        let (w, h) = (width as u32, height as u32);
                        if o.phys_w != w || o.phys_h != h {
                            o.phys_w = w;
                            o.phys_h = h;
                            if state.target_output_idx == Some(idx) {
                                state.size_changed = true;
                            }
                        }
                    }
                }
                wl_output::Event::Scale { factor } => {
                    if factor > 0 {
                        o.int_scale = factor;
                    }
                }
                wl_output::Event::Name { name } => {
                    if !name.trim().is_empty() {
                        o.name = name.trim().to_string();
                    }
                }
                _ => {}
            }
        }
    }

    impl Dispatch<zxdg_output_v1::ZxdgOutputV1, usize> for WlState {
        fn event(
            state: &mut Self,
            _: &zxdg_output_v1::ZxdgOutputV1,
            event: zxdg_output_v1::Event,
            &idx: &usize,
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            let Some(o) = state.outputs.get_mut(idx) else { return };
            match event {
                zxdg_output_v1::Event::LogicalPosition { x, y } => {
                    o.log_x = x;
                    o.log_y = y;
                }
                zxdg_output_v1::Event::LogicalSize { width, height } => {
                    if width > 0 && height > 0 && (o.log_w != width || o.log_h != height) {
                        o.log_w = width;
                        o.log_h = height;
                        if state.target_output_idx == Some(idx) {
                            state.size_changed = true;
                        }
                    }
                }
                zxdg_output_v1::Event::Name { name } => {
                    if o.name.is_empty() && !name.trim().is_empty() {
                        o.name = name.trim().to_string();
                    }
                }
                _ => {}
            }
        }
    }

    impl Dispatch<xdg_wm_base::XdgWmBase, ()> for WlState {
        fn event(
            _: &mut Self,
            wm_base: &xdg_wm_base::XdgWmBase,
            event: xdg_wm_base::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_wm_base::Event::Ping { serial } = event {
                wm_base.pong(serial);
            }
        }
    }

    impl Dispatch<xdg_surface::XdgSurface, ()> for WlState {
        fn event(
            state: &mut Self,
            xdg_surface: &xdg_surface::XdgSurface,
            event: xdg_surface::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let xdg_surface::Event::Configure { serial } = event {
                xdg_surface.ack_configure(serial);
                state.configured = true;
                if let Some((lw, lh)) = state.pending_logical.take()
                    && lw > 0
                    && lh > 0
                    && (lw, lh) != state.logical_size
                {
                    state.logical_size = (lw, lh);
                    state.size_changed = true;
                }
            }
        }
    }

    impl Dispatch<xdg_toplevel::XdgToplevel, ()> for WlState {
        fn event(
            state: &mut Self,
            _: &xdg_toplevel::XdgToplevel,
            event: xdg_toplevel::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                xdg_toplevel::Event::Configure { width, height, .. } => {
                    if width > 0 && height > 0 {
                        state.pending_logical = Some((width as u32, height as u32));
                    }
                }
                xdg_toplevel::Event::Close => {
                    peerparty_launcher_rt::logging::shell_note(&format!("wayland: mon {} xdg_toplevel Close received", state.monitor));
                    state.shared.close.store(true, Ordering::Release);
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wp_fractional_scale_v1::WpFractionalScaleV1, ()> for WlState {
        fn event(
            state: &mut Self,
            _: &wp_fractional_scale_v1::WpFractionalScaleV1,
            event: wp_fractional_scale_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let wp_fractional_scale_v1::Event::PreferredScale { scale } = event {
                let s120 = scale.clamp(60, 480);
                if s120 != state.scale_120 {
                    state.scale_120 = s120;
                    state.scale_changed = true;
                    let (next_swap, _, _, _, _) = state.resolve_swapchain_extent();
                    let eff_s120 = swapchain_scale_120(next_swap, state.logical_size, s120);
                    state.shared.live_scale_120.store(eff_s120, Ordering::Release);
                    let dpi = scale_to_dpi(eff_s120 as f32 / 120.0);
                    let mut bnd = lock(&state.shared.bounds);
                    if bnd.dpi != dpi {
                        bnd.dpi = dpi;
                        state.shared.resized.store(true, Ordering::Release);
                    }
                }
            }
        }
    }

    impl Dispatch<wl_seat::WlSeat, ()> for WlState {
        fn event(
            state: &mut Self,
            seat: &wl_seat::WlSeat,
            event: wl_seat::Event,
            _: &(),
            _: &Connection,
            qh: &QueueHandle<Self>,
        ) {
            if let wl_seat::Event::Capabilities { capabilities: WEnum::Value(caps) } = event {
                if caps.contains(wl_seat::Capability::Keyboard) {
                    if state.keyboard.is_none() {
                        state.keyboard = Some(seat.get_keyboard(qh, ()));
                    }
                } else if let Some(kb) = state.keyboard.take() {
                    if kb.version() >= 3 {
                        kb.release();
                    }
                    let still_focused = set_wayland_focus(state.monitor, false);
                    if !still_focused || !wayland_any_focused() {
                        crate::unix::input::clear_keys();
                        push_forwarded(ForwardedInput::ReleaseAll);
                    }
                }
                if caps.contains(wl_seat::Capability::Pointer) {
                    if state.pointer.is_none() {
                        let ptr = seat.get_pointer(qh, ());
                        if let Some(mgr) = &state.rel_ptr_mgr
                            && state.rel_pointer.is_none()
                        {
                            state.rel_pointer = Some(mgr.get_relative_pointer(&ptr, qh, ()));
                        }
                        if let Some(mgr) = &state.cursor_shape_mgr
                            && state.cursor_shape_dev.is_none()
                        {
                            state.cursor_shape_dev = Some(mgr.get_pointer(&ptr, qh, ()));
                        }
                        state.pointer = Some(ptr);
                    }
                } else {
                    if let Some(rp) = state.rel_pointer.take() {
                        rp.destroy();
                    }
                    if let Some(dev) = state.cursor_shape_dev.take() {
                        dev.destroy();
                    }
                    if let Some(ptr) = state.pointer.take()
                        && ptr.version() >= 3
                    {
                        ptr.release();
                    }
                    state.pointer_enter_serial = None;
                    state.last_ptr_phys = None;
                }
            }
        }
    }

    impl Dispatch<wl_keyboard::WlKeyboard, ()> for WlState {
        fn event(
            state: &mut Self,
            _: &wl_keyboard::WlKeyboard,
            event: wl_keyboard::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_keyboard::Event::Enter { .. } => {
                    set_wayland_focus(state.monitor, true);
                }
                wl_keyboard::Event::Leave { .. } => {
                    let still_focused = set_wayland_focus(state.monitor, false);
                    state.last_ptr_phys = None;
                    // Always release held keyboard keys when no native Wayland compositor
                    // surface holds wl_keyboard focus (even if couch mode keeps peer_focused
                    // true), so dialogs or overlays can never leave a key stuck down.
                    if !still_focused || !wayland_any_focused() {
                        crate::unix::input::clear_keys();
                        push_forwarded(ForwardedInput::ReleaseAll);
                    }
                }
                wl_keyboard::Event::Key { key, state: ks, .. } => {
                    let down = match ks {
                        WEnum::Value(wl_keyboard::KeyState::Pressed) => true,
                        WEnum::Value(wl_keyboard::KeyState::Released) => false,
                        _ => return,
                    };
                    if let Some(vk) = peerparty_launcher_input::input_hub::linux_raw::evdev_key_to_vk(key as u16) {
                        let captured = crate::unix::input::push_key_on(state.monitor, u32::from(vk), down);
                        if !captured {
                            push_forwarded(ForwardedInput::Key { monitor: state.monitor, vk, down });
                        }
                    }
                }
                _ => {}
            }
        }
    }

    impl Dispatch<wl_pointer::WlPointer, ()> for WlState {
        fn event(
            state: &mut Self,
            ptr: &wl_pointer::WlPointer,
            event: wl_pointer::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            match event {
                wl_pointer::Event::Enter { serial, surface_x, surface_y, .. } => {
                    state.pointer_enter_serial = Some(serial);
                    let (cx, cy) = logical_to_physical_pos(surface_x, surface_y, state.effective_scale_120());
                    state.pointer_pos_phys = (cx, cy);
                    state.last_ptr_phys = Some((cx, cy));
                    let bnd = *lock(&state.shared.bounds);
                    crate::unix::input::record_cursor_pos(bnd.x.saturating_add(cx), bnd.y.saturating_add(cy));
                    if state.cur_cursor_hidden {
                        ptr.set_cursor(serial, None, 0, 0);
                    } else if let Some(dev) = &state.cursor_shape_dev {
                        dev.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                    }
                }
                wl_pointer::Event::Leave { .. } => {
                    state.pointer_enter_serial = None;
                    state.last_ptr_phys = None;
                }
                wl_pointer::Event::Motion { surface_x, surface_y, .. } => {
                    state.last_mouse_at = Instant::now();
                    let (cx, cy) = logical_to_physical_pos(surface_x, surface_y, state.effective_scale_120());
                    state.pointer_pos_phys = (cx, cy);
                    let (dx, dy) = match state.last_ptr_phys.replace((cx, cy)) {
                        Some((px, py)) => (cx.saturating_sub(px), cy.saturating_sub(py)),
                        None => (0, 0),
                    };
                    let bnd = *lock(&state.shared.bounds);
                    let (abs_x, abs_y) = (bnd.x.saturating_add(cx), bnd.y.saturating_add(cy));
                    crate::unix::input::record_cursor_pos(abs_x, abs_y);
                    if crate::unix::input::is_captured_on(state.monitor) {
                        crate::unix::input::push_pos(abs_x, abs_y);
                    } else if state.rel_pointer.is_none() {
                        push_forwarded(ForwardedInput::MouseMove { monitor: state.monitor, cx, cy, dx, dy });
                    } else {
                        push_forwarded(ForwardedInput::MouseMove { monitor: state.monitor, cx, cy, dx: 0, dy: 0 });
                    }
                }
                wl_pointer::Event::Button { button, state: bs, .. } => {
                    let down = match bs {
                        WEnum::Value(wl_pointer::ButtonState::Pressed) => true,
                        WEnum::Value(wl_pointer::ButtonState::Released) => false,
                        _ => return,
                    };
                    if down {
                        state.last_mouse_at = Instant::now();
                    }
                    let Some((bit, shell_btn)) = wayland_button_to_mouse(button) else { return };
                    let (cx, cy) = state.pointer_pos_phys;
                    let bnd = *lock(&state.shared.bounds);
                    let (abs_x, abs_y) = (bnd.x.saturating_add(cx), bnd.y.saturating_add(cy));
                    crate::unix::input::record_cursor_pos(abs_x, abs_y);
                    let captured = crate::unix::input::is_captured_on(state.monitor);
                    if captured {
                        crate::unix::input::push_pos(abs_x, abs_y);
                        if let Some(left) = shell_btn {
                            crate::unix::input::push_button(left, down);
                        }
                    } else {
                        if down && bit == MOUSE_LEFT {
                            *lock(&state.shared.click) = Some((cx, cy));
                        }
                        push_forwarded(ForwardedInput::MouseButton { monitor: state.monitor, cx, cy, bit, down });
                    }
                }
                wl_pointer::Event::Axis { axis, value, .. } => {
                    if !matches!(axis, WEnum::Value(wl_pointer::Axis::VerticalScroll)) {
                        return;
                    }
                    let (steps, delta) = wayland_axis_to_wheel(value);
                    if delta == 0 {
                        return;
                    }
                    if crate::unix::input::is_captured_on(state.monitor) {
                        crate::unix::input::push_wheel(steps);
                    } else {
                        let (cx, cy) = state.pointer_pos_phys;
                        push_forwarded(ForwardedInput::MouseWheel { monitor: state.monitor, cx, cy, delta });
                    }
                }
                _ => {}
            }
        }
    }

    impl Dispatch<zwp_relative_pointer_v1::ZwpRelativePointerV1, ()> for WlState {
        fn event(
            state: &mut Self,
            _: &zwp_relative_pointer_v1::ZwpRelativePointerV1,
            event: zwp_relative_pointer_v1::Event,
            _: &(),
            _: &Connection,
            _: &QueueHandle<Self>,
        ) {
            if let zwp_relative_pointer_v1::Event::RelativeMotion { dx_unaccel, dy_unaccel, .. } = event {
                state.last_mouse_at = Instant::now();
                if crate::unix::input::is_captured_on(state.monitor) || state.pointer_enter_serial.is_none() {
                    return;
                }
                state.rel_rem_x += dx_unaccel;
                state.rel_rem_y += dy_unaccel;
                let dx = state.rel_rem_x.trunc() as i32;
                let dy = state.rel_rem_y.trunc() as i32;
                state.rel_rem_x -= f64::from(dx);
                state.rel_rem_y -= f64::from(dy);
                if dx != 0 || dy != 0 {
                    let (cx, cy) = state.pointer_pos_phys;
                    push_forwarded(ForwardedInput::MouseMove { monitor: state.monitor, cx, cy, dx, dy });
                }
            }
        }
    }

    fn poll_wayland(
        queue: &mut wayland_client::EventQueue<WlState>,
        shared: &Shared,
        timeout_ms: i32,
    ) -> Result<(), &'static str> {
        let Some(guard) = queue.prepare_read() else {
            return Ok(());
        };
        let wl_fd = guard.connection_fd().as_raw_fd();
        let mut pfds = [
            libc::pollfd { fd: wl_fd, events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 },
        ];
        let mut nfds = 1usize;
        if let Some(w) = &shared.wake {
            pfds[1].fd = w.read_fd;
            nfds = 2;
        }
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds as libc::nfds_t, timeout_ms) };
        if rc < 0 {
            drop(guard);
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                return Ok(());
            }
            return Err("poll-error");
        }
        if rc > 0 {
            if pfds[0].revents & libc::POLLIN != 0 {
                if let Err(e) = guard.read() {
                    let would_block = matches!(
                        &e,
                        wayland_client::backend::WaylandError::Io(io)
                            if io.kind() == std::io::ErrorKind::WouldBlock
                    );
                    if !would_block {
                        return Err("read-error");
                    }
                }
                return Ok(());
            }
            if pfds[0].revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
                drop(guard);
                return Err("compositor-hangup");
            }
        }
        drop(guard);
        Ok(())
    }

    /// Runs a native Wayland Vulkan compositor window pinned to `output_name` / `target_bounds`.
    /// Signals `ready` with `true` once the Vulkan swapchain is live, or `false` so
    /// `LinuxWindow::open_named` can fall back cleanly to X11/XWayland.
    pub(crate) fn run(
        shared: &Arc<Shared>,
        monitor: usize,
        target_bounds: MonitorBounds,
        output_name: Option<&str>,
        title: &str,
        ready: &mpsc::Sender<bool>,
    ) {
        let Ok(conn) = Connection::connect_to_env() else {
            let _ = ready.send(false);
            return;
        };
        let mut queue = conn.new_event_queue::<WlState>();
        let qh = queue.handle();
        let _reg = conn.display().get_registry(&qh, ());
        let init_scale_120 = ((target_bounds.dpi.max(72) as f32 / 96.0) * 120.0).round().clamp(60.0, 480.0) as u32;
        let mut state = WlState {
            monitor,
            shared: shared.clone(),
            compositor: None,
            wm_base: None,
            xdg_output_mgr: None,
            frac_scale_mgr: None,
            viewporter: None,
            rel_ptr_mgr: None,
            ptr_warp: None,
            cursor_shape_mgr: None,
            cursor_shape_dev: None,
            outputs: Vec::new(),
            target_output_idx: None,
            seat: None,
            keyboard: None,
            pointer: None,
            rel_pointer: None,
            configured: false,
            pending_logical: None,
            logical_size: (target_bounds.width.max(1), target_bounds.height.max(1)),
            swap_size: (0, 0),
            has_viewport: false,
            low_power: peerparty_launcher_rt::steamos::is_steamos(),
            scale_120: init_scale_120,
            scale_changed: false,
            size_changed: false,
            pointer_enter_serial: None,
            pointer_pos_phys: (0, 0),
            last_ptr_phys: None,
            last_mouse_at: Instant::now(),
            rel_rem_x: 0.0,
            rel_rem_y: 0.0,
            cur_cursor_hidden: false,
        };
        if queue.roundtrip(&mut state).is_err() || queue.roundtrip(&mut state).is_err() {
            let _ = ready.send(false);
            return;
        }
        let (Some(compositor), Some(wm_base)) = (state.compositor.clone(), state.wm_base.clone()) else {
            let _ = ready.send(false);
            return;
        };
        let surface = compositor.create_surface(&qh, ());
        let frac_scale = state.frac_scale_mgr.as_ref().map(|m| m.get_fractional_scale(&surface, &qh, ()));
        let viewport = state.viewporter.as_ref().map(|v| v.get_viewport(&surface, &qh, ()));
        state.has_viewport = viewport.is_some();
        let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
        let toplevel = xdg_surf.get_toplevel(&qh, ());
        toplevel.set_title(title.to_string());
        toplevel.set_app_id("peerparty".to_string());

        let out_summary: Vec<(String, i32, i32, u32, u32)> = state
            .outputs
            .iter()
            .map(|o| {
                let rot = matches!(o.transform, 1 | 3 | 5 | 7);
                let (pw, ph) = if rot { (o.phys_h, o.phys_w) } else { (o.phys_w, o.phys_h) };
                (o.name.clone(), o.log_x, o.log_y, pw, ph)
            })
            .collect();
        let target_idx = select_target_output_index(&out_summary, output_name, target_bounds, monitor);
        state.target_output_idx = target_idx;
        if let Some(o) = target_idx.and_then(|i| state.outputs.get(i)) {
            if o.log_w > 0 && o.log_h > 0 {
                state.logical_size = (o.log_w as u32, o.log_h as u32);
            }
            let est_scale = wayland_fractional_scale(o.phys_w, o.phys_h, o.transform, o.log_w, o.log_h, o.int_scale);
            state.scale_120 = (est_scale * 120.0).round().clamp(60.0, 480.0) as u32;
            toplevel.set_fullscreen(o.wl.as_ref());
        } else {
            toplevel.set_fullscreen(None);
        }
        surface.commit();

        let conf_start = Instant::now();
        while !state.configured && conf_start.elapsed() < Duration::from_millis(800) {
            if queue.roundtrip(&mut state).is_err() {
                let _ = ready.send(false);
                return;
            }
        }
        if !state.configured {
            let _ = ready.send(false);
            return;
        }
        // Apply wp_viewport destination size so the Vulkan swapchain can render 1:1 native
        // physical pixels with buffer_scale == 1 (zero XWayland fractional blur).
        if let Some(vp) = &viewport {
            vp.set_destination(state.logical_size.0 as i32, state.logical_size.1 as i32);
        }
        let (swap_req, phys_size, raw_phys, snapped, capped) = state.resolve_swapchain_extent();
        state.swap_size = swap_req;
        let eff_scale_120 = state.effective_scale_120();
        shared.live_scale_120.store(eff_scale_120, Ordering::Release);
        {
            let mut bnd = lock(&shared.bounds);
            bnd.width = swap_req.0;
            bnd.height = swap_req.1;
            bnd.dpi = scale_to_dpi(eff_scale_120 as f32 / 120.0);
        }
        let wl_display_ptr = conn.backend().display_ptr().cast::<c_void>();
        let wl_surface_ptr = surface.id().as_ptr().cast::<c_void>();
        if wl_display_ptr.is_null() || wl_surface_ptr.is_null() {
            let _ = ready.send(false);
            return;
        }

        type CreateWayland = unsafe extern "system" fn(usize, *const WaylandSurfaceCreateInfo, usize, *mut u64) -> i32;
        type Support = unsafe extern "system" fn(usize, u32, u64, *mut u32) -> i32;
        let made = Blitter::new(
            &[c"VK_KHR_surface", c"VK_KHR_wayland_surface"],
            &[c"VK_KHR_swapchain"],
            |vk, instance| {
                let Some(create) = vkfn!(vk.instance_fn(instance, c"vkCreateWaylandSurfaceKHR"), CreateWayland) else {
                    return 0;
                };
                let info = WaylandSurfaceCreateInfo {
                    s_type: 1_000_006_000,
                    p_next: 0,
                    flags: 0,
                    display: wl_display_ptr,
                    surface: wl_surface_ptr,
                };
                let mut s = 0u64;
                unsafe { create(instance, &info, 0, &mut s) };
                s
            },
            |vk, instance, phys, family, vk_surf| {
                let Some(support) = vkfn!(vk.instance_fn(instance, c"vkGetPhysicalDeviceSurfaceSupportKHR"), Support) else {
                    return false;
                };
                let mut yes = 0u32;
                vk_surf != 0 && unsafe { support(phys, family, vk_surf, &mut yes) } == 0 && yes != 0
            },
        );
        let Some((mut b, vk_surface)) = made else {
            let _ = ready.send(false);
            return;
        };
        let gdpa = b.vk.instance_fn(b.instance, c"vkGetDeviceProcAddr");
        type Gdpa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
        let fns = (|| {
            let gdpa = vkfn!(gdpa, Gdpa)?;
            let d = |n: &CStr| unsafe { gdpa(b.dev, n.as_ptr()) };
            let i = |n: &CStr| b.vk.instance_fn(b.instance, n);
            Some(SwapFns {
                caps: vkfn!(i(c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR"), _)?,
                formats: vkfn!(i(c"vkGetPhysicalDeviceSurfaceFormatsKHR"), _)?,
                present_modes: vkfn!(i(c"vkGetPhysicalDeviceSurfacePresentModesKHR"), _),
                destroy_surface: vkfn!(i(c"vkDestroySurfaceKHR"), _)?,
                create: vkfn!(d(c"vkCreateSwapchainKHR"), _)?,
                destroy: vkfn!(d(c"vkDestroySwapchainKHR"), _)?,
                images: vkfn!(d(c"vkGetSwapchainImagesKHR"), _)?,
                acquire: vkfn!(d(c"vkAcquireNextImageKHR"), _)?,
                present: vkfn!(d(c"vkQueuePresentKHR"), _)?,
            })
        })();
        let Some(f) = fns else {
            type DestroySurface = unsafe extern "system" fn(usize, u64, usize);
            if let Some(destroy_surface) = vkfn!(b.vk.instance_fn(b.instance, c"vkDestroySurfaceKHR"), DestroySurface) {
                unsafe { destroy_surface(b.instance, vk_surface, 0) };
            }
            drop(b);
            let _ = ready.send(false);
            return;
        };
        let mut cur_sync = shared.sync_interval.load(Ordering::Acquire);
        let mut cur_upscale = shared.upscale.load(Ordering::Acquire);
        let mut swap = make_swap_for(&mut b, &f, vk_surface, swap_req, cur_sync, None, true);
        if swap.is_none() {
            unsafe { (f.destroy_surface)(b.instance, vk_surface, 0) };
            drop(b);
            let _ = ready.send(false);
            return;
        }
        shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
        shared.xid.store(wl_surface_ptr as u64, Ordering::Release);
        let _wl_guard = WaylandWindowGuard::register(monitor);
        let (actual_swap, mode_name, img_count) = if let Some(s) = &swap {
            state.swap_size = s.size;
            let eff_s120 = state.effective_scale_120();
            shared.live_scale_120.store(eff_s120, Ordering::Release);
            let mut bnd = lock(&shared.bounds);
            bnd.width = s.size.0;
            bnd.height = s.size.1;
            bnd.dpi = scale_to_dpi(eff_s120 as f32 / 120.0);
            (s.size, present_mode_name(s.present_mode), s.images.len())
        } else {
            (swap_req, "NONE", 0)
        };
        let open_msg = format!(
            "wayland: mon {monitor} open logical={}x{} scale={:.3}x ({}/120) raw={}x{} -> phys={}x{} swap={}x{} (snapped={snapped}, capped={capped}, mode={mode_name}, images={img_count}, viewport={})",
            state.logical_size.0,
            state.logical_size.1,
            state.scale_120 as f32 / 120.0,
            state.scale_120,
            raw_phys.0,
            raw_phys.1,
            phys_size.0,
            phys_size.1,
            actual_swap.0,
            actual_swap.1,
            viewport.is_some()
        );
        eprintln!("peerparty: session: {open_msg}");
        peerparty_launcher_rt::logging::shell_note(&open_msg);
        let _ = ready.send(true);

        let mut wants: Vec<Want> = Vec::new();
        let mut seen = u64::MAX;
        let mut ov_seen = 0u64;
        let mut egui_seen = 0u64;
        let mut egui_toast_seen = 0u64;
        let mut toast_seen = 0u64;
        let mut stage_seen = 0u64;
        let mut cur_overlay: Option<Arc<OverlayPixels>> = None;
        let mut cur_egui: Option<EguiLayer> = None;
        let mut egui_tex_cache = EguiTextureCache::default();
        let mut cur_egui_toast: Option<EguiLayer> = None;
        let mut egui_toast_tex_cache = EguiTextureCache::default();
        let mut cur_toast: Option<Arc<OverlayPixels>> = None;
        let mut cur_stage: Option<((u32, u32), [f32; 4])> = None;
        let mut takes: Vec<Option<(usize, u32)>> = Vec::new();
        let mut dmabuf_seqs: Vec<u64> = Vec::new();
        let mut logged_frame_gen: Vec<Option<u32>> = Vec::new();
        let mut live_buf: Vec<bool> = Vec::new();
        let mut last_live: Vec<bool> = Vec::new();
        let mut panes_buf: Vec<BlitPane> = Vec::new();
        let mut last_frame_at = Instant::now();
        let mut xwayland_demote_until: Option<Instant> = None;
        let mut last_xwayland_demote: Option<Instant> = None;
        let mut dirty = true;
        let mut last_present: Option<Instant> = None;
        let mut coalescer = linux_present::FrameCoalescer::new();
        let pace_timer = linux_present::PaceTimer::new();
        state.scale_changed = false;
        state.size_changed = false;

        while !shared.quit.load(Ordering::Acquire) {
            if let Some(w) = &shared.wake {
                w.drain();
            }
            if let Err(e) = queue.dispatch_pending(&mut state) {
                peerparty_launcher_rt::logging::shell_note(&format!("wayland: mon {monitor} dispatch_pending failed: {e}"));
                shared.close.store(true, Ordering::Release);
                break;
            }
            if let Some((wx, wy)) = lock(&shared.pending_warp).take() {
                state.pointer_pos_phys = (wx, wy);
                state.last_ptr_phys = Some((wx, wy));
                if let (Some(warp), Some(ptr), Some(serial)) = (&state.ptr_warp, &state.pointer, state.pointer_enter_serial) {
                    let (lx, ly) = physical_to_logical_pos(wx, wy, state.effective_scale_120());
                    warp.warp_pointer(&surface, ptr, lx, ly, serial);
                }
            }
            if let Some(nb) = lock(&shared.pending_bounds).take() {
                apply_pending_bounds_update(shared, nb, true);
                dirty = true;
            }
            state.sync_cursor_visibility();
            let want_sync = shared.sync_interval.load(Ordering::Acquire);
            let sync_mode_changed = wayland_sync_bucket(want_sync) != wayland_sync_bucket(cur_sync);
            cur_sync = want_sync;
            let want_upscale = shared.upscale.load(Ordering::Acquire);
            if want_upscale != cur_upscale {
                cur_upscale = want_upscale;
                dirty = true;
            }
            if state.size_changed || state.scale_changed || sync_mode_changed {
                state.size_changed = false;
                state.scale_changed = false;
                if let Some(vp) = &viewport {
                    vp.set_destination(state.logical_size.0 as i32, state.logical_size.1 as i32);
                }
                let (next_swap, next_phys, raw_phys, snapped, capped) = state.resolve_swapchain_extent();
                if swap.as_ref().is_none_or(|s| s.size != next_swap) || sync_mode_changed {
                    b.wait();
                    swap = make_swap_for(&mut b, &f, vk_surface, next_swap, cur_sync, swap.take(), true);
                    shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
                    let new_size = swap.as_ref().map_or(next_swap, |s| s.size);
                    let mode_name = swap.as_ref().map_or("NONE", |s| present_mode_name(s.present_mode));
                    let img_count = swap.as_ref().map_or(0, |s| s.images.len());
                    state.swap_size = new_size;
                    let eff_s120 = state.effective_scale_120();
                    shared.live_scale_120.store(eff_s120, Ordering::Release);
                    {
                        let mut bnd = lock(&shared.bounds);
                        bnd.dpi = scale_to_dpi(eff_s120 as f32 / 120.0);
                    }
                    peerparty_launcher_rt::logging::shell_note(&format!(
                        "wayland: mon {monitor} resize logical={}x{} scale={:.3}x ({}/120) raw={}x{} -> phys={}x{} swap={}x{} (snapped={snapped}, capped={capped}, mode={mode_name}, images={img_count})",
                        state.logical_size.0,
                        state.logical_size.1,
                        state.scale_120 as f32 / 120.0,
                        state.scale_120,
                        raw_phys.0,
                        raw_phys.1,
                        next_phys.0,
                        next_phys.1,
                        new_size.0,
                        new_size.1,
                    ));
                    sync_swap_extent(shared, new_size);
                    last_present = None;
                    dirty = true;
                }
            }
            let _ = conn.flush();

            {
                let ov = lock(&shared.overlay);
                if ov.0 != ov_seen {
                    ov_seen = ov.0;
                    cur_overlay = ov.1.clone();
                    dirty = true;
                }
            }
            {
                let mut eg = lock(&shared.egui_overlay);
                let had_deltas = !eg.deltas.is_empty();
                for d in eg.deltas.drain(..) {
                    egui_tex_cache.apply_delta(d);
                }
                if eg.rev != egui_seen {
                    egui_seen = eg.rev;
                    cur_egui = eg.layer.clone();
                    dirty = true;
                } else if had_deltas && cur_egui.is_some() {
                    dirty = true;
                }
            }
            {
                let mut et = lock(&shared.egui_toast);
                let had_deltas = !et.deltas.is_empty();
                for d in et.deltas.drain(..) {
                    egui_toast_tex_cache.apply_delta(d);
                }
                if et.rev != egui_toast_seen {
                    egui_toast_seen = et.rev;
                    cur_egui_toast = et.layer.clone();
                    if cur_overlay.is_none() && cur_egui.is_none() {
                        dirty = true;
                    }
                } else if had_deltas && cur_egui_toast.is_some() && cur_overlay.is_none() && cur_egui.is_none() {
                    dirty = true;
                }
            }
            {
                let t = lock(&shared.toast);
                if t.0 != toast_seen {
                    toast_seen = t.0;
                    cur_toast = t.1.clone();
                    if cur_overlay.is_none() && cur_egui.is_none() {
                        dirty = true;
                    }
                }
            }
            {
                let st = lock(&shared.stage);
                if st.0 != stage_seen {
                    stage_seen = st.0;
                    cur_stage = st.1;
                    dirty = true;
                }
            }
            if linux_present::sync_wants(shared, &mut seen, &mut wants, &mut takes, &mut dmabuf_seqs, &mut b) {
                dirty = true;
            }

            let poll = linux_present::poll_sources(shared, &wants, &mut takes, &mut dmabuf_seqs, &mut live_buf);
            coalescer.note_poll(poll);
            if poll.any_fresh {
                last_frame_at = Instant::now();
            }
            if live_buf != last_live {
                let newly_live = live_buf.iter().enumerate().any(|(i, &v)| v && !last_live.get(i).copied().unwrap_or(false));
                let any_live = live_buf.iter().any(|&v| v);
                last_live.clone_from(&live_buf);
                lock(&shared.live).clone_from(&live_buf);
                if any_live && !shared.quit.load(Ordering::Acquire) {
                    demote_xwayland_game_windows();
                    if newly_live {
                        minimize_steam_windows();
                    }
                    let now = Instant::now();
                    last_xwayland_demote = Some(now);
                    xwayland_demote_until = Some(now + Duration::from_secs(15));
                }
            } else if poll.any_visible_source
                && !shared.quit.load(Ordering::Acquire)
                && xwayland_demote_until.is_some_and(|until| Instant::now() < until)
                && last_xwayland_demote.is_none_or(|t| t.elapsed() >= Duration::from_millis(1500))
            {
                demote_xwayland_game_windows();
                last_xwayland_demote = Some(Instant::now());
            }
            if swap.is_none() {
                std::thread::sleep(Duration::from_millis(50));
                continue;
            }
            if !coalescer.has_pending_frame() && !dirty {
                let timeout_ms = linux_present::idle_poll_timeout_ms(
                    poll.any_visible_source,
                    poll.any_visible_shm,
                    last_frame_at.elapsed(),
                );
                if let Err(reason) = poll_wayland(&mut queue, shared, timeout_ms) {
                    peerparty_launcher_rt::logging::shell_note(&format!("wayland: mon {monitor} {reason}; closing window"));
                    shared.close.store(true, Ordering::Release);
                    break;
                }
                continue;
            }
            let is_mailbox = linux_present::swap_is_mailbox(swap.as_ref());
            let refresh_hz = shared.refresh_hz.load(Ordering::Acquire);
            let mut paced_finish = false;
            match linux_present::pace_action(is_mailbox, cur_sync, refresh_hz, last_present) {
                linux_present::PaceAction::PresentNow => {}
                linux_present::PaceAction::PollMs(timeout_ms) => {
                    if let Err(reason) = poll_wayland(&mut queue, shared, timeout_ms) {
                        peerparty_launcher_rt::logging::shell_note(&format!("wayland: mon {monitor} {reason}; closing window"));
                        shared.close.store(true, Ordering::Release);
                        break;
                    }
                    continue;
                }
                linux_present::PaceAction::FinishAt(deadline) => {
                    paced_finish = true;
                    pace_timer.finish_deadline(deadline, &shared.quit);
                    if shared.quit.load(Ordering::Acquire) {
                        break;
                    }
                    let late_poll = linux_present::poll_sources(shared, &wants, &mut takes, &mut dmabuf_seqs, &mut live_buf);
                    coalescer.note_poll(late_poll);
                    if late_poll.any_fresh {
                        last_frame_at = Instant::now();
                    }
                }
            }
            if !paced_finish {
                match coalescer.action(cur_sync, refresh_hz, dirty, last_present, poll.any_visible_shm) {
                    linux_present::CoalesceAction::PresentNow => {}
                    linux_present::CoalesceAction::WaitMs(timeout_ms) => {
                        if let Err(reason) = poll_wayland(&mut queue, shared, timeout_ms) {
                            peerparty_launcher_rt::logging::shell_note(&format!("wayland: mon {monitor} {reason}; closing window"));
                            shared.close.store(true, Ordering::Release);
                            break;
                        }
                        continue;
                    }
                }
            }
            if shared.quit.load(Ordering::Acquire) {
                break;
            }
            if !b.wait_slot() {
                continue;
            }
            if shared.quit.load(Ordering::Acquire) {
                break;
            }
            let acq_sem = swap.as_ref().unwrap().acquired[b.frame_slot()];
            let (swap_handle, swap_size, swap_format, can_render_target) = {
                let s = swap.as_ref().unwrap();
                (s.swap, s.size, s.format, s.can_render_target)
            };
            let mut index = 0u32;
            let r = unsafe { (f.acquire)(b.dev, swap_handle, 1_000_000_000, acq_sem, 0, &mut index) };
            if r == OUT_OF_DATE {
                let (next_swap, _, _, _, _) = state.resolve_swapchain_extent();
                swap = make_swap_for(&mut b, &f, vk_surface, next_swap, cur_sync, swap.take(), true);
                shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
                if let Some(ns) = swap.as_ref() {
                    state.swap_size = ns.size;
                    let eff_s120 = state.effective_scale_120();
                    shared.live_scale_120.store(eff_s120, Ordering::Release);
                    {
                        let mut bnd = lock(&shared.bounds);
                        bnd.dpi = scale_to_dpi(eff_s120 as f32 / 120.0);
                    }
                    sync_swap_extent(shared, ns.size);
                }
                last_present = None;
                dirty = true;
                continue;
            }
            if r != 0 && r != SUBOPTIMAL {
                continue;
            }
            linux_present::build_blit_panes(&wants, &takes, cur_stage, cur_upscale, &mut panes_buf);
            let Some((target, rendered)) = swap.as_ref().and_then(|s| {
                Some((*s.images.get(index as usize)?, *s.rendered.get(index as usize)?))
            }) else {
                continue;
            };
            let active_egui = effective_egui_layer(
                cur_egui.as_ref().map(|layer| (layer, egui_seen, &egui_tex_cache)),
                cur_overlay.is_some(),
                cur_egui_toast.as_ref().map(|layer| (layer, egui_toast_seen, &egui_toast_tex_cache)),
            );
            let active_overlay = if active_egui.is_some() {
                None
            } else {
                effective_overlay(cur_overlay.as_deref(), cur_toast.as_deref())
            };
            let active_overlay_rev = if cur_overlay.is_some() { (ov_seen << 1) | 1 } else { toast_seen << 1 };
            let drawn = b.record_with_egui_fmt(target, swap_size, swap_format, can_render_target, UNDEFINED, PRESENT_SRC, &panes_buf, active_overlay, active_overlay_rev, active_egui);
            if !b.submit(acq_sem, rendered) {
                continue;
            }
            if shared.quit.load(Ordering::Acquire) {
                break;
            }
            let pi = PresentInfo { s_type: 1000001001, next: 0, wait_count: 1, waits: &rendered, swap_count: 1, swaps: &swap_handle, indices: &index, results: std::ptr::null_mut() };
            let r = unsafe { (f.present)(b.queue, &pi) };
            if r == 0 || r == SUBOPTIMAL {
                last_present = Some(linux_present::next_present_timestamp(
                    is_mailbox,
                    cur_sync,
                    shared.refresh_hz.load(Ordering::Acquire),
                    last_present,
                    Instant::now(),
                ));
            }
            linux_present::finish_drawn_panes("wayland", monitor, &wants, &takes, &panes_buf, drawn, &mut logged_frame_gen, swap.as_ref());
            coalescer.on_present(dirty);
            dirty = false;
            if r == OUT_OF_DATE || r == SUBOPTIMAL {
                b.wait();
                let (next_swap, _, _, _, _) = state.resolve_swapchain_extent();
                swap = make_swap_for(&mut b, &f, vk_surface, next_swap, cur_sync, swap.take(), true);
                shared.supports_gpu_egui.store(b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target), Ordering::Release);
                let resized = swap.as_ref().is_some_and(|ns| {
                    state.swap_size = ns.size;
                    let eff_s120 = state.effective_scale_120();
                    shared.live_scale_120.store(eff_s120, Ordering::Release);
                    {
                        let mut bnd = lock(&shared.bounds);
                        bnd.dpi = scale_to_dpi(eff_s120 as f32 / 120.0);
                    }
                    sync_swap_extent(shared, ns.size)
                });
                if r == OUT_OF_DATE || resized {
                    last_present = None;
                    dirty = true;
                }
            }
        }

        linux_present::detach_all_rings(&wants);
        b.wait();
        if let Some(s) = swap.take() {
            drop_swap(&mut b, &f, s);
        }
        unsafe { (f.destroy_surface)(b.instance, vk_surface, 0) };
        drop(b);
        shared.supports_gpu_egui.store(false, Ordering::Release);
        shared.xid.store(0, Ordering::Release);
        shared.live_scale_120.store(0, Ordering::Release);
        if let Some(rp) = state.rel_pointer.take() {
            rp.destroy();
        }
        if let Some(dev) = state.cursor_shape_dev.take() {
            dev.destroy();
        }
        if let Some(ptr) = state.pointer.take()
            && ptr.version() >= 3
        {
            ptr.release();
        }
        if let Some(kb) = state.keyboard.take()
            && kb.version() >= 3
        {
            kb.release();
        }
        if let Some(fs) = frac_scale {
            fs.destroy();
        }
        if let Some(vp) = viewport {
            vp.destroy();
        }
        toplevel.destroy();
        xdg_surf.destroy();
        surface.destroy();
        let _ = conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_scale_extent_and_coordinate_transforms() {
        // 4K TV at 175% (210/120): logical 2194x1234 -> physical 3840x2160.
        assert_eq!(physical_extent_for_fractional_scale(2194, 1234, 210), (3840, 2160));
        // 1440p monitor at 125% (150/120): logical 2048x1152 -> physical 2560x1440.
        assert_eq!(physical_extent_for_fractional_scale(2048, 1152, 150), (2560, 1440));
        // 1080p at 150% (180/120): logical 1280x720 -> physical 1920x1080.
        assert_eq!(physical_extent_for_fractional_scale(1280, 720, 180), (1920, 1080));
        // Steam Deck 1280x800 at 100% (120/120).
        assert_eq!(physical_extent_for_fractional_scale(1280, 800, 120), (1280, 800));

        // Fullscreen physical snapping eliminates off-by-1 fractional rounding (1280x801 -> 1280x800).
        // 150% (180/120): logical 853x534 -> raw 1280x801 -> snapped to exact 1280x800.
        assert_eq!(physical_extent_for_fractional_scale(853, 534, 180), (1280, 801));
        assert_eq!(
            fullscreen_physical_extent(853, 534, 180, Some((1280, 800)), Some((853, 534))),
            ((1280, 800), true)
        );
        // 135% (162/120): logical 948x593 -> raw 1280x801 -> snapped to exact 1280x800.
        assert_eq!(physical_extent_for_fractional_scale(948, 593, 162), (1280, 801));
        assert_eq!(
            fullscreen_physical_extent(948, 593, 162, Some((1280, 800)), None),
            ((1280, 800), true)
        );
        // Exact match is not flagged as snapped.
        assert_eq!(
            fullscreen_physical_extent(2194, 1234, 210, Some((3840, 2160)), Some((2194, 1234))),
            ((3840, 2160), false)
        );
        // Non-fullscreen / distant size does not snap to output mode.
        assert_eq!(
            fullscreen_physical_extent(640, 400, 120, Some((1280, 800)), Some((1280, 800))),
            ((640, 400), false)
        );

        // Handheld wp_viewporter swapchain cap: 4K -> 1080p on SteamOS, untouched on desktop or <=1080p.
        assert_eq!(handheld_swapchain_extent((3840, 2160), true, true), ((1920, 1080), true));
        assert_eq!(handheld_swapchain_extent((2560, 1440), true, true), ((1920, 1080), true));
        assert_eq!(handheld_swapchain_extent((1920, 1080), true, true), ((1920, 1080), false));
        assert_eq!(handheld_swapchain_extent((1280, 800), true, true), ((1280, 800), false));
        assert_eq!(handheld_swapchain_extent((3840, 2160), false, true), ((3840, 2160), false));
        assert_eq!(handheld_swapchain_extent((3840, 2160), true, false), ((3840, 2160), false));
        assert_eq!(swapchain_scale_120((1920, 1080), (1920, 1080), 240), 120);
        assert_eq!(swapchain_scale_120((1280, 800), (948, 593), 162), 162);

        // Multi-monitor Wayland focus bitmask & effective focus decisions.
        let mut mask = 0u64;
        mask = wayland_focus_mask_update(mask, 0, true);
        mask = wayland_focus_mask_update(mask, 1, true);
        assert_eq!(mask, 0b11);
        // Monitor 0 Leave while Monitor 1 still holds focus keeps mask non-zero.
        mask = wayland_focus_mask_update(mask, 0, false);
        assert_eq!(mask, 0b10);
        assert!(wayland_effective_focus(mask, false, false));
        // Monitor 1 Leave drops mask to 0: stays focused only if XWayland session or couch mode.
        mask = wayland_focus_mask_update(mask, 1, false);
        assert_eq!(mask, 0);
        assert!(!wayland_effective_focus(0, false, false));
        assert!(wayland_effective_focus(0, true, false));
        assert!(wayland_effective_focus(0, false, true));

        // Pointer logical <-> physical roundtrip at 150% (180/120).
        assert_eq!(logical_to_physical_pos(100.0, 200.0, 180), (150, 300));
        let (lx, ly) = physical_to_logical_pos(150, 300, 180);
        assert!((lx - 100.0).abs() < 1e-6 && (ly - 200.0).abs() < 1e-6);

        // Mouse buttons and scroll wheel polarity (Wayland + = down -> Win32 -120).
        assert_eq!(wayland_button_to_mouse(BTN_LEFT), Some((MOUSE_LEFT, Some(true))));
        assert_eq!(wayland_button_to_mouse(BTN_RIGHT), Some((MOUSE_RIGHT, Some(false))));
        assert_eq!(wayland_button_to_mouse(BTN_MIDDLE), Some((MOUSE_MIDDLE, None)));
        assert_eq!(wayland_button_to_mouse(BTN_SIDE), Some((MOUSE_X1, None)));
        assert_eq!(wayland_button_to_mouse(BTN_EXTRA), Some((MOUSE_X2, None)));
        assert_eq!(wayland_button_to_mouse(0x999), None);

        let (steps_up, delta_up) = wayland_axis_to_wheel(-15.0);
        assert!((steps_up - 1.0).abs() < 1e-4 && delta_up == 120);
        let (steps_dn, delta_dn) = wayland_axis_to_wheel(15.0);
        assert!((steps_dn + 1.0).abs() < 1e-4 && delta_dn == -120);
    }

    #[test]
    fn target_output_selection_prefers_connector_name_then_origin_then_size() {
        let outputs = vec![
            ("eDP-1".into(), 0, 0, 1280, 800),
            ("HDMI-A-1".into(), 1280, 0, 3840, 2160),
        ];
        let tv = MonitorBounds { x: 1280, y: 0, width: 3840, height: 2160, dpi: 192 };
        let deck = MonitorBounds { x: 0, y: 0, width: 1280, height: 800, dpi: 96 };
        assert_eq!(select_target_output_index(&outputs, Some("HDMI-A-1"), deck, 0), Some(1));
        assert_eq!(select_target_output_index(&outputs, Some("edp-1"), tv, 1), Some(0));
        assert_eq!(select_target_output_index(&outputs, None, tv, 0), Some(1));
        assert_eq!(select_target_output_index(&outputs, None, deck, 1), Some(0));
        assert_eq!(select_target_output_index(&[], Some("HDMI-A-1"), tv, 0), None);
        assert_eq!(wayland_sync_bucket(0), 0);
        assert_eq!(wayland_sync_bucket(1), 1);
        assert_eq!(wayland_sync_bucket(2), 1);
        assert_eq!(wayland_sync_bucket(3), 1);
    }
}

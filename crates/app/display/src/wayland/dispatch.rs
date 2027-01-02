//! Wayland state struct and protocol `Dispatch` implementations for the native
//! Wayland compositor backend.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use peerparty_protocol::input_shm::MOUSE_LEFT;
use wayland_client::protocol::{
    wl_compositor, wl_keyboard, wl_output, wl_pointer, wl_registry, wl_seat, wl_surface,
};
use wayland_client::{Connection, Dispatch, Proxy, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::cursor_shape::v1::client::{
    wp_cursor_shape_device_v1, wp_cursor_shape_manager_v1,
};
use wayland_protocols::wp::fractional_scale::v1::client::{
    wp_fractional_scale_manager_v1, wp_fractional_scale_v1,
};
use wayland_protocols::wp::pointer_warp::v1::client::wp_pointer_warp_v1;
use wayland_protocols::wp::relative_pointer::zv1::client::{
    zwp_relative_pointer_manager_v1, zwp_relative_pointer_v1,
};
use wayland_protocols::wp::viewporter::client::{wp_viewport, wp_viewporter};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};
use wayland_protocols::xdg::xdg_output::zv1::client::{zxdg_output_manager_v1, zxdg_output_v1};

use super::{
    fullscreen_physical_extent, handheld_swapchain_extent, logical_to_physical_pos,
    physical_extent_for_fractional_scale, select_target_output_index, swapchain_scale_120,
    wayland_axis_to_wheel, wayland_button_to_mouse,
};
use crate::linux_shared::Shared;
use crate::wayland_outputs::WaylandOutputInfo;
use crate::x11::common::lock;
use crate::x11::focus::{set_wayland_focus, should_hide_x11_cursor, wayland_any_focused};
use crate::x11::input::{ForwardedInput, push_forwarded};
use peerparty_rt::display::MonitorBounds;
use peerparty_rt::linux_display::scale_to_dpi;

/// Syncs `shared.live_scale_120`, `shared.bounds.dpi`, and `shared.resized` when
/// the effective Wayland scale changes (including constant-swapchain scale changes
/// where `wp_viewport.set_destination` changed without rebuilding the swapchain).
pub(super) fn sync_wayland_scale(shared: &Shared, eff_s120: u32) -> bool {
    let prev_s120 = shared.live_scale_120.swap(eff_s120, Ordering::AcqRel);
    let next_dpi = scale_to_dpi(eff_s120 as f32 / 120.0);
    let dpi_changed = {
        let mut bnd = lock(&shared.bounds);
        if bnd.dpi != next_dpi {
            bnd.dpi = next_dpi;
            true
        } else {
            false
        }
    };
    let changed = prev_s120 != eff_s120 || dpi_changed;
    if changed {
        shared.resized.store(true, Ordering::Release);
    }
    changed
}

pub(super) type OutputModes = (Option<(u32, u32)>, Option<(u32, u32)>);
pub(super) type SwapchainExtent = ((u32, u32), (u32, u32), (u32, u32), bool, bool);

pub(super) struct WlState {
    pub(super) monitor: usize,
    pub(super) shared: Arc<Shared>,
    pub(super) compositor: Option<wl_compositor::WlCompositor>,
    pub(super) wm_base: Option<xdg_wm_base::XdgWmBase>,
    pub(super) xdg_output_mgr: Option<zxdg_output_manager_v1::ZxdgOutputManagerV1>,
    pub(super) frac_scale_mgr: Option<wp_fractional_scale_manager_v1::WpFractionalScaleManagerV1>,
    pub(super) viewporter: Option<wp_viewporter::WpViewporter>,
    pub(super) rel_ptr_mgr: Option<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1>,
    pub(super) ptr_warp: Option<wp_pointer_warp_v1::WpPointerWarpV1>,
    pub(super) cursor_shape_mgr: Option<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1>,
    pub(super) cursor_shape_dev: Option<wp_cursor_shape_device_v1::WpCursorShapeDeviceV1>,
    pub(super) outputs: Vec<WaylandOutputInfo>,
    pub(super) output_global_names: Vec<Option<u32>>,
    pub(super) target_output_idx: Option<usize>,
    pub(super) seat: Option<wl_seat::WlSeat>,
    pub(super) keyboard: Option<wl_keyboard::WlKeyboard>,
    pub(super) pointer: Option<wl_pointer::WlPointer>,
    pub(super) rel_pointer: Option<zwp_relative_pointer_v1::ZwpRelativePointerV1>,
    /// True once the initial `xdg_surface::configure` has been acknowledged.
    pub(super) configured: bool,
    /// Latest pending `xdg_toplevel::configure` size staged until the next `xdg_surface::configure`
    /// commit (orthogonal to `configured`: Wayland keeps sending configure resizes after init).
    pub(super) pending_logical: Option<(u32, u32)>,
    pub(super) logical_size: (u32, u32),
    pub(super) swap_size: (u32, u32),
    pub(super) has_viewport: bool,
    pub(super) low_power: bool,
    pub(super) scale_120: u32,
    pub(super) scale_changed: bool,
    pub(super) size_changed: bool,
    pub(super) pointer_enter_serial: Option<u32>,
    pub(super) pointer_pos_phys: (i32, i32),
    pub(super) last_ptr_phys: Option<(i32, i32)>,
    pub(super) last_mouse_at: Instant,
    pub(super) rel_rem_x: f64,
    pub(super) rel_rem_y: f64,
    pub(super) cur_cursor_hidden: bool,
}

pub(super) fn remove_output_global_entry(
    outputs: &mut [WaylandOutputInfo],
    output_global_names: &mut [Option<u32>],
    target_output_idx: &mut Option<usize>,
    size_changed: &mut bool,
    name: u32,
) -> bool {
    let Some(idx) = output_global_names.iter().position(|&n| n == Some(name)) else {
        return false;
    };
    if let Some(entry) = output_global_names.get_mut(idx) {
        *entry = None;
    }
    if let Some(o) = outputs.get_mut(idx) {
        if let Some(xdg) = o.xdg.take() {
            xdg.destroy();
        }
        if let Some(wl) = o.wl.take()
            && wl.version() >= 3
        {
            wl.release();
        }
        o.name.clear();
        o.phys_w = 0;
        o.phys_h = 0;
        o.log_w = 0;
        o.log_h = 0;
        o.log_x = 0;
        o.log_y = 0;
    }
    if *target_output_idx == Some(idx) {
        *target_output_idx = None;
        *size_changed = true;
    }
    true
}

pub(super) fn select_live_target_output_index(
    outputs: &[WaylandOutputInfo],
    output_global_names: &[Option<u32>],
    target_name: Option<&str>,
    target_bounds: MonitorBounds,
    fallback_idx: usize,
) -> Option<usize> {
    let mut live_indices = Vec::with_capacity(outputs.len());
    let mut out_summary = Vec::with_capacity(outputs.len());
    for (idx, o) in outputs.iter().enumerate() {
        if output_global_names.get(idx).copied().flatten().is_none() {
            continue;
        }
        let rot = matches!(o.transform, 1 | 3 | 5 | 7);
        let (pw, ph) = if rot {
            (o.phys_h, o.phys_w)
        } else {
            (o.phys_w, o.phys_h)
        };
        live_indices.push(idx);
        out_summary.push((o.name.clone(), o.log_x, o.log_y, pw, ph));
    }
    let rel_idx =
        select_target_output_index(&out_summary, target_name, target_bounds, fallback_idx)?;
    live_indices.get(rel_idx).copied()
}

impl WlState {
    fn target_output_modes(&self) -> OutputModes {
        let Some(o) = self.target_output_idx.and_then(|i| self.outputs.get(i)) else {
            return (None, None);
        };
        let phys = (o.phys_w > 0 && o.phys_h > 0).then(|| o.rotated_phys());
        let log = (o.log_w > 0 && o.log_h > 0).then_some((o.log_w as u32, o.log_h as u32));
        (phys, log)
    }

    fn remove_output_global(&mut self, name: u32) -> bool {
        remove_output_global_entry(
            &mut self.outputs,
            &mut self.output_global_names,
            &mut self.target_output_idx,
            &mut self.size_changed,
            name,
        )
    }

    pub(super) fn resolve_swapchain_extent(&self) -> SwapchainExtent {
        let raw = physical_extent_for_fractional_scale(
            self.logical_size.0,
            self.logical_size.1,
            self.scale_120,
        );
        let (out_phys, out_log) = self.target_output_modes();
        let (phys, snapped) = fullscreen_physical_extent(
            self.logical_size.0,
            self.logical_size.1,
            self.scale_120,
            out_phys,
            out_log,
        );
        let (swap_ext, capped) = handheld_swapchain_extent(phys, self.has_viewport, self.low_power);
        (swap_ext, phys, raw, snapped, capped)
    }

    pub(super) fn effective_scale_120(&self) -> u32 {
        swapchain_scale_120(self.swap_size, self.logical_size, self.scale_120)
    }

    pub(super) fn sync_cursor_visibility(&mut self) -> bool {
        if self.pointer.is_none()
            || self.pointer_enter_serial.is_none()
            || self.cursor_shape_dev.is_none()
        {
            return false;
        }
        let hide_cursor = self.shared.hide_cursor.load(Ordering::Acquire);
        let idle_hide_cursor = self.shared.idle_hide_cursor.load(Ordering::Acquire);
        let idle_elapsed = if needs_idle_elapsed(hide_cursor, idle_hide_cursor) {
            self.last_mouse_at.elapsed()
        } else {
            std::time::Duration::ZERO
        };
        let want_hidden = should_hide_x11_cursor(hide_cursor, idle_hide_cursor, idle_elapsed);
        let (next_hidden, action) =
            cursor_visibility_action(want_hidden, self.cur_cursor_hidden, true, true);
        self.cur_cursor_hidden = next_hidden;
        if let (Some(hide), Some(ptr), Some(serial)) =
            (action, &self.pointer, self.pointer_enter_serial)
        {
            if hide {
                ptr.set_cursor(serial, None, 0, 0);
                return true;
            } else if let Some(dev) = &self.cursor_shape_dev {
                dev.set_shape(serial, wp_cursor_shape_device_v1::Shape::Default);
                return true;
            }
        }
        false
    }
}

/// Returns `true` only when cursor visibility depends on mouse idle elapsed time.
pub(super) fn needs_idle_elapsed(hide_cursor: bool, idle_hide_cursor: bool) -> bool {
    !hide_cursor && idle_hide_cursor
}

pub(super) fn cursor_visibility_action(
    want_hidden: bool,
    cur_hidden: bool,
    has_pointer_and_serial: bool,
    has_cursor_shape_dev: bool,
) -> (bool, Option<bool>) {
    if want_hidden == cur_hidden || !has_pointer_and_serial {
        return (cur_hidden, None);
    }
    if !has_cursor_shape_dev {
        // Without wp_cursor_shape_manager_v1 we cannot restore the default cursor shape,
        // so do not hide it and keep `cur_hidden` accurate if it was already hidden.
        return (cur_hidden, None);
    }
    (want_hidden, Some(want_hidden))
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
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_compositor" if state.compositor.is_none() => {
                    state.compositor = Some(registry.bind::<wl_compositor::WlCompositor, _, _>(
                        name,
                        version.min(4),
                        qh,
                        (),
                    ));
                }
                "xdg_wm_base" if state.wm_base.is_none() => {
                    state.wm_base = Some(registry.bind::<xdg_wm_base::XdgWmBase, _, _>(
                        name,
                        version.min(2),
                        qh,
                        (),
                    ));
                }
                "wl_seat" if state.seat.is_none() => {
                    state.seat =
                        Some(registry.bind::<wl_seat::WlSeat, _, _>(name, version.min(7), qh, ()));
                }
                "wl_output" => {
                    let idx = state.outputs.len();
                    let out =
                        registry.bind::<wl_output::WlOutput, _, _>(name, version.min(4), qh, idx);
                    let xdg = state
                        .xdg_output_mgr
                        .as_ref()
                        .map(|m| m.get_xdg_output(&out, qh, idx));
                    state.outputs.push(WaylandOutputInfo {
                        wl: Some(out),
                        xdg,
                        ..Default::default()
                    });
                    state.output_global_names.push(Some(name));
                }
                "zxdg_output_manager_v1" if state.xdg_output_mgr.is_none() => {
                    let mgr = registry.bind::<zxdg_output_manager_v1::ZxdgOutputManagerV1, _, _>(
                        name,
                        version.min(3),
                        qh,
                        (),
                    );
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
                    state.viewporter =
                        Some(registry.bind::<wp_viewporter::WpViewporter, _, _>(name, 1, qh, ()));
                }
                "zwp_relative_pointer_manager_v1" if state.rel_ptr_mgr.is_none() => {
                    let mgr = registry
                        .bind::<zwp_relative_pointer_manager_v1::ZwpRelativePointerManagerV1, _, _>(
                            name,
                            1,
                            qh,
                            (),
                        );
                    if let Some(ptr) = &state.pointer
                        && state.rel_pointer.is_none()
                    {
                        state.rel_pointer = Some(mgr.get_relative_pointer(ptr, qh, ()));
                    }
                    state.rel_ptr_mgr = Some(mgr);
                }
                "wp_pointer_warp_v1" if state.ptr_warp.is_none() => {
                    state.ptr_warp = Some(
                        registry.bind::<wp_pointer_warp_v1::WpPointerWarpV1, _, _>(name, 1, qh, ()),
                    );
                }
                "wp_cursor_shape_manager_v1" if state.cursor_shape_mgr.is_none() => {
                    let mgr = registry
                        .bind::<wp_cursor_shape_manager_v1::WpCursorShapeManagerV1, _, _>(
                            name,
                            1,
                            qh,
                            (),
                        );
                    if let Some(ptr) = &state.pointer
                        && state.cursor_shape_dev.is_none()
                    {
                        state.cursor_shape_dev = Some(mgr.get_pointer(ptr, qh, ()));
                    }
                    state.cursor_shape_mgr = Some(mgr);
                }
                _ => {}
            }
        } else if let wl_registry::Event::GlobalRemove { name } = event {
            state.remove_output_global(name);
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
        if let Some(o) = state.outputs.get_mut(idx)
            && o.apply_wl_output_event(event)
            && state.target_output_idx == Some(idx)
        {
            state.size_changed = true;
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
        if let Some(o) = state.outputs.get_mut(idx)
            && o.apply_xdg_output_event(event)
            && state.target_output_idx == Some(idx)
        {
            state.size_changed = true;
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
                peerparty_rt::logging::shell_note(&format!(
                    "wayland: mon {} xdg_toplevel Close received",
                    state.monitor
                ));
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
                sync_wayland_scale(&state.shared, eff_s120);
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
        if let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(caps),
        } = event
        {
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
                let had_pointer = state.pointer.is_some();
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
                state.rel_rem_x = 0.0;
                state.rel_rem_y = 0.0;
                if had_pointer {
                    if crate::unix::input::is_captured_on(state.monitor) {
                        crate::unix::input::push_button(true, false);
                        crate::unix::input::push_button(false, false);
                    }
                    push_forwarded(ForwardedInput::ReleaseAll);
                }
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
                if let Some(vk) = u16::try_from(key)
                    .ok()
                    .and_then(peerparty_input::input_hub::linux_raw::evdev_key_to_vk)
                {
                    let captured =
                        crate::unix::input::push_key_on(state.monitor, u32::from(vk), down);
                    if !captured {
                        push_forwarded(ForwardedInput::Key {
                            monitor: state.monitor,
                            vk,
                            down,
                        });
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
            wl_pointer::Event::Enter {
                serial,
                surface_x,
                surface_y,
                ..
            } => {
                state.pointer_enter_serial = Some(serial);
                let (cx, cy) =
                    logical_to_physical_pos(surface_x, surface_y, state.effective_scale_120());
                state.pointer_pos_phys = (cx, cy);
                state.last_ptr_phys = Some((cx, cy));
                let (ox, oy) = state.shared.cached_origin();
                crate::unix::input::record_cursor_pos_on(
                    state.monitor,
                    ox.saturating_add(cx),
                    oy.saturating_add(cy),
                );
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
            wl_pointer::Event::Motion {
                surface_x,
                surface_y,
                ..
            } => {
                state.last_mouse_at = Instant::now();
                let (cx, cy) =
                    logical_to_physical_pos(surface_x, surface_y, state.effective_scale_120());
                state.pointer_pos_phys = (cx, cy);
                let (dx, dy) = match state.last_ptr_phys.replace((cx, cy)) {
                    Some((px, py)) => (cx.saturating_sub(px), cy.saturating_sub(py)),
                    None => (0, 0),
                };
                let (ox, oy) = state.shared.cached_origin();
                let (abs_x, abs_y) = (ox.saturating_add(cx), oy.saturating_add(cy));
                crate::unix::input::record_cursor_pos_on(state.monitor, abs_x, abs_y);
                if crate::unix::input::is_captured_on(state.monitor) {
                    crate::unix::input::push_pos_on(state.monitor, abs_x, abs_y);
                } else if state.rel_pointer.is_none() {
                    push_forwarded(ForwardedInput::MouseMove {
                        monitor: state.monitor,
                        cx,
                        cy,
                        dx,
                        dy,
                    });
                } else {
                    push_forwarded(ForwardedInput::MouseMove {
                        monitor: state.monitor,
                        cx,
                        cy,
                        dx: 0,
                        dy: 0,
                    });
                }
            }
            wl_pointer::Event::Button {
                button, state: bs, ..
            } => {
                let down = match bs {
                    WEnum::Value(wl_pointer::ButtonState::Pressed) => true,
                    WEnum::Value(wl_pointer::ButtonState::Released) => false,
                    _ => return,
                };
                if down {
                    state.last_mouse_at = Instant::now();
                }
                let Some((bit, shell_btn)) = wayland_button_to_mouse(button) else {
                    return;
                };
                let (cx, cy) = state.pointer_pos_phys;
                let (ox, oy) = state.shared.cached_origin();
                let (abs_x, abs_y) = (ox.saturating_add(cx), oy.saturating_add(cy));
                crate::unix::input::record_cursor_pos_on(state.monitor, abs_x, abs_y);
                let captured = crate::unix::input::is_captured_on(state.monitor);
                if captured {
                    crate::unix::input::push_pos_on(state.monitor, abs_x, abs_y);
                    if let Some(left) = shell_btn {
                        crate::unix::input::push_button(left, down);
                    }
                } else {
                    if down && bit == MOUSE_LEFT {
                        *lock(&state.shared.click) = Some((cx, cy));
                    }
                    push_forwarded(ForwardedInput::MouseButton {
                        monitor: state.monitor,
                        cx,
                        cy,
                        bit,
                        down,
                    });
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
                    push_forwarded(ForwardedInput::MouseWheel {
                        monitor: state.monitor,
                        cx,
                        cy,
                        delta,
                    });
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
        if let zwp_relative_pointer_v1::Event::RelativeMotion {
            dx_unaccel,
            dy_unaccel,
            ..
        } = event
        {
            state.last_mouse_at = Instant::now();
            if crate::unix::input::is_captured_on(state.monitor)
                || state.pointer_enter_serial.is_none()
            {
                return;
            }
            if dx_unaccel.is_finite() {
                state.rel_rem_x += dx_unaccel;
            }
            if dy_unaccel.is_finite() {
                state.rel_rem_y += dy_unaccel;
            }
            let dx = state.rel_rem_x.trunc() as i32;
            let dy = state.rel_rem_y.trunc() as i32;
            state.rel_rem_x -= f64::from(dx);
            state.rel_rem_y -= f64::from(dy);
            if dx != 0 || dy != 0 {
                let (cx, cy) = state.pointer_pos_phys;
                push_forwarded(ForwardedInput::MouseMove {
                    monitor: state.monitor,
                    cx,
                    cy,
                    dx,
                    dy,
                });
            }
        }
    }
}

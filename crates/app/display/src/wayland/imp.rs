//! Unix Wayland surface lifecycle, Vulkan swapchain setup, and compositor event loop.

use std::ffi::c_void;
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use wayland_client::protocol::wl_surface;
use wayland_client::{Connection, Proxy};
use wayland_protocols::wp::fractional_scale::v1::client::wp_fractional_scale_v1;
use wayland_protocols::wp::viewporter::client::wp_viewport;
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel};

use super::dispatch::{WlState, select_live_target_output_index};
use super::{physical_to_logical_pos, wayland_sync_bucket};
use crate::linux_present;
use crate::x11::{
    Shared, Swap, SwapFns, WaylandWindowGuard, apply_pending_bounds_update,
    demote_xwayland_game_windows, drop_swap, lock, make_swap_for, minimize_steam_windows,
    present_mode_name, sync_swap_extent,
};
use peerparty_gfx::vkblit::{Blitter, vkfn};
use peerparty_rt::display::MonitorBounds;
use peerparty_rt::linux_display::{scale_to_dpi, wayland_fractional_scale};

#[repr(C)]
struct WaylandSurfaceCreateInfo {
    s_type: u32,
    p_next: usize,
    flags: u32,
    display: *mut c_void,
    surface: *mut c_void,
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
        libc::pollfd {
            fd: wl_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: -1,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    let mut nfds = 1usize;
    if let Some(w) = &shared.wake
        && let Some(pfd) = pfds.get_mut(1)
    {
        pfd.fd = w.read_fd;
        nfds = 2;
    }
    // SAFETY: `pfds` is a stack array of length 2 and `nfds` is 1 or 2.
    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds as libc::nfds_t, timeout_ms) };
    if rc < 0 {
        drop(guard);
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            return Ok(());
        }
        return Err("poll-error");
    }
    if rc > 0
        && let Some(pfd0) = pfds.first()
    {
        if pfd0.revents & libc::POLLIN != 0 {
            if let Err(e) = guard.read() {
                let transient = matches!(
                    &e,
                    wayland_client::backend::WaylandError::Io(io)
                        if matches!(
                            io.kind(),
                            std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                        )
                );
                if !transient {
                    return Err("read-error");
                }
            }
            return Ok(());
        }
        if pfd0.revents & (libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0 {
            drop(guard);
            return Err("compositor-hangup");
        }
    }
    drop(guard);
    Ok(())
}

struct WaylandSurface {
    conn: Connection,
    queue: wayland_client::EventQueue<WlState>,
    state: WlState,
    surface: wl_surface::WlSurface,
    frac_scale: Option<wp_fractional_scale_v1::WpFractionalScaleV1>,
    viewport: Option<wp_viewport::WpViewport>,
    xdg_surf: xdg_surface::XdgSurface,
    toplevel: xdg_toplevel::XdgToplevel,
}

struct WaylandVk {
    b: Blitter,
    f: SwapFns,
    surface: u64,
    swap: Option<Swap>,
}

fn init_wayland_surface(
    shared: &Arc<Shared>,
    monitor: usize,
    target_bounds: MonitorBounds,
    output_name: Option<&str>,
    title: &str,
) -> Option<WaylandSurface> {
    let conn = Connection::connect_to_env().ok()?;
    let mut queue = conn.new_event_queue::<WlState>();
    let qh = queue.handle();
    let _reg = conn.display().get_registry(&qh, ());
    let init_scale_120 = ((target_bounds.dpi.max(72) as f32 / 96.0) * 120.0)
        .round()
        .clamp(60.0, 480.0) as u32;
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
        output_global_names: Vec::new(),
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
        low_power: peerparty_rt::steamos::is_steamos(),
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
        return None;
    }
    let (Some(compositor), Some(wm_base)) = (state.compositor.clone(), state.wm_base.clone())
    else {
        return None;
    };
    let surface = compositor.create_surface(&qh, ());
    let frac_scale = state
        .frac_scale_mgr
        .as_ref()
        .map(|m| m.get_fractional_scale(&surface, &qh, ()));
    let viewport = state
        .viewporter
        .as_ref()
        .map(|v| v.get_viewport(&surface, &qh, ()));
    state.has_viewport = viewport.is_some();
    let xdg_surf = wm_base.get_xdg_surface(&surface, &qh, ());
    let toplevel = xdg_surf.get_toplevel(&qh, ());
    toplevel.set_title(title.to_string());
    toplevel.set_app_id("peerparty".to_string());

    let target_idx = select_live_target_output_index(
        &state.outputs,
        &state.output_global_names,
        output_name,
        target_bounds,
        monitor,
    );
    state.target_output_idx = target_idx;
    if let Some(o) = target_idx.and_then(|i| state.outputs.get(i)) {
        if o.log_w > 0 && o.log_h > 0 {
            state.logical_size = (o.log_w as u32, o.log_h as u32);
        }
        let est_scale = wayland_fractional_scale(
            o.phys_w,
            o.phys_h,
            o.transform,
            o.log_w,
            o.log_h,
            o.int_scale,
        );
        state.scale_120 = (est_scale * 120.0).round().clamp(60.0, 480.0) as u32;
        toplevel.set_fullscreen(o.wl.as_ref());
    } else {
        toplevel.set_fullscreen(None);
    }
    surface.commit();

    let conf_start = Instant::now();
    while !state.configured && conf_start.elapsed() < Duration::from_millis(800) {
        if queue.roundtrip(&mut state).is_err() {
            return None;
        }
    }
    if !state.configured {
        return None;
    }
    Some(WaylandSurface {
        conn,
        queue,
        state,
        surface,
        frac_scale,
        viewport,
        xdg_surf,
        toplevel,
    })
}

fn create_wayland_vk(
    wl_display_ptr: *mut c_void,
    wl_surface_ptr: *mut c_void,
    swap_req: (u32, u32),
    cur_sync: u8,
) -> Option<WaylandVk> {
    type CreateWayland =
        unsafe extern "system" fn(usize, *const WaylandSurfaceCreateInfo, usize, *mut u64) -> i32;
    type Support = unsafe extern "system" fn(usize, u32, u64, *mut u32) -> i32;
    type DestroySurface = unsafe extern "system" fn(usize, u64, usize);
    let (mut b, vk_surface) = Blitter::new(
        &[c"VK_KHR_surface", c"VK_KHR_wayland_surface"],
        &[c"VK_KHR_swapchain"],
        |vk, instance| {
            let Some(create) = vkfn!(
                vk.instance_fn(instance, c"vkCreateWaylandSurfaceKHR"),
                CreateWayland
            ) else {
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
            // SAFETY: `create` is `vkCreateWaylandSurfaceKHR` for `instance`; `info` holds
            // live non-null Wayland display/surface pointers checked by `run`, and `&mut s` is valid.
            unsafe { create(instance, &info, 0, &mut s) };
            s
        },
        |vk, instance, phys, family, vk_surf| {
            let Some(support) = vkfn!(
                vk.instance_fn(instance, c"vkGetPhysicalDeviceSurfaceSupportKHR"),
                Support
            ) else {
                return false;
            };
            let mut yes = 0u32;
            if vk_surf == 0 {
                return false;
            }
            // SAFETY: `support` is loaded from `instance`, `vk_surf` is non-zero, and `&mut yes` is valid.
            let support_res = unsafe { support(phys, family, vk_surf, &mut yes) };
            support_res == 0 && yes != 0
        },
    )?;
    let Some(f) = SwapFns::load(&b) else {
        if let Some(destroy_surface) = vkfn!(
            b.vk.instance_fn(b.instance, c"vkDestroySurfaceKHR"),
            DestroySurface
        ) {
            // SAFETY: `destroy_surface` matches `b.instance`, and `vk_surface` is not used after this call.
            unsafe { destroy_surface(b.instance, vk_surface, 0) };
        }
        drop(b);
        return None;
    };
    let swap = make_swap_for(&mut b, &f, vk_surface, swap_req, cur_sync, None, true);
    if swap.is_none() {
        // SAFETY: `f.destroy_surface` was loaded from `b.instance`, no swapchain exists, and `vk_surface` is dropped.
        unsafe { (f.destroy_surface)(b.instance, vk_surface, 0) };
        drop(b);
        return None;
    }
    Some(WaylandVk {
        b,
        f,
        surface: vk_surface,
        swap,
    })
}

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

fn apply_wayland_resize(
    ws: &mut WaylandSurface,
    shared: &Arc<Shared>,
    vk: &mut WaylandVk,
    cur_sync: u8,
    sync_mode_changed: bool,
    pl: &mut linux_present::PresentLoop,
) {
    ws.state.size_changed = false;
    ws.state.scale_changed = false;
    if let Some(vp) = &ws.viewport {
        vp.set_destination(
            ws.state.logical_size.0 as i32,
            ws.state.logical_size.1 as i32,
        );
    }
    let (next_swap, next_phys, raw_phys, snapped, capped) = ws.state.resolve_swapchain_extent();
    if vk.swap.as_ref().is_none_or(|s| s.size != next_swap) || sync_mode_changed {
        vk.b.wait();
        vk.swap = make_swap_for(
            &mut vk.b,
            &vk.f,
            vk.surface,
            next_swap,
            cur_sync,
            vk.swap.take(),
            true,
        );
        shared.supports_gpu_egui.store(
            vk.b.has_gpu_egui() && vk.swap.as_ref().is_some_and(|s| s.can_render_target),
            Ordering::Release,
        );
        let new_size = vk.swap.as_ref().map_or(next_swap, |s| s.size);
        let mode_name = vk
            .swap
            .as_ref()
            .map_or("NONE", |s| present_mode_name(s.present_mode));
        let img_count = vk.swap.as_ref().map_or(0, |s| s.images.len());
        ws.state.swap_size = new_size;
        let _ = sync_wayland_scale(shared, ws.state.effective_scale_120());
        peerparty_rt::logging::shell_note(&format!(
            "wayland: mon {} resize logical={}x{} scale={:.3}x ({}/120) raw={}x{} -> phys={}x{} swap={}x{} (snapped={snapped}, capped={capped}, mode={mode_name}, images={img_count})",
            ws.state.monitor,
            ws.state.logical_size.0,
            ws.state.logical_size.1,
            ws.state.scale_120 as f32 / 120.0,
            ws.state.scale_120,
            raw_phys.0,
            raw_phys.1,
            next_phys.0,
            next_phys.1,
            new_size.0,
            new_size.1,
        ));
        sync_swap_extent(shared, new_size);
        pl.last_present = None;
        pl.dirty = true;
    } else {
        let scale_changed = sync_wayland_scale(shared, ws.state.effective_scale_120());
        if ws.viewport.is_some() || scale_changed {
            pl.last_present = None;
            pl.dirty = true;
        }
    }
}

fn update_xwayland_demotion(
    shared: &Arc<Shared>,
    any_visible_source: bool,
    live_change: Option<(bool, bool)>,
    demote_until: &mut Option<Instant>,
    last_demote: &mut Option<Instant>,
) {
    if let Some((newly_live, any_live)) = live_change {
        if any_live && !shared.quit.load(Ordering::Acquire) {
            demote_xwayland_game_windows();
            if newly_live {
                minimize_steam_windows();
            }
            let now = Instant::now();
            *last_demote = Some(now);
            *demote_until = Some(now + Duration::from_secs(15));
        }
    } else if any_visible_source
        && !shared.quit.load(Ordering::Acquire)
        && demote_until.is_some_and(|until| Instant::now() < until)
        && last_demote.is_none_or(|t| t.elapsed() >= Duration::from_millis(1500))
    {
        demote_xwayland_game_windows();
        *last_demote = Some(Instant::now());
    }
}

fn teardown_wayland(
    mut ws: WaylandSurface,
    shared: &Arc<Shared>,
    pl: linux_present::PresentLoop,
    mut vk: WaylandVk,
) {
    pl.detach_all_rings();
    vk.b.wait();
    if let Some(s) = vk.swap.take() {
        drop_swap(&mut vk.b, &vk.f, s);
    }
    // SAFETY: `vk.b.wait()` finished and any swapchain was destroyed above before freeing `vk.surface`.
    unsafe { (vk.f.destroy_surface)(vk.b.instance, vk.surface, 0) };
    drop(vk.b);
    shared.supports_gpu_egui.store(false, Ordering::Release);
    shared.xid.store(0, Ordering::Release);
    shared.live_scale_120.store(0, Ordering::Release);
    if let Some(rp) = ws.state.rel_pointer.take() {
        rp.destroy();
    }
    if let Some(dev) = ws.state.cursor_shape_dev.take() {
        dev.destroy();
    }
    if let Some(ptr) = ws.state.pointer.take()
        && ptr.version() >= 3
    {
        ptr.release();
    }
    if let Some(kb) = ws.state.keyboard.take()
        && kb.version() >= 3
    {
        kb.release();
    }
    if let Some(fs) = ws.frac_scale {
        fs.destroy();
    }
    if let Some(vp) = ws.viewport {
        vp.destroy();
    }
    ws.toplevel.destroy();
    ws.xdg_surf.destroy();
    ws.surface.destroy();
    let _ = ws.conn.flush();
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
    let Some(mut ws) = init_wayland_surface(shared, monitor, target_bounds, output_name, title)
    else {
        let _ = ready.send(false);
        return;
    };
    // Apply wp_viewport destination size so the Vulkan swapchain can render 1:1 native
    // physical pixels with buffer_scale == 1 (zero XWayland fractional blur).
    if let Some(vp) = &ws.viewport {
        vp.set_destination(
            ws.state.logical_size.0 as i32,
            ws.state.logical_size.1 as i32,
        );
    }
    let (swap_req, phys_size, raw_phys, snapped, capped) = ws.state.resolve_swapchain_extent();
    ws.state.swap_size = swap_req;
    let eff_scale_120 = ws.state.effective_scale_120();
    shared
        .live_scale_120
        .store(eff_scale_120, Ordering::Release);
    {
        let mut bnd = lock(&shared.bounds);
        bnd.width = swap_req.0;
        bnd.height = swap_req.1;
        bnd.dpi = scale_to_dpi(eff_scale_120 as f32 / 120.0);
    }
    let wl_display_ptr = ws.conn.backend().display_ptr().cast::<c_void>();
    let wl_surface_ptr = ws.surface.id().as_ptr().cast::<c_void>();
    if wl_display_ptr.is_null() || wl_surface_ptr.is_null() {
        let _ = ready.send(false);
        return;
    }

    let mut cur_sync = shared.sync_interval.load(Ordering::Acquire);
    let mut cur_upscale = shared.upscale.load(Ordering::Acquire);
    let Some(mut vk) = create_wayland_vk(wl_display_ptr, wl_surface_ptr, swap_req, cur_sync) else {
        let _ = ready.send(false);
        return;
    };
    *lock(&shared.host_dmabuf_caps) = vk.b.host_dmabuf_caps();
    shared.supports_gpu_egui.store(
        vk.b.has_gpu_egui() && vk.swap.as_ref().is_some_and(|s| s.can_render_target),
        Ordering::Release,
    );
    shared.xid.store(wl_surface_ptr as u64, Ordering::Release);
    let _wl_guard = WaylandWindowGuard::register(monitor);
    let (actual_swap, mode_name, img_count) = if let Some(s) = &vk.swap {
        ws.state.swap_size = s.size;
        let eff_s120 = ws.state.effective_scale_120();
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
        ws.state.logical_size.0,
        ws.state.logical_size.1,
        ws.state.scale_120 as f32 / 120.0,
        ws.state.scale_120,
        raw_phys.0,
        raw_phys.1,
        phys_size.0,
        phys_size.1,
        actual_swap.0,
        actual_swap.1,
        ws.viewport.is_some()
    );
    eprintln!("peerparty: session: {open_msg}");
    peerparty_rt::logging::shell_note(&open_msg);
    let _ = ready.send(true);

    let mut pl = linux_present::PresentLoop::new();
    let mut xwayland_demote_until: Option<Instant> = None;
    let mut last_xwayland_demote: Option<Instant> = None;
    ws.state.scale_changed = false;
    ws.state.size_changed = false;

    while !shared.quit.load(Ordering::Acquire) {
        if let Some(w) = &shared.wake {
            w.drain();
        }
        if let Err(e) = ws.queue.dispatch_pending(&mut ws.state) {
            peerparty_rt::logging::shell_note(&format!(
                "wayland: mon {monitor} dispatch_pending failed: {e}"
            ));
            shared.close.store(true, Ordering::Release);
            break;
        }
        if let Some((wx, wy)) = lock(&shared.pending_warp).take() {
            ws.state.pointer_pos_phys = (wx, wy);
            ws.state.last_ptr_phys = Some((wx, wy));
            if let (Some(warp), Some(ptr), Some(serial)) = (
                &ws.state.ptr_warp,
                &ws.state.pointer,
                ws.state.pointer_enter_serial,
            ) {
                let (lx, ly) = physical_to_logical_pos(wx, wy, ws.state.effective_scale_120());
                warp.warp_pointer(&ws.surface, ptr, lx, ly, serial);
            }
        }
        if let Some(nb) = lock(&shared.pending_bounds).take() {
            apply_pending_bounds_update(shared, nb, true);
            pl.dirty = true;
        }
        ws.state.sync_cursor_visibility();
        let want_sync = shared.sync_interval.load(Ordering::Acquire);
        let sync_mode_changed = wayland_sync_bucket(want_sync) != wayland_sync_bucket(cur_sync);
        cur_sync = want_sync;
        let want_upscale = shared.upscale.load(Ordering::Acquire);
        if want_upscale != cur_upscale {
            cur_upscale = want_upscale;
            pl.dirty = true;
        }
        if ws.state.size_changed || ws.state.scale_changed || sync_mode_changed {
            apply_wayland_resize(
                &mut ws,
                shared,
                &mut vk,
                cur_sync,
                sync_mode_changed,
                &mut pl,
            );
        }
        let _ = ws.conn.flush();

        pl.sync_overlays(shared);
        let (poll, live_change) = pl.sync_wants_and_poll(shared, &mut vk.b);
        update_xwayland_demotion(
            shared,
            poll.any_visible_source,
            live_change,
            &mut xwayland_demote_until,
            &mut last_xwayland_demote,
        );
        let vk_surface = vk.surface;
        if !pl.step_present(
            crate::linux_present::StepPresentArgs {
                backend: "wayland",
                monitor,
                shared,
                cur_sync,
                cur_upscale,
                poll,
                b: &mut vk.b,
                f: &vk.f,
                swap: &mut vk.swap,
            },
            |timeout_ms| {
                if let Err(reason) = poll_wayland(&mut ws.queue, shared, timeout_ms) {
                    peerparty_rt::logging::shell_note(&format!(
                        "wayland: mon {monitor} {reason}; closing window"
                    ));
                    shared.close.store(true, Ordering::Release);
                    return false;
                }
                true
            },
            |b, swap| {
                let (next_swap, _, _, _, _) = ws.state.resolve_swapchain_extent();
                *swap = make_swap_for(b, &vk.f, vk_surface, next_swap, cur_sync, swap.take(), true);
                shared.supports_gpu_egui.store(
                    b.has_gpu_egui() && swap.as_ref().is_some_and(|s| s.can_render_target),
                    Ordering::Release,
                );
                swap.as_ref().is_some_and(|ns| {
                    ws.state.swap_size = ns.size;
                    let scale_changed = sync_wayland_scale(shared, ws.state.effective_scale_120());
                    sync_swap_extent(shared, ns.size) || scale_changed
                })
            },
        ) {
            break;
        }
    }

    teardown_wayland(ws, shared, pl, vk);
}

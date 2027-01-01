//! DXGI's present, for Direct3D 10, 11 and 12 games. `IDXGISwapChain`'s methods live in
//! dxgi.dll and every swap chain shares them, so a throwaway WARP device and swap chain
//! (on a hidden window, released straight away) gives their addresses: `Present` (slot
//! 8), `ResizeBuffers` (13), `Present1` (22 on IDXGISwapChain1) and `ResizeBuffers1` (39
//! on IDXGISwapChain3).
//!
//! On present:
//! - Reports viewport dimensions / HWND / API (`report_viewport`) whenever dirty.
//! - When the overlay frame is visible, composites it over the back buffer via D3D11 or
//!   D3D11On12.
//! - When the session's window draws the copy's frames (`capture::enabled()`), copies the
//!   back buffer, overlay and all, into a shared texture (capture.rs: `D3d11Capture` on
//!   Direct3D 11, `D3d12Frames` on Direct3D 12's direct queue).
//! - A split-screen copy is never told its frames are hidden (`DXGI_STATUS_OCCLUDED`): its
//!   window sits behind the session's, and some engines stop drawing when they hear it.
//!
//! `SetColorSpace1` (38 on IDXGISwapChain3) says how an HDR game's values are encoded: an
//! HDR10 one's R10G10B10A2 buffers hold PQ-encoded BT.2020 colour, which looks washed out
//! read as sRGB. Games set it right after making the swap chain, before its first
//! present, and again when the player turns HDR on or off without new buffers, so each
//! swap chain's is kept from the start; the frames shared with the session and the
//! overlay drawn into them follow it.
//!
//! Under a translation layer that draws with Vulkan (DXVK on Windows or under Wine), the
//! Vulkan hooks see the same frames, last: they draw and copy them, and this side only
//! reports the viewport (`super::lower_layer_presents`).

use std::sync::atomic::Ordering;

use peerparty_base::com::d3d11::{ID3D11Device, ID3D11DeviceContext};
use peerparty_base::com::{ComPtr, ComRef};

use super::E_FAIL;
use super::capture;
pub(super) use super::com::SwapChainDesc;
use super::com::{
    self, DxgiSwapChain1Ext, DxgiSwapChain3Ext, DxgiSwapChainExt, HiddenWindow, IDXGISwapChain,
    IDXGISwapChain1, IDXGISwapChain3,
};
use super::{d3d12, frame};
use crate::log;
use crate::sys::detour::DetourSlot;
use crate::sys::lock_order::{LockLevel, lock_ordered};

#[path = "dxgi_redirect.rs"]
mod dxgi_redirect;
#[path = "dxgi_state.rs"]
mod dxgi_state;
#[path = "dxgi_tables.rs"]
mod dxgi_tables;

pub(super) use dxgi_redirect::has_early_redirect;
pub use dxgi_redirect::redirect;
use dxgi_state::{
    Drawer, EARLY, Kind, PresentRestoreGuard, STATE, collect_generations, drain_pending_evicts,
    drawer, evict_swap_state, note_color_space, prepare_resize, query_device,
    register_swap_destruction_notifier, state_for,
};
pub(super) use dxgi_state::{color_space, forget, window_destroyed};
#[cfg(test)]
use dxgi_tables::{
    DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET, MAX_COLOR_SPACES, MAX_STATES,
};
use dxgi_tables::{HOOKS, Present, Present1, Resize, Resize1, SetColorSpace, is_device_removed_hr};

pub fn install() -> bool {
    if com::module("dxgi.dll").is_null() {
        return false;
    }
    let _early = super::FlagGuard::enter(&EARLY);
    let Some(win) = HiddenWindow::new() else {
        return false;
    };
    type Create = unsafe extern "system" fn(
        usize,
        u32,
        usize,
        u32,
        *const u32,
        u32,
        u32,
        *const SwapChainDesc,
        *mut usize,
        *mut usize,
        *mut u32,
        *mut usize,
    ) -> i32;
    let Some(f) = com::proc(com::load("d3d11.dll"), c"D3D11CreateDeviceAndSwapChain") else {
        return false;
    };
    // SAFETY: `D3D11CreateDeviceAndSwapChain` matches `Create`.
    let create: Create = unsafe { std::mem::transmute(f) };
    let desc = SwapChainDesc {
        width: 64,
        height: 64,
        refresh_num: 60,
        refresh_den: 1,
        format: 28,
        scanline: 0,
        scaling: 0,
        sample_count: 1,
        sample_quality: 0,
        usage: 0x20,
        buffer_count: 1,
        window: win.0 as usize,
        windowed: 1,
        effect: 0,
        flags: 0,
    };
    let (mut swap_raw, mut dev_raw, mut fl, mut ctx_raw) = (0usize, 0usize, 0u32, 0usize);
    // WARP, else the GPU's driver (Wine's DXGI and DXVK have no WARP).
    let mut hr = 0;
    for driver in [5u32, 1] {
        // SAFETY: Output pointers and `desc` point to live stack locals.
        hr = unsafe {
            create(
                0,
                driver,
                0,
                0,
                std::ptr::null(),
                0,
                7,
                &desc,
                &mut swap_raw,
                &mut dev_raw,
                &mut fl,
                &mut ctx_raw,
            )
        };
        if hr >= 0 && swap_raw != 0 {
            break;
        }
        log!(
            "video: no throwaway {} swap chain ({hr:#x})",
            if driver == 5 { "WARP" } else { "hardware" }
        );
    }
    if hr < 0 {
        log!("video: no throwaway swap chain; DXGI not hooked");
        return false;
    }
    // SAFETY: `D3D11CreateDeviceAndSwapChain` succeeded and transferred one COM reference each.
    let Some(swap) = (unsafe { ComPtr::<IDXGISwapChain>::from_raw(swap_raw) }) else {
        log!("video: no throwaway swap chain; DXGI not hooked");
        return false;
    };
    // SAFETY: `dev_raw` and `ctx_raw` hold owned COM refs returned by `D3D11CreateDeviceAndSwapChain`.
    let dev = unsafe { ComPtr::<ID3D11Device>::from_raw(dev_raw) };
    // SAFETY: `ctx_raw` holds an owned COM ref returned by `D3D11CreateDeviceAndSwapChain`.
    let ctx = unsafe { ComPtr::<ID3D11DeviceContext>::from_raw(ctx_raw) };
    // SAFETY: `swap.as_raw()` is a live `IDXGISwapChain` pointer.
    let unwrapped_swap = unsafe { com::unwrap_reshade::<IDXGISwapChain>(swap.as_raw()) };
    let target_swap = unwrapped_swap.as_ref().unwrap_or(&swap);
    let target_swap_raw = target_swap.as_raw();
    let present = target_swap.present_slot();
    let resize = target_swap.resize_buffers_slot();
    let swap1 = target_swap.query::<IDXGISwapChain1>();
    let present1 = swap1.as_ref().map(DxgiSwapChain1Ext::present1_slot);
    let swap3 = target_swap.query::<IDXGISwapChain3>();
    let resize1 = swap3.as_ref().map(DxgiSwapChain3Ext::resize_buffers1_slot);
    let set_color_space = swap3.as_ref().map(DxgiSwapChain3Ext::set_color_space1_slot);
    let fullscreen = super::fullscreen::install_dxgi(target_swap_raw);
    drop(swap3);
    drop(swap1);
    drop(unwrapped_swap);
    drop(swap);
    drop(ctx);
    drop(dev);
    drop(win);
    d3d12::install();
    super::vram::install_dxgi();
    crate::sys::detour::batch(|| {
        arm(&HOOKS.present, present, present_hook as Present, "Present");
        arm(
            &HOOKS.resize,
            resize,
            resize_hook as Resize,
            "ResizeBuffers",
        );
        if let Some(a) = present1 {
            arm(&HOOKS.present1, a, present1_hook as Present1, "Present1");
        }
        if let Some(a) = resize1 {
            arm(&HOOKS.resize1, a, resize1_hook as Resize1, "ResizeBuffers1");
        }
        if let Some(a) = set_color_space {
            arm(
                &HOOKS.set_color_space,
                a,
                set_color_space_hook as SetColorSpace,
                "SetColorSpace1",
            );
        }
    });
    let any_enabled = HOOKS.present.get().is_some_and(|h| h.is_enabled())
        || HOOKS.resize.get().is_some_and(|h| h.is_enabled())
        || HOOKS.present1.get().is_some_and(|h| h.is_enabled())
        || HOOKS.resize1.get().is_some_and(|h| h.is_enabled())
        || HOOKS.set_color_space.get().is_some_and(|h| h.is_enabled());
    STATE.early_done.store(true, Ordering::Release);
    log!("video: {fullscreen} DXGI fullscreen calls hooked (a copy in a pane stays windowed)");
    any_enabled
}

fn arm<T>(slot: &'static DetourSlot<T>, addr: usize, detour: T, label: &str)
where
    T: retour::Function + Copy + Send + Sync + 'static,
{
    // SAFETY: Caller passes a vtable slot address resolved from a live DXGI COM object matching `T`.
    let _ = unsafe { slot.try_arm_at_batched(addr, detour, "video", label, true) };
}

/// Handles outbound capture, viewport reporting, and inbound overlay blitting for `swap`.
fn on_present(swap: usize, lower: bool, cached_desc: Option<SwapChainDesc>) {
    let f = frame();
    let cap = capture::enabled();
    let dirty = STATE.viewport_dirty.swap(false, Ordering::AcqRel);
    let pending = super::fullscreen::has_pending_resize();
    let refresh_higher = !lower && super::higher_layer_needs_refresh();
    if f.is_none() && !cap && !dirty && !pending && !refresh_higher {
        return;
    }

    // SAFETY: `swap` is a live `IDXGISwapChain` pointer for the duration of `Present`.
    let Some(swap_ref) = (unsafe { ComRef::<IDXGISwapChain>::from_raw(swap) }) else {
        return;
    };
    let desc = match cached_desc {
        Some(d) => d,
        None => match swap_ref.desc() {
            Ok(d) => d,
            Err(_) => return,
        },
    };
    if desc.width > 0 && desc.height > 0 {
        super::fullscreen::note_backbuffer_size(swap, desc.width, desc.height);
        if pending {
            super::fullscreen::note_swapchain_present(swap, desc.width, desc.height, desc.window);
        }
    }

    // Drawn with Vulkan underneath: the Vulkan hooks draw into and copy these frames, and
    // what this side made for the swap chain goes (or the session would get two sets).
    if lower {
        let removed =
            lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states").remove(swap);
        if let Some(removed) = removed {
            let generations = collect_generations(std::slice::from_ref(&removed));
            capture::clear_surface_for(&generations);
            drop(removed);
            log!(
                "video: this swap chain's frames go through Vulkan underneath (a translation layer): drawn into and copied there; this side's drawing and copying let go"
            );
        }
    }
    let (f, cap) = if lower { (None, false) } else { (f, cap) };
    if f.is_none() && !cap {
        let cached_kind = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states")
            .peek_mut(swap)
            .map(|s| s.kind);
        let api = match cached_kind {
            Some(Kind::D3d11(_)) => "d3d11",
            Some(Kind::D3d12(_)) => "d3d12",
            Some(Kind::Other) => "dxgi",
            None if swap_ref.device_d3d11().is_some() => "d3d11",
            None if swap_ref.device_d3d12().is_some() => "d3d12",
            None => "dxgi",
        };
        if !lower && api != "dxgi" {
            super::note_higher_layer_present(desc.window, api);
        }
        super::report_viewport(desc.width, desc.height, desc.window, api);
        return;
    }

    // Drain any deferred swap-chain destructions before reading color space or locking `states`.
    drain_pending_evicts();

    // Read color space before acquiring `STATE.states` so `color_spaces` and `states`
    // are never nested at `LockLevel::Video`.
    let space = color_space(swap, desc.format);
    let hdr10 = space == peerparty_protocol::frame_ring::COLOR_SPACE_HDR10;
    // Fast path: when `swap` is tracked with a live `ID3DDestructionNotifier`, take its
    // resources under a single `STATE.states` lock and skip per-frame `GetDevice` QI.
    let mut need_d3d12_install = false;
    let mut register_notifier = None;
    let (fast_hit, cached_kind) = {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        match st.get_mut(swap) {
            Some(s) if s.notifier_registered => {
                if desc.window != 0 {
                    s.window = desc.window;
                }
                s.in_present = s.in_present.saturating_add(1);
                let kind = s.kind;
                let guard = PresentRestoreGuard::new(
                    &STATE,
                    swap,
                    s.epoch,
                    s.resize_gen,
                    s.drawer.take(),
                    std::mem::take(&mut s.capture11),
                    std::mem::take(&mut s.capture12),
                );
                (Some((kind, guard)), None)
            }
            Some(s) => (None, Some(s.kind)),
            None => (None, None),
        }
    };
    let (kind, mut restore) = match fast_hit {
        Some(hit) => hit,
        None => {
            // Query the device outside `STATE.states` so `GetDevice` and temporary COM
            // `Release` never run while holding `LockLevel::Video` (AB-BA deadlock avoidance).
            let held_device = query_device(&swap_ref, cached_kind);
            let mut evicted = Vec::new();
            let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
            let (s, unused_device) = state_for(
                &mut st,
                swap,
                held_device,
                desc.window,
                &mut evicted,
                &mut register_notifier,
            );
            s.in_present = s.in_present.saturating_add(1);
            let guard = PresentRestoreGuard::new(
                &STATE,
                swap,
                s.epoch,
                s.resize_gen,
                s.drawer.take(),
                std::mem::take(&mut s.capture11),
                std::mem::take(&mut s.capture12),
            );
            let kind = s.kind;
            drop(st);
            drop(unused_device);
            if !evicted.is_empty() {
                capture::clear_surface_for(&collect_generations(&evicted));
                drop(evicted);
            }
            (kind, guard)
        }
    };
    match kind {
        Kind::D3d11(dev) => {
            super::note_higher_layer_present(desc.window, "d3d11");
            super::report_viewport(desc.width, desc.height, desc.window, "d3d11");
            if let Some(tex) = swap_ref.get_buffer_d3d11(0) {
                if let Some(f) = f
                    && let Some(Drawer::D3d11(r)) =
                        drawer(kind, swap, &mut restore.drawer, &mut need_d3d12_install)
                {
                    r.hdr10 = hdr10;
                    if r.draw_tex(&tex, desc.format, desc.width, desc.height, &f) {
                        super::drew("Direct3D 11");
                    }
                }
                // After the overlay: the session shows the frame as the window would.
                if cap {
                    restore.cap11.capture_with_hint(
                        dev,
                        tex.as_raw(),
                        space,
                        Some((desc.width, desc.height, desc.format, desc.sample_count)),
                    );
                }
            }
        }
        Kind::D3d12(dev) => {
            super::note_higher_layer_present(desc.window, "d3d12");
            super::report_viewport(desc.width, desc.height, desc.window, "d3d12");
            let cap_d3d12 = if cap && capture::pixels() {
                crate::log_throttled!(1, |_| log!(
                    "video: this Direct3D 12 game's frames can't be read back as pixels; the session doesn't show them"
                ));
                false
            } else {
                cap
            };
            let swap3_index = if f.is_some() || cap_d3d12 {
                let swap3 = swap_ref.query::<d3d12::d3d12_com::IDXGISwapChain3>();
                if swap3.is_none() && cap_d3d12 {
                    crate::log_throttled!(1, |_| log!(
                        "video: this Direct3D 12 swap chain has no IDXGISwapChain3; its frames can't be copied"
                    ));
                }
                swap3.map(|s| {
                    use d3d12::d3d12_com::DxgiSwapChain3Ext as _;
                    let idx = s.current_back_buffer_index();
                    (s, idx)
                })
            } else {
                None
            };
            if let Some(f) = f
                && let Some((swap3, index)) = swap3_index.as_ref()
                && let Some(Drawer::D3d12(r)) =
                    drawer(kind, swap, &mut restore.drawer, &mut need_d3d12_install)
                && r.draw(swap3, *index, desc.width, desc.height, &f, hdr10)
            {
                super::drew("Direct3D 12");
            }
            if cap_d3d12 && let Some((swap3, index)) = swap3_index.as_ref() {
                match d3d12::swap_queue(swap).or_else(|| d3d12::queue_of(dev)) {
                    Some(queue) => restore
                        .cap12
                        .capture(dev, queue.raw(), swap3, *index, space),
                    None => {
                        need_d3d12_install = true;
                        crate::log_throttled!(1, |_| log!(
                            "video: waiting to see the Direct3D 12 game's command queue before copying its frames"
                        ));
                    }
                }
            }
        }
        Kind::Other => {
            super::report_viewport(desc.width, desc.height, desc.window, "dxgi");
        }
    }
    drop(restore);
    if let Some(epoch) = register_notifier
        && register_swap_destruction_notifier(&swap_ref, epoch)
    {
        let mut st = lock_ordered(&STATE.states, LockLevel::Video, "video.dxgi.states");
        if let Some(s) = st.peek_mut(swap)
            && s.epoch == epoch
        {
            s.notifier_registered = true;
        }
    }
    if need_d3d12_install {
        d3d12::install();
    }
}

/// Lets go of the back buffers before the game resizes them. The frames' copies hold
/// none between frames, so they stay: they're remade when the buffers' size, format or
/// colour space changes (a game may call this every frame without changing anything, and
/// a new set each time would leave the session's pane between sets).
fn before_resize(swap: usize, w: u32, h: u32) {
    crate::log_throttled!(3, |n| log!(
        "video: the game resizes its swap chain's buffers to {w}x{h} (0: its window's size) (call {n})"
    ));
    prepare_resize(&STATE, swap);
}

/// Records the outcome of a `ResizeBuffers` / `ResizeBuffers1` call only once DXGI accepts
/// it; an explicit size feeds `exclusive_fit` / `swapchain_fit`, while `(0, 0)` (window's
/// client size) cancels any pending non-pane `swapchain_fit` resize on `swap`.
fn after_resize(swap: usize, w: u32, h: u32, hr: i32) {
    if hr < 0 {
        return;
    }
    STATE.viewport_dirty.store(true, Ordering::Release);
    if w > 0 && h > 0 {
        super::fullscreen::note_backbuffer_size(swap, w, h);
        super::fullscreen::note_requested(swap, w, h, window_of(swap), "DXGI");
    } else {
        super::fullscreen::cancel_pending_resize(swap);
    }
}

/// The window `swap` presents to.
fn window_of(swap: usize) -> usize {
    // SAFETY: `swap` is a live `IDXGISwapChain` pointer during the active hook call.
    let Some(swap_ref) = (unsafe { ComRef::<IDXGISwapChain>::from_raw(swap) }) else {
        return 0;
    };
    swap_ref.desc().map_or(0, |d| d.window)
}

thread_local! {
    /// Inside one of our present hooks: a present that calls the other one internally
    /// draws once.
    static IN_PRESENT: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn presenting(swap: usize, flags: u32, real: impl FnOnce(bool) -> i32) -> i32 {
    // Nested DXGI present inside a Direct3D 9 present (e.g. D3D9On12 presenting its
    // internal swap chain): d3d9.rs already drew the overlay, captured, and paced.
    if super::d3d9::in_present() {
        return not_occluded(real(capture::wanted()));
    }
    let guard = super::FlagGuard::enter(&IN_PRESENT);
    let outer = guard.is_outer();
    let mut pace_active = false;
    let mut suppress_sync = false;
    let frame_link = if outer && flags & 1 == 0 {
        capture::FrameLink::current()
    } else {
        capture::FrameLink::default()
    };
    if outer && flags & 1 == 0 {
        let _link_guard = frame_link.enter();
        let mut cached_desc = None;
        let lower = super::lower_layer_presents(|| {
            // SAFETY: `swap` is a live `IDXGISwapChain` pointer during the active hook call.
            let desc = unsafe { ComRef::<IDXGISwapChain>::from_raw(swap) }
                .and_then(|swap_ref| swap_ref.desc().ok());
            match desc {
                Some(d) => {
                    let window = d.window;
                    cached_desc = Some(d);
                    window
                }
                None => 0,
            }
        });
        if !lower {
            super::presented();
            pace_active = frame_link.pacing_wanted();
            suppress_sync = pace_active;
        } else if frame_link.pace_active() {
            // Vulkan (`vulkan.rs`) calls `capture::pace()` itself; clear DXGI's sync
            // interval so DXVK/VKD3D doesn't double-VSync on an occluded XWayland window
            // while PeerParty's frame pacer is already capping this copy.
            suppress_sync = true;
        }

        let _ = std::panic::catch_unwind(|| on_present(swap, lower, cached_desc));
    }
    let hr = {
        let _real_guard = super::enter_real_present();
        real(suppress_sync)
    };
    drop(guard);
    if outer {
        if is_device_removed_hr(hr) {
            let _ = std::panic::catch_unwind(|| {
                let (evicted, dead_dev) = evict_swap_state(swap);
                if let Some(dev) = dead_dev {
                    d3d12::forget_device(dev);
                }
                if evicted {
                    log!(
                        "video: DXGI Present returned {hr:#x} (device removed/reset); evicted swap chain state"
                    );
                }
            });
        }
        if pace_active {
            capture::pace_with_link(&frame_link);
        }
    }
    not_occluded(hr)
}

/// DXGI_STATUS_OCCLUDED.
const OCCLUDED: i32 = 0x087A_0001;

/// A split-screen copy's window is behind the session's: its presents are answered as
/// shown, so a game that stops drawing while hidden keeps going.
fn not_occluded(hr: i32) -> i32 {
    if hr == OCCLUDED && crate::window::in_pane() {
        0
    } else {
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present_hook(swap: usize, sync: u32, flags: u32) -> i32 {
        presenting(swap, flags, |paced| {
            HOOKS.present.call_or(E_FAIL, |h| {
                // SAFETY: Forwards `IDXGISwapChain::Present` arguments verbatim to the original trampoline.
                unsafe { h.call(swap, if paced { 0 } else { sync }, flags) }
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn present1_hook(swap: usize, sync: u32, flags: u32, params: usize) -> i32 {
        presenting(swap, flags, |paced| {
            HOOKS.present1.call_or(E_FAIL, |h| {
                // SAFETY: Forwards `IDXGISwapChain1::Present1` arguments verbatim to the original trampoline.
                unsafe { h.call(swap, if paced { 0 } else { sync }, flags, params) }
            })
        })
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn resize_hook(swap: usize, n: u32, w: u32, h: u32, fmt: u32, flags: u32) -> i32 {
        let _ = std::panic::catch_unwind(|| before_resize(swap, w, h));
        let flags = super::fullscreen::keep_flags(flags, super::fullscreen::keep_windowed());
        let hr = HOOKS.resize.call_or(E_FAIL, |hook| {
            // SAFETY: Forwards `IDXGISwapChain::ResizeBuffers` arguments verbatim to the original trampoline.
            unsafe { hook.call(swap, n, w, h, fmt, flags) }
        });
        let _ = std::panic::catch_unwind(|| after_resize(swap, w, h, hr));
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn set_color_space_hook(swap: usize, space: u32) -> i32 {
        let hr = HOOKS.set_color_space.call_or(E_FAIL, |hook| {
            // SAFETY: Forwards `IDXGISwapChain3::SetColorSpace1` arguments verbatim to the original trampoline.
            unsafe { hook.call(swap, space) }
        });
        if hr >= 0 {
            let _ = std::panic::catch_unwind(|| {
                if color_space(swap, 0) != space {
                    log!("video: the game's frames are in colour space {space}");
                }
                note_color_space(swap, space);
            });
        }
        hr
    }
}

crate::sys::ffi::ffi_fn! {
    unsafe extern "system" fn resize1_hook(swap: usize, n: u32, w: u32, h: u32, fmt: u32, flags: u32, mask: *const u32, queues: *const usize) -> i32 {
        let _ = std::panic::catch_unwind(|| before_resize(swap, w, h));
        let flags = super::fullscreen::keep_flags(flags, super::fullscreen::keep_windowed());
        let hr = HOOKS.resize1.call_or(E_FAIL, |hook| {
            // SAFETY: Forwards `IDXGISwapChain3::ResizeBuffers1` arguments verbatim to the original trampoline.
            unsafe { hook.call(swap, n, w, h, fmt, flags, mask, queues) }
        });
        let _ = std::panic::catch_unwind(|| after_resize(swap, w, h, hr));
        // A Direct3D 12 swap chain may present on another queue from here on (the first
        // buffer's): the overlay and the copies follow it. `BufferCount == 0` preserves
        // the existing buffer count (>= 1), so `queues[0]` is still valid when non-null.
        if hr >= 0
            && !queues.is_null()
            && crate::sys::win::readable(queues as usize, std::mem::size_of::<usize>())
        {
            // SAFETY: `ResizeBuffers1` succeeded and `queues` is non-null and verified readable for one pointer.
            let q = unsafe { std::ptr::read_unaligned(queues) };
            if q != 0 {
                let _ = std::panic::catch_unwind(|| d3d12::note_swap(swap, q));
            }
        }
        hr
    }
}

#[cfg(test)]
#[path = "dxgi_tests.rs"]
mod tests;

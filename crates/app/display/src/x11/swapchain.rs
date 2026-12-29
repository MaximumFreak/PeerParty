//! Vulkan swapchain creation, teardown, present mode selection, and fractional VSync pacing.

use std::ffi::{CStr, c_char};
use std::time::Duration;

use peerparty_gfx::vkblit::{Blitter, FRAMES, Pfn, UNDEFINED, vkfn};

/// The swap chain and what goes with it.
pub struct Swap {
    pub swap: u64,
    pub images: Vec<u64>,
    /// Per image: last known Vulkan layout (`UNDEFINED` until first present, then `PRESENT_SRC`).
    pub image_layouts: Vec<u32>,
    /// Per image: the semaphore the present waits on.
    pub rendered: Vec<u64>,
    /// Per frame-in-flight slot: the semaphore signalled by `vkAcquireNextImageKHR`.
    pub acquired: [u64; FRAMES],
    pub format: u32,
    pub present_mode: u32,
    pub can_render_target: bool,
    pub size: (u32, u32),
}

pub struct SwapFns {
    pub caps: unsafe extern "system" fn(usize, u64, *mut [u32; 13]) -> i32,
    pub formats: unsafe extern "system" fn(usize, u64, *mut u32, *mut [u32; 2]) -> i32,
    pub present_modes: Option<unsafe extern "system" fn(usize, u64, *mut u32, *mut u32) -> i32>,
    pub create: unsafe extern "system" fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32,
    pub destroy: unsafe extern "system" fn(usize, u64, usize),
    pub images: unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32,
    pub acquire: unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32,
    pub present: unsafe extern "system" fn(usize, *const PresentInfo) -> i32,
    pub destroy_surface: unsafe extern "system" fn(usize, u64, usize),
}

impl SwapFns {
    pub fn load(b: &Blitter) -> Option<Self> {
        type Gdpa = unsafe extern "system" fn(usize, *const c_char) -> Pfn;
        let gdpa = vkfn!(b.vk.instance_fn(b.instance, c"vkGetDeviceProcAddr"), Gdpa)?;
        let d = |n: &CStr| {
            // SAFETY: `b.dev` is a valid Vulkan device handle and `n.as_ptr()` is NUL-terminated.
            unsafe { gdpa(b.dev, n.as_ptr()) }
        };
        let i = |n: &CStr| b.vk.instance_fn(b.instance, n);
        type Caps = unsafe extern "system" fn(usize, u64, *mut [u32; 13]) -> i32;
        type Formats = unsafe extern "system" fn(usize, u64, *mut u32, *mut [u32; 2]) -> i32;
        type PresentModes = unsafe extern "system" fn(usize, u64, *mut u32, *mut u32) -> i32;
        type DestroySurface = unsafe extern "system" fn(usize, u64, usize);
        type Create =
            unsafe extern "system" fn(usize, *const SwapchainInfo, usize, *mut u64) -> i32;
        type Destroy = unsafe extern "system" fn(usize, u64, usize);
        type Images = unsafe extern "system" fn(usize, u64, *mut u32, *mut u64) -> i32;
        type Acquire = unsafe extern "system" fn(usize, u64, u64, u64, u64, *mut u32) -> i32;
        type Present = unsafe extern "system" fn(usize, *const PresentInfo) -> i32;
        Some(Self {
            caps: vkfn!(i(c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR"), Caps)?,
            formats: vkfn!(i(c"vkGetPhysicalDeviceSurfaceFormatsKHR"), Formats)?,
            present_modes: vkfn!(
                i(c"vkGetPhysicalDeviceSurfacePresentModesKHR"),
                PresentModes
            ),
            destroy_surface: vkfn!(i(c"vkDestroySurfaceKHR"), DestroySurface)?,
            create: vkfn!(d(c"vkCreateSwapchainKHR"), Create)?,
            destroy: vkfn!(d(c"vkDestroySwapchainKHR"), Destroy)?,
            images: vkfn!(d(c"vkGetSwapchainImagesKHR"), Images)?,
            acquire: vkfn!(d(c"vkAcquireNextImageKHR"), Acquire)?,
            present: vkfn!(d(c"vkQueuePresentKHR"), Present)?,
        })
    }
}

#[repr(C)]
pub struct SwapchainInfo {
    s_type: u32,
    next: usize,
    flags: u32,
    surface: u64,
    min_images: u32,
    format: u32,
    color_space: u32,
    width: u32,
    height: u32,
    layers: u32,
    usage: u32,
    sharing: u32,
    family_count: u32,
    families: usize,
    transform: u32,
    alpha: u32,
    mode: u32,
    clipped: u32,
    old: u64,
}

#[repr(C)]
pub struct PresentInfo {
    pub s_type: u32,
    pub next: usize,
    pub wait_count: u32,
    pub waits: *const u64,
    pub swap_count: u32,
    pub swaps: *const u64,
    pub indices: *const u32,
    pub results: *mut i32,
}

pub const OUT_OF_DATE: i32 = -1_000_001_004;
pub const SUBOPTIMAL: i32 = 1_000_001_003;
pub(super) const VK_PRESENT_MODE_IMMEDIATE_KHR: u32 = 0;
pub const VK_PRESENT_MODE_MAILBOX_KHR: u32 = 1;
pub(super) const VK_PRESENT_MODE_FIFO_KHR: u32 = 2;

/// Human-readable Vulkan swapchain present mode name for diagnostic logs.
pub fn present_mode_name(mode: u32) -> &'static str {
    match mode {
        VK_PRESENT_MODE_IMMEDIATE_KHR => "IMMEDIATE",
        VK_PRESENT_MODE_MAILBOX_KHR => "MAILBOX",
        VK_PRESENT_MODE_FIFO_KHR => "FIFO",
        3 => "FIFO_RELAXED",
        _ => "OTHER",
    }
}

/// Chooses the Vulkan swapchain present mode for `sync_interval`:
/// - `0` prefers `IMMEDIATE` (unsynced / tearing) -> `MAILBOX` -> `FIFO`;
/// - `>= 1` with `prefer_mailbox_vsync` (native Wayland) always prefers `MAILBOX`
///   (tear-free VSync with zero stale-frame FIFO backlog and no KWin/Mesa `wl_surface.frame`
///   `vkQueuePresentKHR` deadlocks when focus or Unified Shell moves to another monitor) -> `FIFO`;
/// - X11 uses `FIFO` for `>= 1`.
pub(super) fn choose_present_mode_for(
    sync_interval: u8,
    supported: &[u32],
    prefer_mailbox_vsync: bool,
) -> u32 {
    if sync_interval == 0 {
        if supported.contains(&VK_PRESENT_MODE_IMMEDIATE_KHR) {
            return VK_PRESENT_MODE_IMMEDIATE_KHR;
        }
        if supported.contains(&VK_PRESENT_MODE_MAILBOX_KHR) {
            return VK_PRESENT_MODE_MAILBOX_KHR;
        }
    } else if prefer_mailbox_vsync && supported.contains(&VK_PRESENT_MODE_MAILBOX_KHR) {
        return VK_PRESENT_MODE_MAILBOX_KHR;
    }
    VK_PRESENT_MODE_FIFO_KHR
}

#[cfg(test)]
pub(super) fn choose_present_mode(sync_interval: u8, supported: &[u32]) -> u32 {
    choose_present_mode_for(sync_interval, supported, false)
}

/// Minimum spacing before submitting the next present when software VSync pacing is active:
/// - `sync_interval == 0` (unsynced): always `None`.
/// - `mailbox == false` (`FIFO`): `None` for `sync_interval == 1` (hardware `FIFO` already
///   paces 1x VSync), and `(n - 0.5) / hz` for fractional divisors (`2..=4`) so
///   `VK_PRESENT_MODE_FIFO_KHR` snaps cleanly onto the `n`-th vblank without slipping to `n + 1`.
/// - `mailbox == true` (native Wayland `MAILBOX`): targets `n / hz` directly for all
///   `sync_interval >= 1` (`1..=4`) since `MAILBOX` never blocks on `wl_surface.frame` and
///   latches the latest buffer at vblank.
pub fn vsync_divisor_interval_for(
    sync_interval: u8,
    refresh_hz: u32,
    mailbox: bool,
) -> Option<Duration> {
    if sync_interval == 0 || (!mailbox && sync_interval <= 1) {
        return None;
    }
    let hz = u64::from(refresh_hz.clamp(30, 480));
    let div = u64::from(sync_interval.min(4));
    let micros = if mailbox {
        (div * 1_000_000) / hz
    } else {
        let half_vblanks = div * 2 - 1;
        (half_vblanks * 1_000_000) / (2 * hz)
    };
    Some(Duration::from_micros(micros))
}

/// FIFO-mode fractional VSync divisor spacing (used by the X11 compositor path).
#[cfg(test)]
pub(super) fn vsync_divisor_interval(sync_interval: u8, refresh_hz: u32) -> Option<Duration> {
    vsync_divisor_interval_for(sync_interval, refresh_hz, false)
}

/// A swap chain for `surface` at `size` (the surface's own size where it says), after
/// `old` (whose objects go). Uses `FIFO` for VSync (X11/XWayland path).
pub(super) fn make_swap(
    b: &mut Blitter,
    f: &SwapFns,
    surface: u64,
    size: (u32, u32),
    sync_interval: u8,
    old: Option<Swap>,
) -> Option<Swap> {
    make_swap_for(b, f, surface, size, sync_interval, old, false)
}

/// Resolves the Vulkan swapchain extent from `VkSurfaceCapabilitiesKHR` without panicking
/// when a transitional or minimized surface reports `maxImageExtent == 0` or `min > max`.
fn resolve_swapchain_extent(caps: &[u32; 13], size: (u32, u32)) -> Option<(u32, u32)> {
    let &[_, _, cur_w, cur_h, min_w, min_h, max_w, max_h, ..] = caps;
    let extent = if cur_w != u32::MAX {
        (cur_w, cur_h)
    } else {
        if max_w == 0 || max_h == 0 || min_w > max_w || min_h > max_h {
            return None;
        }
        (size.0.clamp(min_w, max_w), size.1.clamp(min_h, max_h))
    };
    (extent.0 > 0 && extent.1 > 0).then_some(extent)
}

/// Swap chain constructor allowing native Wayland to prefer `MAILBOX` over `FIFO` for all
/// VSync intervals (`>= 1`) so saturated GPUs never accumulate a stale-frame FIFO backlog
/// or deadlock inside KWin/Mesa `wl_surface.frame` present waits.
pub fn make_swap_for(
    b: &mut Blitter,
    f: &SwapFns,
    surface: u64,
    size: (u32, u32),
    sync_interval: u8,
    mut old: Option<Swap>,
    prefer_mailbox_vsync: bool,
) -> Option<Swap> {
    let cleanup_old = |b: &mut Blitter, old: &mut Option<Swap>| {
        if let Some(o) = old.take() {
            drop_swap(b, f, o);
        }
    };
    let mut caps = [0u32; 13];
    // SAFETY: `b.phys` and `surface` are valid Vulkan handles; `caps` matches `VkSurfaceCapabilitiesKHR`.
    let caps_rc = unsafe { (f.caps)(b.phys, surface, &mut caps) };
    if caps_rc != 0 {
        cleanup_old(b, &mut old);
        return None;
    }
    let [
        cap_min_images,
        cap_max_images,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        _,
        cap_transform,
        cap_alpha,
        cap_usage,
    ] = caps;
    let can_render_target = (cap_usage & 0x10 != 0) && b.has_gpu_compositor();
    let can_transfer_dst = cap_usage & 0x2 != 0;
    if !can_render_target && !can_transfer_dst {
        eprintln!(
            "peerparty: session: the window's swap chain supports neither render target nor transfer"
        );
        cleanup_old(b, &mut old);
        return None;
    }
    let mut n = 0u32;
    // SAFETY: Passing null queries the surface format count into `n`.
    let formats_count_rc = unsafe { (f.formats)(b.phys, surface, &mut n, std::ptr::null_mut()) };
    if formats_count_rc < 0 || n == 0 {
        cleanup_old(b, &mut old);
        return None;
    }
    let mut formats = vec![[0u32; 2]; n as usize];
    // SAFETY: `formats` has capacity for `n` `VkSurfaceFormatKHR` entries.
    let formats_rc = unsafe { (f.formats)(b.phys, surface, &mut n, formats.as_mut_ptr()) };
    if formats_rc < 0 || n == 0 {
        cleanup_old(b, &mut old);
        return None;
    }
    formats.truncate(n as usize);
    // BGRA or RGBA, UNORM, sRGB-encoded.
    let Some([fmt_code, fmt_space]) = formats
        .iter()
        .find(|&&[code, space]| code == 44 && space == 0)
        .or_else(|| {
            formats
                .iter()
                .find(|&&[code, space]| code == 37 && space == 0)
        })
        .copied()
    else {
        cleanup_old(b, &mut old);
        return None;
    };
    let Some(extent) = resolve_swapchain_extent(&caps, size) else {
        cleanup_old(b, &mut old);
        return None;
    };
    let alpha = if cap_alpha & 1 != 0 {
        1
    } else {
        cap_alpha.isolate_lowest_one()
    };
    if alpha == 0 {
        cleanup_old(b, &mut old);
        return None;
    }
    let need_query = sync_interval == 0 || prefer_mailbox_vsync;
    let mode = if need_query && let Some(get_modes) = f.present_modes {
        let mut mc = 0u32;
        let mut modes = Vec::new();
        // SAFETY: Passing null queries the present-mode count into `mc`.
        let mc_rc = unsafe { get_modes(b.phys, surface, &mut mc, std::ptr::null_mut()) };
        if mc_rc >= 0 && mc > 0 {
            modes.resize(mc as usize, 0);
            // SAFETY: `modes` has length `mc` to receive `VkPresentModeKHR` values.
            let modes_rc = unsafe { get_modes(b.phys, surface, &mut mc, modes.as_mut_ptr()) };
            if modes_rc >= 0 {
                modes.truncate(mc as usize);
            } else {
                modes.clear();
            }
        }
        choose_present_mode_for(sync_interval, &modes, prefer_mailbox_vsync)
    } else {
        VK_PRESENT_MODE_FIFO_KHR
    };
    let mut min_images = if mode == VK_PRESENT_MODE_MAILBOX_KHR {
        cap_min_images.max(3)
    } else {
        cap_min_images.max(2)
    };
    if cap_max_images != 0 {
        min_images = min_images.min(cap_max_images);
    }
    let usage =
        (if can_render_target { 0x10 } else { 0 }) | (if can_transfer_dst { 0x2 } else { 0 });
    let old_swap = old.as_ref().map_or(0, |o| o.swap);
    let info = SwapchainInfo {
        s_type: 1000001000,
        next: 0,
        flags: 0,
        surface,
        min_images,
        format: fmt_code,
        color_space: fmt_space,
        width: extent.0,
        height: extent.1,
        layers: 1,
        usage,
        sharing: 0,
        family_count: 0,
        families: 0,
        transform: cap_transform,
        alpha,
        mode,
        clipped: 1,
        old: old_swap,
    };
    let mut swap = 0u64;
    // SAFETY: `b.dev`, `surface`, and `info` are valid Vulkan objects for swapchain creation.
    let made = unsafe { (f.create)(b.dev, &info, 0, &mut swap) } == 0 && swap != 0;
    cleanup_old(b, &mut old);
    if !made {
        return None;
    }
    let mut count = 0u32;
    // SAFETY: Passing null queries the swapchain image count into `count`.
    let count_rc = unsafe { (f.images)(b.dev, swap, &mut count, std::ptr::null_mut()) };
    if count_rc < 0 || count == 0 {
        // SAFETY: `swap` was just created on `b.dev` and has not been destroyed.
        unsafe { (f.destroy)(b.dev, swap, 0) };
        return None;
    }
    let mut images = vec![0u64; count as usize];
    // SAFETY: `images` has length `count` to receive the swapchain `VkImage` handles.
    let images_rc = unsafe { (f.images)(b.dev, swap, &mut count, images.as_mut_ptr()) };
    if images_rc < 0 || count == 0 {
        // SAFETY: `swap` was just created on `b.dev` and has not been destroyed.
        unsafe { (f.destroy)(b.dev, swap, 0) };
        return None;
    }
    images.truncate(count as usize);
    let sem = || -> Option<u64> {
        let mut s = 0u64;
        // SAFETY: `[9, 0, 0]` is a valid `VkSemaphoreCreateInfo` (`VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO`).
        let ok = unsafe { (b.fx.create_semaphore)(b.dev, &[9, 0, 0], 0, &mut s) } == 0 && s != 0;
        ok.then_some(s)
    };
    let mut rendered = Vec::with_capacity(images.len());
    for _ in 0..images.len() {
        let Some(s) = sem() else {
            // SAFETY: Every handle in `rendered` and `swap` belongs to `b.dev` and is destroyed once.
            unsafe {
                for r in rendered {
                    (b.fx.destroy_semaphore)(b.dev, r, 0);
                }
                (f.destroy)(b.dev, swap, 0);
            }
            return None;
        };
        rendered.push(s);
    }
    let mut acquired = [0u64; FRAMES];
    let mut built_acq = 0usize;
    while built_acq < FRAMES {
        let Some(s) = sem() else {
            // SAFETY: All created semaphores and `swap` belong to `b.dev` and are destroyed once.
            unsafe {
                for r in rendered
                    .into_iter()
                    .chain(acquired.iter().take(built_acq).copied())
                {
                    (b.fx.destroy_semaphore)(b.dev, r, 0);
                }
                (f.destroy)(b.dev, swap, 0);
            }
            return None;
        };
        if let Some(slot) = acquired.get_mut(built_acq) {
            *slot = s;
        }
        built_acq += 1;
    }
    let image_layouts = vec![UNDEFINED; images.len()];
    Some(Swap {
        swap,
        images,
        image_layouts,
        rendered,
        acquired,
        format: fmt_code,
        present_mode: mode,
        can_render_target,
        size: extent,
    })
}

pub fn drop_swap(b: &mut Blitter, f: &SwapFns, s: Swap) {
    // SAFETY: `b.dev` is a valid Vulkan device; wait for idle before destroying swapchain objects.
    unsafe { (b.fx.device_idle)(b.dev) };
    b.clear_targets();
    // SAFETY: Device is idle and `s` owns these semaphores and swapchain handle exclusively.
    unsafe {
        for sem in s.rendered.into_iter().chain(s.acquired) {
            (b.fx.destroy_semaphore)(b.dev, sem, 0);
        }
        (f.destroy)(b.dev, s.swap, 0);
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_swapchain_extent;

    #[test]
    fn resolve_swapchain_extent_uses_current_extent_when_defined() {
        let mut caps = [0u32; 13];
        caps[2] = 1920;
        caps[3] = 1080;
        assert_eq!(
            resolve_swapchain_extent(&caps, (640, 480)),
            Some((1920, 1080))
        );
        caps[2] = 0;
        assert_eq!(resolve_swapchain_extent(&caps, (640, 480)), None);
    }

    #[test]
    fn resolve_swapchain_extent_rejects_inverted_or_zero_bounds() {
        let mut caps = [0u32; 13];
        caps[2] = u32::MAX;
        caps[3] = u32::MAX;
        // Minimized surface reporting min > max (e.g. min=2, max=0) must return None, not panic.
        caps[4] = 2;
        caps[5] = 2;
        caps[6] = 0;
        caps[7] = 0;
        assert_eq!(resolve_swapchain_extent(&caps, (1280, 720)), None);

        // Inverted non-zero bounds also return None cleanly.
        caps[4] = 800;
        caps[5] = 600;
        caps[6] = 640;
        caps[7] = 480;
        assert_eq!(resolve_swapchain_extent(&caps, (700, 500)), None);

        // Valid range clamps requested size.
        caps[4] = 640;
        caps[5] = 480;
        caps[6] = 3840;
        caps[7] = 2160;
        assert_eq!(
            resolve_swapchain_extent(&caps, (320, 4000)),
            Some((640, 2160))
        );
    }
}

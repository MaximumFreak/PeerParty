//! Native Linux OpenGL (GLX and EGL) zero-copy DMA-BUF split-screen capture hooks
//! exported by `libpeerparty_vk_layer.so` when loaded via `LD_PRELOAD`.
//!
//! - For EGL contexts (`eglSwapBuffers`), exports DMA-BUF-backed `GL_RGBA8` slot textures
//!   directly via `EGL_MESA_image_dma_buf_export` and optional `EGL_ANDROID_native_fence_sync`
//!   sync fds (falling back to the linear Vulkan allocator if the host rejects a tiled
//!   modifier).
//! - For GLX contexts (`glXSwapBuffers`), allocates linear DMA-BUF + `OPAQUE_FD` slot images
//!   on a matched headless Vulkan device (`GL_DEVICE_UUID_EXT`), imports them into OpenGL via
//!   `GL_EXT_memory_object_fd` (`GL_LINEAR_TILING_EXT`), and exports explicit GPU-to-GPU
//!   `sync_fd` fences via a two-semaphore `GL_EXT_semaphore_fd` -> `VK_KHR_external_semaphore_fd`
//!   relay (`glSignalSemaphoreEXT` -> empty `vkQueueSubmit` -> `vkGetSemaphoreFdKHR(SYNC_FD)`),
//!   failing open to `glFenceSync` + `glFlush()` when unsupported.
//!
//! Both paths blit the default framebuffer with a GPU Y-flip into a free slot while saving
//! and restoring all touched OpenGL state, publish `DmabufMsg::Surface` / `DmabufMsg::Frame`
//! over `PEERPARTY_DMABUF_SOCK` (`DmabufClient`), and pace via `pace::FramePacer`.
//! When inactive, when the Vulkan capture layer is already active (e.g. Mesa Zink), or on
//! any error, every hook fails open as a transparent pass-through and never panics across FFI.

use peerparty_protocol::dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufPlane, MAX_DIMENSION, MAX_PLANES,
};
use peerparty_protocol::env;

/// DRM fourcc helper matching Linux `fourcc_code(a, b, c, d)`.
pub(crate) const fn fourcc(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) | ((b as u32) << 8) | ((c as u32) << 16) | ((d as u32) << 24)
}

pub(crate) const DRM_FORMAT_ABGR8888: u32 = fourcc(b'A', b'B', b'2', b'4');
pub(crate) const DRM_FORMAT_XBGR8888: u32 = fourcc(b'X', b'B', b'2', b'4');
pub(crate) const DRM_FORMAT_ARGB8888: u32 = fourcc(b'A', b'R', b'2', b'4');
pub(crate) const DRM_FORMAT_XRGB8888: u32 = fourcc(b'X', b'R', b'2', b'4');
pub(crate) const DRM_FORMAT_ABGR2101010: u32 = fourcc(b'A', b'B', b'3', b'0');
pub(crate) const DRM_FORMAT_ABGR16161616F: u32 = fourcc(b'A', b'B', b'4', b'H');

/// Returns `true` when OpenGL DMA-BUF capture should activate: `PEERPARTY_DMABUF_SOCK` is
/// non-empty and `PEERPARTY_GL_LAYER` is not explicitly set to `0`/`off`/`false`/`no`.
pub(crate) fn check_gl_enabled(gl_layer: Option<&str>, dmabuf_sock: Option<&str>) -> bool {
    let sock_ok = dmabuf_sock.is_some_and(|s| !s.trim().is_empty());
    let not_disabled = gl_layer.and_then(env::parse_bool) != Some(false);
    sock_ok && not_disabled
}

/// Returns `true` when OpenGL DMA-BUF capture is enabled by the process environment.
pub fn is_gl_layer_enabled() -> bool {
    let gl_layer = std::env::var(env::GL_LAYER).ok();
    let sock = std::env::var(env::DMABUF_SOCK).ok();
    check_gl_enabled(gl_layer.as_deref(), sock.as_deref())
}

/// How many consecutive hidden-window swaps may be skipped before letting one real
/// `glXSwapBuffers` / `eglSwapBuffers` through to keep X11 DRI3 / Wayland surface
/// resize and configure events flowing cleanly.
pub(crate) const KEEPALIVE_SWAP_INTERVAL: u32 = 60;

/// Returns `true` unless `PEERPARTY_GL_SKIP_SWAP` is explicitly disabled (`0`/`off`/`false`/`no`).
pub(crate) fn check_gl_skip_swap(val: Option<&str>) -> bool {
    val.and_then(env::parse_bool) != Some(false)
}

/// Pure decision helper: whether the real `glXSwapBuffers` / `eglSwapBuffers` call can be
/// skipped for this frame on Linux.
///
/// Requires DMA-BUF capture + IPC frame publish to have succeeded for this frame, no lower
/// Vulkan capture layer active (e.g. Zink), the host DMA-BUF surface and compositor to be
/// live, `FramePacer` actively pacing this frame (so skipping a VSync'd swap never lets
/// the game spin uncapped), matching dimensions since the last real swap (forcing a real
/// swap on the first frame and on resize so DRI3/Wayland reallocates the backbuffer), and
/// fewer than `KEEPALIVE_SWAP_INTERVAL - 1` consecutive skipped swaps.
#[allow(clippy::too_many_arguments)]
pub(crate) fn should_skip_real_swap(
    skip_enabled: bool,
    captured_this_frame: bool,
    vk_capture_active: bool,
    dmabuf_active: bool,
    compositor_live: bool,
    pace_active: bool,
    size: (u32, u32),
    last_real_swap_size: Option<(u32, u32)>,
    skipped_since_real: u32,
) -> bool {
    if !skip_enabled
        || !captured_this_frame
        || vk_capture_active
        || !dmabuf_active
        || !compositor_live
        || !pace_active
    {
        return false;
    }
    if size.0 == 0 || size.1 == 0 || last_real_swap_size != Some(size) {
        return false;
    }
    skipped_since_real.saturating_add(1) < KEEPALIVE_SWAP_INTERVAL
}

/// Tracks drawable/surface changes on a GL context entry. Returns `true` when the
/// drawable changed, invalidating cached default-framebuffer properties and forcing a
/// real swap on the new drawable's first frame.
pub(crate) fn on_drawable_change(
    last_drawable: &mut Option<usize>,
    drawable_key: usize,
    last_real_swap_size: &mut Option<(u32, u32)>,
    skipped_since_real: &mut u32,
    default_fb_props: Option<&mut Option<(bool, bool)>>,
) -> bool {
    if *last_drawable == Some(drawable_key) {
        return false;
    }
    *last_drawable = Some(drawable_key);
    *last_real_swap_size = None;
    *skipped_since_real = 0;
    if let Some(props) = default_fb_props {
        *props = None;
    }
    true
}

/// Maps a DRM fourcc returned by `eglExportDMABUFImageQueryMESA` to `(vk_format, dxgi_format)`
/// accepted by the Linux Vulkan compositor (`protocol::dmabuf`).
pub(crate) fn drm_fourcc_to_formats(code: u32) -> Option<(u32, u32)> {
    match code {
        // Little-endian A:B:G:R -> bytes [R, G, B, A] -> VK_FORMAT_R8G8B8A8_UNORM (37) / DXGI 28.
        DRM_FORMAT_ABGR8888 | DRM_FORMAT_XBGR8888 => Some((37, 28)),
        // Little-endian A:R:G:B -> bytes [B, G, R, A] -> VK_FORMAT_B8G8R8A8_UNORM (44) / DXGI 87.
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_XRGB8888 => Some((44, 87)),
        // Little-endian A2:B10:G10:R10 -> VK_FORMAT_A2B10G10R10_UNORM_PACK32 (64) / DXGI 24.
        DRM_FORMAT_ABGR2101010 => Some((64, 24)),
        // Half-float RGBA16F -> VK_FORMAT_R16G16B16A16_SFLOAT (97) / DXGI 10.
        DRM_FORMAT_ABGR16161616F => Some((97, 10)),
        _ => None,
    }
}

/// Computes upright `glBlitFramebuffer` coordinates `(x0, y0, x1, y1)` for a `width x height`
/// OpenGL backbuffer. The host compositor flips Y in its shader (`DmabufSurface::y_flip = true`),
/// allowing both MSAA resolves and non-MSAA copies to complete in a single upright blit pass.
pub(crate) fn upright_blit_rect(width: u32, height: u32) -> Option<(i32, i32, i32, i32)> {
    if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
        return None;
    }
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    Some((0, 0, w, h))
}

/// Number of frames between synchronous `glXQueryDrawable` size refreshes on the same
/// `(dpy, drawable)` pair (~0.5s at 60 FPS), avoiding per-frame X11 round-trips while
/// still picking up window resizes promptly.
pub(crate) const GLX_SIZE_REQUERY_INTERVAL: u32 = 30;

/// Per-thread cache for `query_glx_size` results to avoid per-frame synchronous X11
/// `glXQueryDrawable` round-trips during steady-state gameplay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GlxSizeCache {
    pub dpy: usize,
    pub drawable: usize,
    pub size: (u32, u32),
    pub frames_since_query: u32,
}

impl GlxSizeCache {
    /// Returns the cached `(width, height)` for `(dpy, drawable)` when fresh, or invokes
    /// `query` when the cache is empty, `(dpy, drawable)` changed, or the refresh interval
    /// has elapsed.
    pub(crate) fn lookup_or_query(
        cache: &mut Option<Self>,
        dpy: usize,
        drawable: usize,
        query: impl FnOnce() -> Option<(u32, u32)>,
    ) -> Option<(u32, u32)> {
        if let Some(entry) = cache.as_mut()
            && entry.dpy == dpy
            && entry.drawable == drawable
            && entry.frames_since_query + 1 < GLX_SIZE_REQUERY_INTERVAL
        {
            entry.frames_since_query += 1;
            return Some(entry.size);
        }
        let queried = query();
        *cache = queried.map(|size| Self {
            dpy,
            drawable,
            size,
            frames_since_query: 0,
        });
        queried
    }
}

/// Pre-validates plane count and DRM modifier returned by `eglExportDMABUFImageQueryMESA`
/// BEFORE invoking `eglExportDMABUFImageMESA` into fixed-size `[_; MAX_PLANES]` buffers.
pub(crate) fn validate_export_query(
    plane_count: i32,
    modifier: u64,
    host_supports_modifiers: bool,
) -> Option<usize> {
    let pc = usize::try_from(plane_count).ok()?;
    if pc == 0 || pc > MAX_PLANES {
        return None;
    }
    let is_linear = modifier == DRM_FORMAT_MOD_LINEAR || modifier == DRM_FORMAT_MOD_INVALID;
    if !is_linear && !host_supports_modifiers {
        return None;
    }
    if is_linear && pc != 1 {
        return None;
    }
    Some(pc)
}

/// Validates plane count, DRM modifier compatibility, offsets, and row strides exported by
/// `eglExportDMABUFImageMESA` into a `DmabufPlane` array.
pub(crate) fn validate_exported_planes(
    plane_count: i32,
    modifier: u64,
    offsets: &[i32],
    strides: &[i32],
    host_supports_modifiers: bool,
) -> Option<(usize, [DmabufPlane; MAX_PLANES])> {
    let pc = validate_export_query(plane_count, modifier, host_supports_modifiers)?;
    if offsets.len() < pc || strides.len() < pc {
        return None;
    }
    let mut planes = [DmabufPlane::default(); MAX_PLANES];
    for i in 0..pc {
        let offset = u32::try_from(offsets[i]).ok()?;
        let stride = u32::try_from(strides[i]).ok().filter(|&s| s > 0)?;
        planes[i] = DmabufPlane { offset, stride };
    }
    Some((pc, planes))
}

/// Whitespace-delimited exact extension token check for `EGL_EXTENSIONS` / `GL_EXTENSIONS`.
pub(crate) fn ext_string_has(exts: &str, needle: &str) -> bool {
    !needle.is_empty() && exts.split_ascii_whitespace().any(|tok| tok == needle)
}

/// Returns `true` when the OpenGL extension string advertises both `GL_EXT_semaphore`
/// and `GL_EXT_semaphore_fd` required for Vulkan-to-GL `OPAQUE_FD` semaphore interop.
pub(crate) fn has_gl_semaphore_fd_exts(exts: &str) -> bool {
    ext_string_has(exts, "GL_EXT_semaphore") && ext_string_has(exts, "GL_EXT_semaphore_fd")
}

/// Returns `true` when the matched Vulkan physical device advertises
/// `VK_KHR_external_semaphore_fd` and supports exporting both `OPAQUE_FD` (for
/// `glImportSemaphoreFdEXT`) and `SYNC_FD` (for compositor GPU-to-GPU waits).
pub(crate) fn vk_supports_sync_relay(
    has_ext_sem_fd: bool,
    opaque_fd_features: u32,
    sync_fd_features: u32,
) -> bool {
    let exportable = crate::vk::VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT;
    has_ext_sem_fd && (opaque_fd_features & exportable) != 0 && (sync_fd_features & exportable) != 0
}

/// Result of attempting to export an explicit GPU `sync_fd` for a captured GL frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncRelayOutcome {
    /// Exported a live `sync_fd >= 0` for the compositor to wait on and for non-blocking
    /// `poll(POLLIN, 0)` before reusing this slot.
    SyncFd(i32),
    /// `vkGetSemaphoreFdKHR(SYNC_FD)` succeeded and returned `-1`, meaning the GPU work is
    /// already signaled; no sync_fd is sent and the slot is immediately ready.
    AlreadySignaled,
    /// Relay unavailable or failed; fall back to `glFenceSync` + `glFlush()`.
    Fallback,
}

/// Classifies the `(vk_result, fd)` pair returned by `vkGetSemaphoreFdKHR(SYNC_FD)`.
pub(crate) fn classify_sync_fd_export(vk_result: i32, fd: i32) -> SyncRelayOutcome {
    if vk_result != crate::vk::VK_SUCCESS {
        return SyncRelayOutcome::Fallback;
    }
    if fd >= 0 {
        SyncRelayOutcome::SyncFd(fd)
    } else {
        SyncRelayOutcome::AlreadySignaled
    }
}

/// Picks the next ready slot starting from `seq % ready.len()`.
pub(crate) fn select_free_slot(seq: u32, ready: &[bool]) -> Option<usize> {
    if ready.is_empty() {
        return None;
    }
    let start = (seq as usize) % ready.len();
    (0..ready.len())
        .map(|off| (start + off) % ready.len())
        .find(|&idx| ready[idx])
}

#[cfg(target_os = "linux")]
pub(crate) mod imp {
    use std::cell::Cell;
    use std::collections::HashMap;
    use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
    use std::os::fd::RawFd;
    use std::ptr;

    use crate::ffi::ffi_fn;
    use std::sync::atomic::{AtomicPtr, AtomicU32, Ordering};
    use std::sync::{Arc, OnceLock};
    use std::time::Duration;

    use peerparty_protocol::dmabuf::{
        DRM_FORMAT_MOD_LINEAR, DmabufFrame, DmabufMsg, DmabufPlane, DmabufSurface, MAX_DIMENSION,
        MAX_PLANES,
    };
    use peerparty_protocol::env;
    use peerparty_protocol::frame_ring::{self, FLAG_COMPOSITOR_LIVE, SLOTS};

    use super::{
        GlxSizeCache, SyncRelayOutcome, check_gl_skip_swap, classify_sync_fd_export,
        drm_fourcc_to_formats, ext_string_has, has_gl_semaphore_fd_exts, is_gl_layer_enabled,
        on_drawable_change, select_free_slot, should_skip_real_swap, upright_blit_rect,
        validate_export_query, validate_exported_planes, vk_supports_sync_relay,
    };

    fn gl_layer_enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(is_gl_layer_enabled)
    }

    fn gl_skip_swap_enabled() -> bool {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        *ENABLED.get_or_init(|| {
            let val = std::env::var(env::GL_SKIP_SWAP).ok();
            check_gl_skip_swap(val.as_deref())
        })
    }
    use crate::capture::{close_fds, find_memory_type, poll_sync_fd_signaled};
    use crate::ipc::DmabufClient;
    use crate::pace::{FramePacer, PaceRing};
    use crate::vk;

    // --- OpenGL / EGL / GLX constants ----------------------------------------------------

    const GL_TEXTURE_2D: u32 = 0x0DE1;
    const GL_RGBA8: i32 = 0x8058;
    const GL_RGBA: u32 = 0x1908;
    const GL_UNSIGNED_BYTE: u32 = 0x1401;
    const GL_TEXTURE_MAG_FILTER: u32 = 0x2800;
    const GL_TEXTURE_MIN_FILTER: u32 = 0x2801;
    const GL_TEXTURE_WRAP_S: u32 = 0x2802;
    const GL_TEXTURE_WRAP_T: u32 = 0x2803;
    const GL_NEAREST: i32 = 0x2600;
    const GL_LINEAR: i32 = 0x2601;
    const GL_CLAMP_TO_EDGE: i32 = 0x812F;
    const GL_READ_FRAMEBUFFER: u32 = 0x8CA8;
    const GL_DRAW_FRAMEBUFFER: u32 = 0x8CA9;
    const GL_DRAW_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
    const GL_READ_FRAMEBUFFER_BINDING: u32 = 0x8CAA;
    const GL_TEXTURE_BINDING_2D: u32 = 0x8069;
    const GL_PIXEL_UNPACK_BUFFER: u32 = 0x88EC;
    const GL_PIXEL_UNPACK_BUFFER_BINDING: u32 = 0x88EF;
    const GL_READ_BUFFER: u32 = 0x0C02;
    const GL_DOUBLEBUFFER: u32 = 0x0C32;
    const GL_FRONT_LEFT: u32 = 0x0400;
    const GL_BACK_LEFT: u32 = 0x0402;
    const GL_FRONT: u32 = 0x0404;
    const GL_BACK: u32 = 0x0405;
    const GL_COLOR_ATTACHMENT0: u32 = 0x8CE0;
    const GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING: u32 = 0x8210;
    const GL_FRAMEBUFFER_COMPLETE: u32 = 0x8CD5;
    const GL_COLOR_BUFFER_BIT: u32 = 0x4000;
    const GL_SCISSOR_TEST: u32 = 0x0C11;
    const GL_FRAMEBUFFER_SRGB: u32 = 0x8DB9;
    const GL_VIEWPORT: u32 = 0x0BA2;
    const GL_VERSION: u32 = 0x1F02;
    const GL_EXTENSIONS: u32 = 0x1F03;
    const GL_NUM_EXTENSIONS: u32 = 0x821D;
    const GL_SYNC_GPU_COMMANDS_COMPLETE: u32 = 0x9117;
    const GL_ALREADY_SIGNALED: u32 = 0x911A;
    const GL_CONDITION_SATISFIED: u32 = 0x911C;
    const GL_TEXTURE_TILING_EXT: u32 = 0x9580;
    const GL_DEDICATED_MEMORY_OBJECT_EXT: u32 = 0x9581;
    const GL_LINEAR_TILING_EXT: i32 = 0x9585;
    const GL_HANDLE_TYPE_OPAQUE_FD_EXT: u32 = 0x9586;
    const GL_LAYOUT_GENERAL_EXT: u32 = 0x958D;
    const GL_NUM_DEVICE_UUIDS_EXT: u32 = 0x9596;
    const GL_DEVICE_UUID_EXT: u32 = 0x9597;

    const EGL_TRUE: u32 = 1;
    const EGL_NONE: i32 = 0x3038;
    const EGL_EXTENSIONS: i32 = 0x3055;
    const EGL_HEIGHT: i32 = 0x3056;
    const EGL_WIDTH: i32 = 0x3057;
    const EGL_GL_TEXTURE_2D_KHR: u32 = 0x30B1;
    const EGL_IMAGE_PRESERVED_KHR: i32 = 0x30D2;
    const EGL_SYNC_NATIVE_FENCE_ANDROID: u32 = 0x3144;
    const EGL_NO_NATIVE_FENCE_FD_ANDROID: c_int = -1;

    const GLX_WIDTH: i32 = 0x801D;
    const GLX_HEIGHT: i32 = 0x801E;

    // --- Function pointer types ----------------------------------------------------------

    type PfnGlxSwapBuffers = unsafe extern "C" fn(*mut c_void, usize);
    type PfnGlxGetProcAddress = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type PfnGlxGetCurrentContext = unsafe extern "C" fn() -> *mut c_void;
    type PfnGlxQueryDrawable = unsafe extern "C" fn(*mut c_void, usize, c_int, *mut c_uint);
    type PfnXGetGeometry = unsafe extern "C" fn(
        *mut c_void,
        usize,
        *mut usize,
        *mut c_int,
        *mut c_int,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
    ) -> c_int;

    type PfnEglSwapBuffers = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
    type PfnEglGetProcAddress = unsafe extern "C" fn(*const c_char) -> *mut c_void;
    type PfnEglGetCurrentContext = unsafe extern "C" fn() -> *mut c_void;
    type PfnEglQuerySurface =
        unsafe extern "C" fn(*mut c_void, *mut c_void, c_int, *mut c_int) -> u32;
    type PfnEglQueryString = unsafe extern "C" fn(*mut c_void, c_int) -> *const c_char;
    type PfnEglCreateImageKHR = unsafe extern "C" fn(
        *mut c_void,
        *mut c_void,
        u32,
        *mut c_void,
        *const c_int,
    ) -> *mut c_void;
    type PfnEglDestroyImageKHR = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
    type PfnEglExportDMABUFImageQueryMESA =
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_int, *mut c_int, *mut u64) -> u32;
    type PfnEglExportDMABUFImageMESA =
        unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_int, *mut c_int, *mut c_int) -> u32;
    type PfnEglCreateSyncKHR = unsafe extern "C" fn(*mut c_void, u32, *const c_int) -> *mut c_void;
    type PfnEglDestroySyncKHR = unsafe extern "C" fn(*mut c_void, *mut c_void) -> u32;
    type PfnEglDupNativeFenceFDANDROID = unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int;

    type PfnGlGenTextures = unsafe extern "C" fn(i32, *mut u32);
    type PfnGlDeleteTextures = unsafe extern "C" fn(i32, *const u32);
    type PfnGlBindTexture = unsafe extern "C" fn(u32, u32);
    type PfnGlBindBuffer = unsafe extern "C" fn(u32, u32);
    type PfnGlTexParameteri = unsafe extern "C" fn(u32, u32, i32);
    type PfnGlTexImage2D =
        unsafe extern "C" fn(u32, i32, i32, i32, i32, i32, u32, u32, *const c_void);
    type PfnGlGenFramebuffers = unsafe extern "C" fn(i32, *mut u32);
    type PfnGlDeleteFramebuffers = unsafe extern "C" fn(i32, *const u32);
    type PfnGlBindFramebuffer = unsafe extern "C" fn(u32, u32);
    type PfnGlFramebufferTexture2D = unsafe extern "C" fn(u32, u32, u32, u32, i32);
    type PfnGlCheckFramebufferStatus = unsafe extern "C" fn(u32) -> u32;
    type PfnGlBlitFramebuffer =
        unsafe extern "C" fn(i32, i32, i32, i32, i32, i32, i32, i32, u32, u32);
    type PfnGlReadBuffer = unsafe extern "C" fn(u32);
    type PfnGlGetIntegerv = unsafe extern "C" fn(u32, *mut i32);
    type PfnGlGetFramebufferAttachmentParameteriv = unsafe extern "C" fn(u32, u32, u32, *mut i32);
    type PfnGlIsEnabled = unsafe extern "C" fn(u32) -> u8;
    type PfnGlEnable = unsafe extern "C" fn(u32);
    type PfnGlDisable = unsafe extern "C" fn(u32);
    type PfnGlFlush = unsafe extern "C" fn();
    type PfnGlGetError = unsafe extern "C" fn() -> u32;
    type PfnGlGetString = unsafe extern "C" fn(u32) -> *const c_char;
    type PfnGlGetStringi = unsafe extern "C" fn(u32, u32) -> *const c_char;
    type PfnGlFenceSync = unsafe extern "C" fn(u32, u32) -> *mut c_void;
    type PfnGlClientWaitSync = unsafe extern "C" fn(*mut c_void, u32, u64) -> u32;
    type PfnGlDeleteSync = unsafe extern "C" fn(*mut c_void);
    type PfnGlGetUnsignedByteiVExt = unsafe extern "C" fn(u32, u32, *mut u8);
    type PfnGlCreateMemoryObjectsExt = unsafe extern "C" fn(i32, *mut u32);
    type PfnGlDeleteMemoryObjectsExt = unsafe extern "C" fn(i32, *const u32);
    type PfnGlMemoryObjectParameterivExt = unsafe extern "C" fn(u32, u32, *const i32);
    type PfnGlImportMemoryFdExt = unsafe extern "C" fn(u32, u64, u32, c_int);
    type PfnGlTexStorageMem2DExt = unsafe extern "C" fn(u32, i32, u32, i32, i32, u32, u64);
    type PfnGlGenSemaphoresExt = unsafe extern "C" fn(i32, *mut u32);
    type PfnGlDeleteSemaphoresExt = unsafe extern "C" fn(i32, *const u32);
    type PfnGlImportSemaphoreFdExt = unsafe extern "C" fn(u32, u32, c_int);
    type PfnGlSignalSemaphoreExt =
        unsafe extern "C" fn(u32, u32, *const u32, u32, *const u32, *const u32);

    // --- Dynamic symbol resolution -------------------------------------------------------

    unsafe fn dlsym_next_or_lib(
        name: &CStr,
        self_addr: *const (),
        fallback_libs: &[&CStr],
    ) -> *mut c_void {
        let p = unsafe { libc::dlsym(libc::RTLD_NEXT, name.as_ptr()) };
        if !p.is_null() && p != self_addr as *mut c_void {
            return p;
        }
        for lib in fallback_libs {
            let h = unsafe { libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD) };
            if !h.is_null() {
                let s = unsafe { libc::dlsym(h, name.as_ptr()) };
                unsafe { libc::dlclose(h) };
                if !s.is_null() && s != self_addr as *mut c_void {
                    return s;
                }
            }
        }
        ptr::null_mut()
    }

    /// Resolves and caches a non-null symbol pointer without permanently caching `None`,
    /// so a library `dlopen`'d later in the process (e.g. `libEGL.so.1` after GLX init)
    /// is still discovered on subsequent calls.
    unsafe fn resolve_cached_next(
        slot: &AtomicPtr<c_void>,
        name: &CStr,
        self_addr: *const (),
        fallback_libs: &[&CStr],
    ) -> *mut c_void {
        let cached = slot.load(Ordering::Acquire);
        if !cached.is_null() {
            return cached;
        }
        let p = unsafe { dlsym_next_or_lib(name, self_addr, fallback_libs) };
        if !p.is_null() {
            slot.store(p, Ordering::Release);
        }
        p
    }

    fn next_glx_swap() -> Option<PfnGlxSwapBuffers> {
        static FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        let p = unsafe {
            resolve_cached_next(
                &FN,
                c"glXSwapBuffers",
                glXSwapBuffers as *const (),
                &[c"libGLX.so.0", c"libGL.so.1"],
            )
        };
        (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, PfnGlxSwapBuffers>(p) })
    }

    fn next_glx_get_proc() -> Option<PfnGlxGetProcAddress> {
        static FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        let p = unsafe {
            resolve_cached_next(
                &FN,
                c"glXGetProcAddress",
                glXGetProcAddress as *const (),
                &[c"libGLX.so.0", c"libGL.so.1"],
            )
        };
        (!p.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut c_void, PfnGlxGetProcAddress>(p) })
    }

    fn next_glx_get_proc_arb() -> Option<PfnGlxGetProcAddress> {
        static FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        let p = unsafe {
            resolve_cached_next(
                &FN,
                c"glXGetProcAddressARB",
                glXGetProcAddressARB as *const (),
                &[c"libGLX.so.0", c"libGL.so.1"],
            )
        };
        (!p.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut c_void, PfnGlxGetProcAddress>(p) })
    }

    fn next_egl_swap() -> Option<PfnEglSwapBuffers> {
        static FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        let p = unsafe {
            resolve_cached_next(
                &FN,
                c"eglSwapBuffers",
                eglSwapBuffers as *const (),
                &[c"libEGL.so.1"],
            )
        };
        (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, PfnEglSwapBuffers>(p) })
    }

    fn next_egl_get_proc() -> Option<PfnEglGetProcAddress> {
        static FN: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
        let p = unsafe {
            resolve_cached_next(
                &FN,
                c"eglGetProcAddress",
                eglGetProcAddress as *const (),
                &[c"libEGL.so.1"],
            )
        };
        (!p.is_null())
            .then(|| unsafe { std::mem::transmute::<*mut c_void, PfnEglGetProcAddress>(p) })
    }

    fn resolve_gl_symbol(name: &CStr, prefer_egl: bool) -> *mut c_void {
        if prefer_egl && let Some(get) = next_egl_get_proc() {
            let p = unsafe { get(name.as_ptr()) };
            if !p.is_null() {
                return p;
            }
        }
        if let Some(get) = next_glx_get_proc().or_else(next_glx_get_proc_arb) {
            let p = unsafe { get(name.as_ptr()) };
            if !p.is_null() {
                return p;
            }
        }
        if !prefer_egl && let Some(get) = next_egl_get_proc() {
            let p = unsafe { get(name.as_ptr()) };
            if !p.is_null() {
                return p;
            }
        }
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr()) }
    }

    #[derive(Clone, Copy)]
    struct GlFuncs {
        gen_textures: PfnGlGenTextures,
        delete_textures: PfnGlDeleteTextures,
        bind_texture: PfnGlBindTexture,
        bind_buffer: Option<PfnGlBindBuffer>,
        tex_parameteri: PfnGlTexParameteri,
        tex_image_2d: PfnGlTexImage2D,
        gen_framebuffers: PfnGlGenFramebuffers,
        delete_framebuffers: PfnGlDeleteFramebuffers,
        bind_framebuffer: PfnGlBindFramebuffer,
        framebuffer_texture_2d: PfnGlFramebufferTexture2D,
        check_framebuffer_status: PfnGlCheckFramebufferStatus,
        blit_framebuffer: PfnGlBlitFramebuffer,
        read_buffer: PfnGlReadBuffer,
        get_integerv: PfnGlGetIntegerv,
        get_framebuffer_attachment_parameteriv: Option<PfnGlGetFramebufferAttachmentParameteriv>,
        is_enabled: PfnGlIsEnabled,
        enable: PfnGlEnable,
        disable: PfnGlDisable,
        flush: PfnGlFlush,
        get_error: PfnGlGetError,
        get_string: Option<PfnGlGetString>,
        get_stringi: Option<PfnGlGetStringi>,
        fence_sync: Option<PfnGlFenceSync>,
        client_wait_sync: Option<PfnGlClientWaitSync>,
        delete_sync: Option<PfnGlDeleteSync>,
        get_unsigned_bytei_v_ext: Option<PfnGlGetUnsignedByteiVExt>,
        create_memory_objects_ext: Option<PfnGlCreateMemoryObjectsExt>,
        delete_memory_objects_ext: Option<PfnGlDeleteMemoryObjectsExt>,
        memory_object_parameteriv_ext: Option<PfnGlMemoryObjectParameterivExt>,
        import_memory_fd_ext: Option<PfnGlImportMemoryFdExt>,
        tex_storage_mem_2d_ext: Option<PfnGlTexStorageMem2DExt>,
        gen_semaphores_ext: Option<PfnGlGenSemaphoresExt>,
        delete_semaphores_ext: Option<PfnGlDeleteSemaphoresExt>,
        import_semaphore_fd_ext: Option<PfnGlImportSemaphoreFdExt>,
        signal_semaphore_ext: Option<PfnGlSignalSemaphoreExt>,
        is_gles: bool,
        has_framebuffer_srgb: bool,
    }

    impl GlFuncs {
        unsafe fn load(prefer_egl: bool) -> Option<Self> {
            macro_rules! req {
                ($name:literal, $ty:ty) => {{
                    let p = resolve_gl_symbol($name, prefer_egl);
                    if p.is_null() {
                        return None;
                    }
                    unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
                }};
            }
            macro_rules! opt {
                ($name:literal, $ty:ty) => {{
                    let p = resolve_gl_symbol($name, prefer_egl);
                    (!p.is_null()).then(|| unsafe { std::mem::transmute::<*mut c_void, $ty>(p) })
                }};
            }
            let get_string = opt!(c"glGetString", PfnGlGetString);
            let get_stringi = opt!(c"glGetStringi", PfnGlGetStringi);
            let get_integerv = req!(c"glGetIntegerv", PfnGlGetIntegerv);
            let is_gles = get_string
                .and_then(|f| {
                    let p = unsafe { f(GL_VERSION) };
                    (!p.is_null())
                        .then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
                })
                .is_some_and(|v| v.contains("OpenGL ES"));

            let mut funcs = Self {
                gen_textures: req!(c"glGenTextures", PfnGlGenTextures),
                delete_textures: req!(c"glDeleteTextures", PfnGlDeleteTextures),
                bind_texture: req!(c"glBindTexture", PfnGlBindTexture),
                bind_buffer: opt!(c"glBindBuffer", PfnGlBindBuffer),
                tex_parameteri: req!(c"glTexParameteri", PfnGlTexParameteri),
                tex_image_2d: req!(c"glTexImage2D", PfnGlTexImage2D),
                gen_framebuffers: req!(c"glGenFramebuffers", PfnGlGenFramebuffers),
                delete_framebuffers: req!(c"glDeleteFramebuffers", PfnGlDeleteFramebuffers),
                bind_framebuffer: req!(c"glBindFramebuffer", PfnGlBindFramebuffer),
                framebuffer_texture_2d: req!(c"glFramebufferTexture2D", PfnGlFramebufferTexture2D),
                check_framebuffer_status: req!(
                    c"glCheckFramebufferStatus",
                    PfnGlCheckFramebufferStatus
                ),
                blit_framebuffer: req!(c"glBlitFramebuffer", PfnGlBlitFramebuffer),
                read_buffer: req!(c"glReadBuffer", PfnGlReadBuffer),
                get_integerv,
                get_framebuffer_attachment_parameteriv: opt!(
                    c"glGetFramebufferAttachmentParameteriv",
                    PfnGlGetFramebufferAttachmentParameteriv
                ),
                is_enabled: req!(c"glIsEnabled", PfnGlIsEnabled),
                enable: req!(c"glEnable", PfnGlEnable),
                disable: req!(c"glDisable", PfnGlDisable),
                flush: req!(c"glFlush", PfnGlFlush),
                get_error: req!(c"glGetError", PfnGlGetError),
                get_string,
                get_stringi,
                fence_sync: opt!(c"glFenceSync", PfnGlFenceSync),
                client_wait_sync: opt!(c"glClientWaitSync", PfnGlClientWaitSync),
                delete_sync: opt!(c"glDeleteSync", PfnGlDeleteSync),
                get_unsigned_bytei_v_ext: opt!(
                    c"glGetUnsignedBytei_vEXT",
                    PfnGlGetUnsignedByteiVExt
                ),
                create_memory_objects_ext: opt!(
                    c"glCreateMemoryObjectsEXT",
                    PfnGlCreateMemoryObjectsExt
                ),
                delete_memory_objects_ext: opt!(
                    c"glDeleteMemoryObjectsEXT",
                    PfnGlDeleteMemoryObjectsExt
                ),
                memory_object_parameteriv_ext: opt!(
                    c"glMemoryObjectParameterivEXT",
                    PfnGlMemoryObjectParameterivExt
                ),
                import_memory_fd_ext: opt!(c"glImportMemoryFdEXT", PfnGlImportMemoryFdExt),
                tex_storage_mem_2d_ext: opt!(c"glTexStorageMem2DEXT", PfnGlTexStorageMem2DExt),
                gen_semaphores_ext: opt!(c"glGenSemaphoresEXT", PfnGlGenSemaphoresExt),
                delete_semaphores_ext: opt!(c"glDeleteSemaphoresEXT", PfnGlDeleteSemaphoresExt),
                import_semaphore_fd_ext: opt!(c"glImportSemaphoreFdEXT", PfnGlImportSemaphoreFdExt),
                signal_semaphore_ext: opt!(c"glSignalSemaphoreEXT", PfnGlSignalSemaphoreExt),
                is_gles,
                has_framebuffer_srgb: false,
            };
            funcs.has_framebuffer_srgb =
                !is_gles || unsafe { funcs.has_extension("GL_EXT_sRGB_write_control") };
            Some(funcs)
        }

        unsafe fn has_extension(&self, needle: &str) -> bool {
            if let Some(get_stringi) = self.get_stringi {
                let mut count = 0i32;
                unsafe { (self.get_integerv)(GL_NUM_EXTENSIONS, &mut count) };
                if count > 0 {
                    for i in 0..count as u32 {
                        let p = unsafe { get_stringi(GL_EXTENSIONS, i) };
                        if !p.is_null()
                            && unsafe { CStr::from_ptr(p) }.to_str().ok() == Some(needle)
                        {
                            return true;
                        }
                    }
                    return false;
                }
            }
            if let Some(get_string) = self.get_string {
                let p = unsafe { get_string(GL_EXTENSIONS) };
                if !p.is_null()
                    && let Ok(s) = unsafe { CStr::from_ptr(p) }.to_str()
                {
                    return ext_string_has(s, needle);
                }
            }
            false
        }

        unsafe fn supports_semaphore_fd(&self) -> bool {
            if self.gen_semaphores_ext.is_none()
                || self.delete_semaphores_ext.is_none()
                || self.import_semaphore_fd_ext.is_none()
                || self.signal_semaphore_ext.is_none()
            {
                return false;
            }
            if let Some(get_stringi) = self.get_stringi {
                let mut count = 0i32;
                unsafe { (self.get_integerv)(GL_NUM_EXTENSIONS, &mut count) };
                if count > 0 {
                    let mut has_sem = false;
                    let mut has_sem_fd = false;
                    for i in 0..count as u32 {
                        let p = unsafe { get_stringi(GL_EXTENSIONS, i) };
                        if !p.is_null() {
                            match unsafe { CStr::from_ptr(p) }.to_str().ok() {
                                Some("GL_EXT_semaphore") => has_sem = true,
                                Some("GL_EXT_semaphore_fd") => has_sem_fd = true,
                                _ => {}
                            }
                            if has_sem && has_sem_fd {
                                return true;
                            }
                        }
                    }
                    return false;
                }
            }
            if let Some(get_string) = self.get_string {
                let p = unsafe { get_string(GL_EXTENSIONS) };
                if !p.is_null()
                    && let Ok(s) = unsafe { CStr::from_ptr(p) }.to_str()
                {
                    return has_gl_semaphore_fd_exts(s);
                }
            }
            false
        }
    }

    #[derive(Clone, Copy)]
    struct EglFuncs {
        get_current_context: PfnEglGetCurrentContext,
        query_surface: PfnEglQuerySurface,
        query_string: PfnEglQueryString,
        create_image: Option<PfnEglCreateImageKHR>,
        destroy_image: Option<PfnEglDestroyImageKHR>,
        export_query: Option<PfnEglExportDMABUFImageQueryMESA>,
        export_image: Option<PfnEglExportDMABUFImageMESA>,
        create_sync: Option<PfnEglCreateSyncKHR>,
        destroy_sync: Option<PfnEglDestroySyncKHR>,
        dup_native_fence_fd: Option<PfnEglDupNativeFenceFDANDROID>,
    }

    fn egl_funcs() -> Option<&'static EglFuncs> {
        static FN: OnceLock<Option<EglFuncs>> = OnceLock::new();
        FN.get_or_init(|| unsafe {
            let load_sym = |name: &CStr| -> *mut c_void {
                let p = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
                if !p.is_null() {
                    return p;
                }
                let h = libc::dlopen(c"libEGL.so.1".as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
                if h.is_null() {
                    return ptr::null_mut();
                }
                let s = libc::dlsym(h, name.as_ptr());
                libc::dlclose(h);
                s
            };
            let get_proc = next_egl_get_proc()?;
            let load_ext = |name: &CStr| -> *mut c_void { get_proc(name.as_ptr()) };
            macro_rules! req_core {
                ($name:literal, $ty:ty) => {{
                    let p = load_sym($name);
                    if p.is_null() {
                        return None;
                    }
                    std::mem::transmute::<*mut c_void, $ty>(p)
                }};
            }
            macro_rules! opt_ext {
                ($name:literal, $ty:ty) => {{
                    let p = load_ext($name);
                    (!p.is_null()).then(|| std::mem::transmute::<*mut c_void, $ty>(p))
                }};
            }
            Some(EglFuncs {
                get_current_context: req_core!(c"eglGetCurrentContext", PfnEglGetCurrentContext),
                query_surface: req_core!(c"eglQuerySurface", PfnEglQuerySurface),
                query_string: req_core!(c"eglQueryString", PfnEglQueryString),
                create_image: opt_ext!(c"eglCreateImageKHR", PfnEglCreateImageKHR),
                destroy_image: opt_ext!(c"eglDestroyImageKHR", PfnEglDestroyImageKHR),
                export_query: opt_ext!(
                    c"eglExportDMABUFImageQueryMESA",
                    PfnEglExportDMABUFImageQueryMESA
                ),
                export_image: opt_ext!(c"eglExportDMABUFImageMESA", PfnEglExportDMABUFImageMESA),
                create_sync: opt_ext!(c"eglCreateSyncKHR", PfnEglCreateSyncKHR),
                destroy_sync: opt_ext!(c"eglDestroySyncKHR", PfnEglDestroySyncKHR),
                dup_native_fence_fd: opt_ext!(
                    c"eglDupNativeFenceFDANDROID",
                    PfnEglDupNativeFenceFDANDROID
                ),
            })
        })
        .as_ref()
    }

    #[derive(Clone, Copy)]
    struct GlxFuncs {
        get_current_context: PfnGlxGetCurrentContext,
        query_drawable: Option<PfnGlxQueryDrawable>,
        x_get_geometry: Option<PfnXGetGeometry>,
    }

    fn glx_funcs() -> Option<&'static GlxFuncs> {
        static FN: OnceLock<Option<GlxFuncs>> = OnceLock::new();
        FN.get_or_init(|| unsafe {
            let load_sym = |name: &CStr, libs: &[&CStr]| -> *mut c_void {
                let p = libc::dlsym(libc::RTLD_DEFAULT, name.as_ptr());
                if !p.is_null() {
                    return p;
                }
                for lib in libs {
                    let h = libc::dlopen(lib.as_ptr(), libc::RTLD_LAZY | libc::RTLD_NOLOAD);
                    if !h.is_null() {
                        let s = libc::dlsym(h, name.as_ptr());
                        libc::dlclose(h);
                        if !s.is_null() {
                            return s;
                        }
                    }
                }
                ptr::null_mut()
            };
            let cur_p = load_sym(c"glXGetCurrentContext", &[c"libGLX.so.0", c"libGL.so.1"]);
            if cur_p.is_null() {
                return None;
            }
            let qd_p = load_sym(c"glXQueryDrawable", &[c"libGLX.so.0", c"libGL.so.1"]);
            let xg_p = load_sym(c"XGetGeometry", &[c"libX11.so.6"]);
            Some(GlxFuncs {
                get_current_context: std::mem::transmute::<*mut c_void, PfnGlxGetCurrentContext>(
                    cur_p,
                ),
                query_drawable: (!qd_p.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, PfnGlxQueryDrawable>(qd_p)),
                x_get_geometry: (!xg_p.is_null())
                    .then(|| std::mem::transmute::<*mut c_void, PfnXGetGeometry>(xg_p)),
            })
        })
        .as_ref()
    }

    // --- Headless Vulkan linear DMA-BUF + OPAQUE_FD allocator for GLX --------------------

    struct VkSyncRelayFuncs {
        queue: vk::VkQueue,
        queue_submit: vk::PfnVkQueueSubmit,
        create_semaphore: vk::PfnVkCreateSemaphore,
        destroy_semaphore: vk::PfnVkDestroySemaphore,
        get_semaphore_fd: vk::PfnVkGetSemaphoreFdKHR,
        device_wait_idle: vk::PfnVkDeviceWaitIdle,
    }

    pub(super) struct GlxVkAllocator {
        _lib: *mut c_void,
        instance: vk::VkInstance,
        device: vk::VkDevice,
        mem_props: vk::VkPhysicalDeviceMemoryProperties,
        destroy_instance: vk::PfnVkDestroyInstance,
        destroy_device: vk::PfnVkDestroyDevice,
        create_image: vk::PfnVkCreateImage,
        destroy_image: vk::PfnVkDestroyImage,
        get_image_memory_requirements: vk::PfnVkGetImageMemoryRequirements,
        get_image_subresource_layout: vk::PfnVkGetImageSubresourceLayout,
        allocate_memory: vk::PfnVkAllocateMemory,
        free_memory: vk::PfnVkFreeMemory,
        bind_image_memory: vk::PfnVkBindImageMemory,
        get_memory_fd: vk::PfnVkGetMemoryFdKHR,
        sync_relay: Option<VkSyncRelayFuncs>,
    }

    unsafe impl Send for GlxVkAllocator {}

    impl Drop for GlxVkAllocator {
        fn drop(&mut self) {
            unsafe {
                if let Some(relay) = self.sync_relay.as_ref() {
                    (relay.device_wait_idle)(self.device);
                }
                (self.destroy_device)(self.device, ptr::null());
                (self.destroy_instance)(self.instance, ptr::null());
            }
        }
    }

    impl GlxVkAllocator {
        unsafe fn new(gl_device_uuid: [u8; 16]) -> Option<Self> {
            let lib = unsafe { libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_LAZY) };
            if lib.is_null() {
                return None;
            }
            let gipa_ptr = unsafe { libc::dlsym(lib, c"vkGetInstanceProcAddr".as_ptr()) };
            if gipa_ptr.is_null() {
                unsafe { libc::dlclose(lib) };
                return None;
            }
            let gipa: vk::PfnVkGetInstanceProcAddr = unsafe { std::mem::transmute(gipa_ptr) };

            let create_instance: vk::PfnVkCreateInstance = unsafe {
                let f = gipa(ptr::null_mut(), c"vkCreateInstance".as_ptr())?;
                std::mem::transmute_copy(&f)
            };

            let app_info = vk::VkApplicationInfo {
                s_type: vk::VK_STRUCTURE_TYPE_APPLICATION_INFO,
                p_next: ptr::null(),
                p_application_name: c"peerparty-gl".as_ptr(),
                application_version: 1,
                p_engine_name: c"peerparty".as_ptr(),
                engine_version: 1,
                api_version: (1u32 << 22) | (1u32 << 12), // Vulkan 1.1 (core external memory + UUID)
            };
            let inst_info = vk::VkInstanceCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO,
                p_next: ptr::null(),
                flags: 0,
                p_application_info: (&app_info as *const vk::VkApplicationInfo).cast(),
                enabled_layer_count: 0,
                pp_enabled_layer_names: ptr::null(),
                enabled_extension_count: 0,
                pp_enabled_extension_names: ptr::null(),
            };

            let mut instance: vk::VkInstance = ptr::null_mut();
            let inst_rc = crate::with_internal_vk_alloc(|| unsafe {
                create_instance(&inst_info, ptr::null(), &mut instance)
            });
            if inst_rc != vk::VK_SUCCESS || instance.is_null() {
                unsafe { libc::dlclose(lib) };
                return None;
            }

            macro_rules! inst_fn {
                ($name:literal, $ty:ty) => {{
                    match unsafe { gipa(instance, $name.as_ptr()) } {
                        Some(f) => unsafe { std::mem::transmute_copy::<_, $ty>(&f) },
                        None => {
                            if let Some(d) =
                                unsafe { gipa(instance, c"vkDestroyInstance".as_ptr()) }
                            {
                                let destroy: vk::PfnVkDestroyInstance =
                                    unsafe { std::mem::transmute_copy(&d) };
                                unsafe { destroy(instance, ptr::null()) };
                            }
                            unsafe { libc::dlclose(lib) };
                            return None;
                        }
                    }
                }};
            }

            let destroy_instance = inst_fn!(c"vkDestroyInstance", vk::PfnVkDestroyInstance);
            let enum_phys = inst_fn!(
                c"vkEnumeratePhysicalDevices",
                vk::PfnVkEnumeratePhysicalDevices
            );
            let get_props2 = inst_fn!(
                c"vkGetPhysicalDeviceProperties2",
                vk::PfnVkGetPhysicalDeviceProperties2
            );
            let get_mem_props = inst_fn!(
                c"vkGetPhysicalDeviceMemoryProperties",
                vk::PfnVkGetPhysicalDeviceMemoryProperties
            );
            let create_device = inst_fn!(c"vkCreateDevice", vk::PfnVkCreateDevice);
            let gdpa = inst_fn!(c"vkGetDeviceProcAddr", vk::PfnVkGetDeviceProcAddr);

            let mut phys_count = 0u32;
            if unsafe { enum_phys(instance, &mut phys_count, ptr::null_mut()) } != vk::VK_SUCCESS
                || phys_count == 0
            {
                unsafe {
                    destroy_instance(instance, ptr::null());
                    libc::dlclose(lib);
                }
                return None;
            }
            let mut phys_list = vec![ptr::null_mut(); phys_count as usize];
            if unsafe { enum_phys(instance, &mut phys_count, phys_list.as_mut_ptr()) } < 0 {
                unsafe {
                    destroy_instance(instance, ptr::null());
                    libc::dlclose(lib);
                }
                return None;
            }

            let mut matched_phys: vk::VkPhysicalDevice = ptr::null_mut();
            for &phys in phys_list.iter().take(phys_count as usize) {
                let mut id_props = vk::VkPhysicalDeviceIDProperties {
                    s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_ID_PROPERTIES,
                    p_next: ptr::null_mut(),
                    device_uuid: [0u8; 16],
                    driver_uuid: [0u8; 16],
                    device_luid: [0u8; 8],
                    device_node_mask: 0,
                    device_luid_valid: 0,
                };
                let mut props2 = vk::VkPhysicalDeviceProperties2 {
                    s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2,
                    p_next: (&mut id_props as *mut vk::VkPhysicalDeviceIDProperties).cast(),
                    properties_raw: [0u64; 128],
                };
                unsafe { get_props2(phys, &mut props2) };
                if id_props.device_uuid == gl_device_uuid {
                    matched_phys = phys;
                    break;
                }
            }
            if matched_phys.is_null() {
                unsafe {
                    destroy_instance(instance, ptr::null());
                    libc::dlclose(lib);
                }
                return None;
            }

            let mut mem_props = vk::VkPhysicalDeviceMemoryProperties::default();
            unsafe { get_mem_props(matched_phys, &mut mem_props) };

            let has_ext_sem_fd = if let Some(enum_ext_fn) =
                unsafe { gipa(instance, c"vkEnumerateDeviceExtensionProperties".as_ptr()) }
            {
                let enum_ext: vk::PfnVkEnumerateDeviceExtensionProperties =
                    unsafe { std::mem::transmute_copy(&enum_ext_fn) };
                let mut ext_count = 0u32;
                if unsafe { enum_ext(matched_phys, ptr::null(), &mut ext_count, ptr::null_mut()) }
                    == vk::VK_SUCCESS
                    && ext_count > 0
                {
                    let mut exts = vec![
                        vk::VkExtensionProperties {
                            extension_name: [0; vk::VK_MAX_EXTENSION_NAME_SIZE],
                            spec_version: 0,
                        };
                        ext_count as usize
                    ];
                    if unsafe {
                        enum_ext(matched_phys, ptr::null(), &mut ext_count, exts.as_mut_ptr())
                    } >= 0
                    {
                        exts.iter().take(ext_count as usize).any(|e| {
                            let name = unsafe { CStr::from_ptr(e.extension_name.as_ptr()) };
                            name == c"VK_KHR_external_semaphore_fd"
                        })
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            let can_enable_sem_relay = if has_ext_sem_fd
                && let Some(get_sem_props_fn) = unsafe {
                    gipa(
                        instance,
                        c"vkGetPhysicalDeviceExternalSemaphoreProperties".as_ptr(),
                    )
                } {
                let get_sem_props: vk::PfnVkGetPhysicalDeviceExternalSemaphoreProperties =
                    unsafe { std::mem::transmute_copy(&get_sem_props_fn) };
                let query_feats = |handle_type: vk::VkFlags| -> vk::VkFlags {
                    let info = vk::VkPhysicalDeviceExternalSemaphoreInfo {
                        s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_SEMAPHORE_INFO,
                        p_next: ptr::null(),
                        handle_type,
                    };
                    let mut props = vk::VkExternalSemaphoreProperties {
                        s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_SEMAPHORE_PROPERTIES,
                        p_next: ptr::null_mut(),
                        export_from_imported_handle_types: 0,
                        compatible_handle_types: 0,
                        external_semaphore_features: 0,
                    };
                    unsafe { get_sem_props(matched_phys, &info, &mut props) };
                    props.external_semaphore_features
                };
                vk_supports_sync_relay(
                    true,
                    query_feats(vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT),
                    query_feats(vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT),
                )
            } else {
                false
            };

            let queue_prio = 1.0f32;
            let queue_info = vk::VkDeviceQueueCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
                p_next: ptr::null(),
                flags: 0,
                queue_family_index: 0,
                queue_count: 1,
                p_queue_priorities: &queue_prio,
            };
            let mut dev_exts = vec![
                c"VK_KHR_external_memory_fd".as_ptr(),
                c"VK_EXT_external_memory_dma_buf".as_ptr(),
            ];
            if can_enable_sem_relay {
                dev_exts.push(c"VK_KHR_external_semaphore_fd".as_ptr());
            }
            let dev_info = vk::VkDeviceCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO,
                p_next: ptr::null(),
                flags: 0,
                queue_create_info_count: 1,
                p_queue_create_infos: (&queue_info as *const vk::VkDeviceQueueCreateInfo).cast(),
                enabled_layer_count: 0,
                pp_enabled_layer_names: ptr::null(),
                enabled_extension_count: dev_exts.len() as u32,
                pp_enabled_extension_names: dev_exts.as_ptr(),
                p_enabled_features: ptr::null(),
            };
            let mut device: vk::VkDevice = ptr::null_mut();
            let dev_rc = crate::with_internal_vk_alloc(|| unsafe {
                create_device(matched_phys, &dev_info, ptr::null(), &mut device)
            });
            if dev_rc != vk::VK_SUCCESS || device.is_null() {
                unsafe {
                    destroy_instance(instance, ptr::null());
                    libc::dlclose(lib);
                }
                return None;
            }

            macro_rules! dev_fn {
                ($name:literal, $ty:ty) => {{
                    match unsafe { gdpa(device, $name.as_ptr()) } {
                        Some(f) => unsafe { std::mem::transmute_copy::<_, $ty>(&f) },
                        None => {
                            if let Some(d) = unsafe { gdpa(device, c"vkDestroyDevice".as_ptr()) } {
                                let destroy_dev: vk::PfnVkDestroyDevice =
                                    unsafe { std::mem::transmute_copy(&d) };
                                unsafe { destroy_dev(device, ptr::null()) };
                            }
                            unsafe {
                                destroy_instance(instance, ptr::null());
                                libc::dlclose(lib);
                            }
                            return None;
                        }
                    }
                }};
            }

            macro_rules! opt_dev_fn {
                ($name:literal, $ty:ty) => {{
                    unsafe { gdpa(device, $name.as_ptr()) }
                        .map(|f| unsafe { std::mem::transmute_copy::<_, $ty>(&f) })
                }};
            }

            let sync_relay = if can_enable_sem_relay
                && let (
                    Some(get_device_queue),
                    Some(queue_submit),
                    Some(create_semaphore),
                    Some(destroy_semaphore),
                    Some(get_semaphore_fd),
                    Some(device_wait_idle),
                ) = (
                    opt_dev_fn!(c"vkGetDeviceQueue", vk::PfnVkGetDeviceQueue),
                    opt_dev_fn!(c"vkQueueSubmit", vk::PfnVkQueueSubmit),
                    opt_dev_fn!(c"vkCreateSemaphore", vk::PfnVkCreateSemaphore),
                    opt_dev_fn!(c"vkDestroySemaphore", vk::PfnVkDestroySemaphore),
                    opt_dev_fn!(c"vkGetSemaphoreFdKHR", vk::PfnVkGetSemaphoreFdKHR),
                    opt_dev_fn!(c"vkDeviceWaitIdle", vk::PfnVkDeviceWaitIdle),
                ) {
                let mut queue: vk::VkQueue = ptr::null_mut();
                unsafe { get_device_queue(device, 0, 0, &mut queue) };
                (!queue.is_null()).then_some(VkSyncRelayFuncs {
                    queue,
                    queue_submit,
                    create_semaphore,
                    destroy_semaphore,
                    get_semaphore_fd,
                    device_wait_idle,
                })
            } else {
                None
            };

            Some(Self {
                _lib: lib,
                instance,
                device,
                mem_props,
                destroy_instance,
                destroy_device: dev_fn!(c"vkDestroyDevice", vk::PfnVkDestroyDevice),
                create_image: dev_fn!(c"vkCreateImage", vk::PfnVkCreateImage),
                destroy_image: dev_fn!(c"vkDestroyImage", vk::PfnVkDestroyImage),
                get_image_memory_requirements: dev_fn!(
                    c"vkGetImageMemoryRequirements",
                    vk::PfnVkGetImageMemoryRequirements
                ),
                get_image_subresource_layout: dev_fn!(
                    c"vkGetImageSubresourceLayout",
                    vk::PfnVkGetImageSubresourceLayout
                ),
                allocate_memory: dev_fn!(c"vkAllocateMemory", vk::PfnVkAllocateMemory),
                free_memory: dev_fn!(c"vkFreeMemory", vk::PfnVkFreeMemory),
                bind_image_memory: dev_fn!(c"vkBindImageMemory", vk::PfnVkBindImageMemory),
                get_memory_fd: dev_fn!(c"vkGetMemoryFdKHR", vk::PfnVkGetMemoryFdKHR),
                sync_relay,
            })
        }

        /// Allocates a linear `VK_FORMAT_R8G8B8A8_UNORM` image exportable as both `OPAQUE_FD`
        /// (for `GL_EXT_memory_object_fd`) and `DMA_BUF_BIT_EXT` (for the Linux compositor).
        unsafe fn alloc_linear_slot(
            &self,
            width: u32,
            height: u32,
        ) -> Option<(
            vk::VkImage,
            vk::VkDeviceMemory,
            u64,
            RawFd,
            RawFd,
            DmabufPlane,
        )> {
            let handle_types = vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT
                | vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
            let ext_img = vk::VkExternalMemoryImageCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
                p_next: ptr::null(),
                handle_types,
            };
            let img_info = vk::VkImageCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
                p_next: (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast(),
                flags: 0,
                image_type: vk::VK_IMAGE_TYPE_2D,
                format: 37, // VK_FORMAT_R8G8B8A8_UNORM (matches GL_RGBA8)
                extent: vk::VkExtent3D {
                    width,
                    height,
                    depth: 1,
                },
                mip_levels: 1,
                array_layers: 1,
                samples: vk::VK_SAMPLE_COUNT_1_BIT,
                tiling: vk::VK_IMAGE_TILING_LINEAR,
                usage: vk::VK_IMAGE_USAGE_TRANSFER_DST_BIT
                    | vk::VK_IMAGE_USAGE_SAMPLED_BIT
                    | vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
                sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
                queue_family_index_count: 0,
                p_queue_family_indices: ptr::null(),
                initial_layout: vk::VK_IMAGE_LAYOUT_UNDEFINED,
            };
            let mut image: vk::VkImage = 0;
            if unsafe { (self.create_image)(self.device, &img_info, ptr::null(), &mut image) }
                != vk::VK_SUCCESS
                || image == 0
            {
                return None;
            }
            let mut reqs = vk::VkMemoryRequirements::default();
            unsafe { (self.get_image_memory_requirements)(self.device, image, &mut reqs) };
            let Some(mem_type_index) = find_memory_type(&self.mem_props, reqs.memory_type_bits)
            else {
                unsafe { (self.destroy_image)(self.device, image, ptr::null()) };
                return None;
            };
            let dedicated = vk::VkMemoryDedicatedAllocateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
                p_next: ptr::null(),
                image,
                buffer: 0,
            };
            let export_alloc = vk::VkExportMemoryAllocateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
                p_next: (&dedicated as *const vk::VkMemoryDedicatedAllocateInfo).cast(),
                handle_types,
            };
            let alloc_info = vk::VkMemoryAllocateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
                p_next: (&export_alloc as *const vk::VkExportMemoryAllocateInfo).cast(),
                allocation_size: reqs.size,
                memory_type_index: mem_type_index,
            };
            let mut memory: vk::VkDeviceMemory = 0;
            if unsafe { (self.allocate_memory)(self.device, &alloc_info, ptr::null(), &mut memory) }
                != vk::VK_SUCCESS
                || memory == 0
            {
                unsafe { (self.destroy_image)(self.device, image, ptr::null()) };
                return None;
            }
            if unsafe { (self.bind_image_memory)(self.device, image, memory, 0) } != vk::VK_SUCCESS
            {
                unsafe {
                    (self.free_memory)(self.device, memory, ptr::null());
                    (self.destroy_image)(self.device, image, ptr::null());
                }
                return None;
            }

            let subres = vk::VkImageSubresource {
                aspect_mask: vk::VK_IMAGE_ASPECT_COLOR_BIT,
                mip_level: 0,
                array_layer: 0,
            };
            let mut layout = vk::VkSubresourceLayout::default();
            unsafe {
                (self.get_image_subresource_layout)(self.device, image, &subres, &mut layout)
            };
            let (Some(offset), Some(stride)) = (
                u32::try_from(layout.offset).ok(),
                u32::try_from(layout.row_pitch).ok().filter(|&s| s > 0),
            ) else {
                unsafe {
                    (self.free_memory)(self.device, memory, ptr::null());
                    (self.destroy_image)(self.device, image, ptr::null());
                }
                return None;
            };

            let opaque_info = vk::VkMemoryGetFdInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
                p_next: ptr::null(),
                memory,
                handle_type: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
            };
            let mut opaque_fd: c_int = -1;
            if unsafe { (self.get_memory_fd)(self.device, &opaque_info, &mut opaque_fd) }
                != vk::VK_SUCCESS
                || opaque_fd < 0
            {
                unsafe {
                    (self.free_memory)(self.device, memory, ptr::null());
                    (self.destroy_image)(self.device, image, ptr::null());
                }
                return None;
            }

            let dmabuf_info = vk::VkMemoryGetFdInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
                p_next: ptr::null(),
                memory,
                handle_type: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            };
            let mut dmabuf_fd: c_int = -1;
            if unsafe { (self.get_memory_fd)(self.device, &dmabuf_info, &mut dmabuf_fd) }
                != vk::VK_SUCCESS
                || dmabuf_fd < 0
            {
                unsafe {
                    libc::close(opaque_fd);
                    (self.free_memory)(self.device, memory, ptr::null());
                    (self.destroy_image)(self.device, image, ptr::null());
                }
                return None;
            }

            Some((
                image,
                memory,
                reqs.size,
                opaque_fd,
                dmabuf_fd,
                DmabufPlane { offset, stride },
            ))
        }

        unsafe fn free_slot(&self, image: vk::VkImage, memory: vk::VkDeviceMemory) {
            unsafe {
                (self.free_memory)(self.device, memory, ptr::null());
                (self.destroy_image)(self.device, image, ptr::null());
            }
        }

        pub(super) fn supports_sync_relay(&self) -> bool {
            self.sync_relay.is_some()
        }

        #[cfg(test)]
        #[allow(clippy::too_many_arguments)]
        pub(super) fn new_for_test(
            queue_submit: vk::PfnVkQueueSubmit,
            create_semaphore: vk::PfnVkCreateSemaphore,
            destroy_semaphore: vk::PfnVkDestroySemaphore,
            get_semaphore_fd: vk::PfnVkGetSemaphoreFdKHR,
            device_wait_idle: vk::PfnVkDeviceWaitIdle,
            destroy_instance: vk::PfnVkDestroyInstance,
            destroy_device: vk::PfnVkDestroyDevice,
            create_image: vk::PfnVkCreateImage,
            destroy_image: vk::PfnVkDestroyImage,
            get_image_memory_requirements: vk::PfnVkGetImageMemoryRequirements,
            get_image_subresource_layout: vk::PfnVkGetImageSubresourceLayout,
            allocate_memory: vk::PfnVkAllocateMemory,
            free_memory: vk::PfnVkFreeMemory,
            bind_image_memory: vk::PfnVkBindImageMemory,
            get_memory_fd: vk::PfnVkGetMemoryFdKHR,
        ) -> Self {
            Self {
                _lib: ptr::null_mut(),
                instance: ptr::null_mut(),
                device: ptr::null_mut(),
                mem_props: vk::VkPhysicalDeviceMemoryProperties::default(),
                destroy_instance,
                destroy_device,
                create_image,
                destroy_image,
                get_image_memory_requirements,
                get_image_subresource_layout,
                allocate_memory,
                free_memory,
                bind_image_memory,
                get_memory_fd,
                sync_relay: Some(VkSyncRelayFuncs {
                    queue: ptr::null_mut(),
                    queue_submit,
                    create_semaphore,
                    destroy_semaphore,
                    get_semaphore_fd,
                    device_wait_idle,
                }),
            }
        }

        /// Creates a per-slot two-semaphore relay:
        /// - `vk_gl_to_vk_sem` (`OPAQUE_FD_BIT`), exported once as `opaque_fd` for
        ///   `glImportSemaphoreFdEXT` so OpenGL can signal it after each blit;
        /// - `vk_export_sem` (`SYNC_FD_BIT`), signaled by an empty `vkQueueSubmit` waiting
        ///   on `vk_gl_to_vk_sem` and exported per frame as a fresh `sync_fd`.
        pub(super) unsafe fn create_sync_relay(
            &self,
        ) -> Option<(vk::VkSemaphore, vk::VkSemaphore, RawFd)> {
            let sem = self.sync_relay.as_ref()?;
            let opaque_export = vk::VkExportSemaphoreCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO,
                p_next: ptr::null(),
                handle_types: vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT,
            };
            let opaque_info = vk::VkSemaphoreCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
                p_next: (&opaque_export as *const vk::VkExportSemaphoreCreateInfo).cast(),
                flags: 0,
            };
            let mut gl_to_vk_sem: vk::VkSemaphore = 0;
            if unsafe {
                (sem.create_semaphore)(self.device, &opaque_info, ptr::null(), &mut gl_to_vk_sem)
            } != vk::VK_SUCCESS
                || gl_to_vk_sem == 0
            {
                return None;
            }

            let get_fd_info = vk::VkSemaphoreGetFdInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR,
                p_next: ptr::null(),
                semaphore: gl_to_vk_sem,
                handle_type: vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT,
            };
            let mut opaque_fd: c_int = -1;
            if unsafe { (sem.get_semaphore_fd)(self.device, &get_fd_info, &mut opaque_fd) }
                != vk::VK_SUCCESS
                || opaque_fd < 0
            {
                unsafe { (sem.destroy_semaphore)(self.device, gl_to_vk_sem, ptr::null()) };
                return None;
            }

            let sync_export = vk::VkExportSemaphoreCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_EXPORT_SEMAPHORE_CREATE_INFO,
                p_next: ptr::null(),
                handle_types: vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
            };
            let sync_info = vk::VkSemaphoreCreateInfo {
                s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
                p_next: (&sync_export as *const vk::VkExportSemaphoreCreateInfo).cast(),
                flags: 0,
            };
            let mut export_sem: vk::VkSemaphore = 0;
            if unsafe {
                (sem.create_semaphore)(self.device, &sync_info, ptr::null(), &mut export_sem)
            } != vk::VK_SUCCESS
                || export_sem == 0
            {
                unsafe {
                    libc::close(opaque_fd);
                    (sem.destroy_semaphore)(self.device, gl_to_vk_sem, ptr::null());
                }
                return None;
            }

            Some((gl_to_vk_sem, export_sem, opaque_fd))
        }

        /// Relays a GL-signaled `OPAQUE_FD` semaphore into a fresh `SYNC_FD` via a
        /// zero-command-buffer `vkQueueSubmit` on the headless allocator queue.
        pub(super) unsafe fn relay_sync_fd(
            &self,
            gl_to_vk_sem: vk::VkSemaphore,
            export_sem: vk::VkSemaphore,
        ) -> SyncRelayOutcome {
            let Some(sem) = self.sync_relay.as_ref() else {
                return SyncRelayOutcome::Fallback;
            };
            let wait_stage = vk::VK_PIPELINE_STAGE_ALL_COMMANDS_BIT;
            let submit = vk::VkSubmitInfo {
                s_type: vk::VK_STRUCTURE_TYPE_SUBMIT_INFO,
                p_next: ptr::null(),
                wait_semaphore_count: 1,
                p_wait_semaphores: &gl_to_vk_sem,
                p_wait_dst_stage_mask: &wait_stage,
                command_buffer_count: 0,
                p_command_buffers: ptr::null(),
                signal_semaphore_count: 1,
                p_signal_semaphores: &export_sem,
            };
            if unsafe { (sem.queue_submit)(sem.queue, 1, &submit, 0) } != vk::VK_SUCCESS {
                return SyncRelayOutcome::Fallback;
            }
            let fd_info = vk::VkSemaphoreGetFdInfoKHR {
                s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_GET_FD_INFO_KHR,
                p_next: ptr::null(),
                semaphore: export_sem,
                handle_type: vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT,
            };
            let mut fd: c_int = -1;
            let rc = unsafe { (sem.get_semaphore_fd)(self.device, &fd_info, &mut fd) };
            classify_sync_fd_export(rc, fd)
        }

        unsafe fn wait_idle_for_relay(&self) {
            if let Some(sem) = self.sync_relay.as_ref() {
                unsafe { (sem.device_wait_idle)(self.device) };
            }
        }

        unsafe fn free_sync_relay_no_wait(
            &self,
            gl_to_vk_sem: vk::VkSemaphore,
            export_sem: vk::VkSemaphore,
        ) {
            if let Some(sem) = self.sync_relay.as_ref() {
                unsafe {
                    if export_sem != 0 {
                        (sem.destroy_semaphore)(self.device, export_sem, ptr::null());
                    }
                    if gl_to_vk_sem != 0 {
                        (sem.destroy_semaphore)(self.device, gl_to_vk_sem, ptr::null());
                    }
                }
            }
        }

        pub(super) unsafe fn free_sync_relay(
            &self,
            gl_to_vk_sem: vk::VkSemaphore,
            export_sem: vk::VkSemaphore,
        ) {
            unsafe {
                self.wait_idle_for_relay();
                self.free_sync_relay_no_wait(gl_to_vk_sem, export_sem);
            }
        }
    }

    // --- RAII OpenGL state guard ---------------------------------------------------------

    struct GlBlitStateGuard {
        gl: GlFuncs,
        prev_read_fbo: i32,
        prev_draw_fbo: i32,
        prev_read_buf: i32,
        changed_read_buf: bool,
        prev_scissor: bool,
        prev_srgb: bool,
    }

    impl GlBlitStateGuard {
        unsafe fn enter(gl: GlFuncs, check_srgb: bool) -> Self {
            let mut prev_read_fbo = 0i32;
            let mut prev_draw_fbo = 0i32;
            let mut prev_read_buf = -1i32;
            // Batch all state queries back-to-back BEFORE issuing any mutating GL calls
            // (`glBindFramebuffer`, `glDisable`) so Mesa `glthread` drains at most once
            // in the common `prev_read_fbo == 0` path instead of stalling multiple times.
            unsafe {
                (gl.get_integerv)(GL_READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
                (gl.get_integerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
                if prev_read_fbo == 0 {
                    (gl.get_integerv)(GL_READ_BUFFER, &mut prev_read_buf);
                }
            }
            let prev_scissor = unsafe { (gl.is_enabled)(GL_SCISSOR_TEST) } != 0;
            let prev_srgb = check_srgb
                && gl.has_framebuffer_srgb
                && unsafe { (gl.is_enabled)(GL_FRAMEBUFFER_SRGB) } != 0;

            unsafe {
                if prev_read_fbo != 0 {
                    (gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
                    (gl.get_integerv)(GL_READ_BUFFER, &mut prev_read_buf);
                }
                if prev_scissor {
                    (gl.disable)(GL_SCISSOR_TEST);
                }
                if prev_srgb {
                    (gl.disable)(GL_FRAMEBUFFER_SRGB);
                }
            }
            Self {
                gl,
                prev_read_fbo,
                prev_draw_fbo,
                prev_read_buf,
                changed_read_buf: false,
                prev_scissor,
                prev_srgb,
            }
        }

        unsafe fn set_read_buffer(&mut self, buf: u32) {
            if self.prev_read_buf != buf as i32 {
                unsafe { (self.gl.read_buffer)(buf) };
                self.changed_read_buf = true;
            }
        }
    }

    impl Drop for GlBlitStateGuard {
        fn drop(&mut self) {
            unsafe {
                if self.prev_srgb {
                    (self.gl.enable)(GL_FRAMEBUFFER_SRGB);
                }
                if self.prev_scissor {
                    (self.gl.enable)(GL_SCISSOR_TEST);
                }
                if self.changed_read_buf && self.prev_read_buf >= 0 {
                    (self.gl.read_buffer)(self.prev_read_buf as u32);
                }
                if self.prev_read_fbo != 0 {
                    (self.gl.bind_framebuffer)(
                        GL_READ_FRAMEBUFFER,
                        self.prev_read_fbo.max(0) as u32,
                    );
                }
                (self.gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, self.prev_draw_fbo.max(0) as u32);
            }
        }
    }

    // --- Capture slot & context state ----------------------------------------------------

    enum GlSlotSync {
        Ready,
        GlSync(*mut c_void),
        SyncFd(RawFd),
    }

    #[derive(Clone, Copy)]
    struct GlxSyncRelay {
        gl_sem: u32,
        vk_gl_to_vk_sem: vk::VkSemaphore,
        vk_export_sem: vk::VkSemaphore,
    }

    enum SlotBacking {
        Egl {
            egl_dpy: *mut c_void,
            egl_image: *mut c_void,
        },
        VkMem {
            gl_mem_obj: u32,
            vk_image: vk::VkImage,
            vk_memory: vk::VkDeviceMemory,
            sync_relay: Option<GlxSyncRelay>,
        },
    }

    struct GlSlot {
        tex: u32,
        fbo: u32,
        backing: SlotBacking,
        sync: GlSlotSync,
        host_busy: bool,
    }

    struct GlSurfaceCapture {
        generation: u32,
        width: u32,
        height: u32,
        is_egl: bool,
        has_native_fence: bool,
        egl_dpy: *mut c_void,
        slots: Vec<GlSlot>,
        /// Cached `(is_double_buffered, needs_srgb_disable)` of the default framebuffer,
        /// queried once on first blit for this surface.
        default_fb_props: Option<(bool, bool)>,
        seq: u32,
    }

    unsafe impl Send for GlSurfaceCapture {}

    impl GlSurfaceCapture {
        unsafe fn destroy(&mut self, gl: &GlFuncs, vk_alloc: Option<&GlxVkAllocator>) {
            let egl = egl_funcs();
            if let Some(alloc) = vk_alloc
                && self.slots.iter().any(|s| {
                    matches!(
                        s.backing,
                        SlotBacking::VkMem {
                            sync_relay: Some(_),
                            ..
                        }
                    )
                })
            {
                unsafe { alloc.wait_idle_for_relay() };
            }
            for slot in self.slots.drain(..) {
                match slot.sync {
                    GlSlotSync::Ready => {}
                    GlSlotSync::GlSync(s) => {
                        if !s.is_null()
                            && let Some(del) = gl.delete_sync
                        {
                            unsafe { del(s) };
                        }
                    }
                    GlSlotSync::SyncFd(fd) => {
                        if fd >= 0 {
                            unsafe { libc::close(fd) };
                        }
                    }
                }
                if slot.fbo != 0 {
                    unsafe { (gl.delete_framebuffers)(1, &slot.fbo) };
                }
                if slot.tex != 0 {
                    unsafe { (gl.delete_textures)(1, &slot.tex) };
                }
                match slot.backing {
                    SlotBacking::Egl { egl_dpy, egl_image } => {
                        if !egl_image.is_null()
                            && let Some(destroy_img) = egl.and_then(|e| e.destroy_image)
                        {
                            unsafe { destroy_img(egl_dpy, egl_image) };
                        }
                    }
                    SlotBacking::VkMem {
                        gl_mem_obj,
                        vk_image,
                        vk_memory,
                        sync_relay,
                    } => {
                        if let Some(relay) = sync_relay {
                            if relay.gl_sem != 0
                                && let Some(del_sems) = gl.delete_semaphores_ext
                            {
                                unsafe { del_sems(1, &relay.gl_sem) };
                            }
                            if let Some(alloc) = vk_alloc {
                                unsafe {
                                    alloc.free_sync_relay_no_wait(
                                        relay.vk_gl_to_vk_sem,
                                        relay.vk_export_sem,
                                    );
                                }
                            }
                        }
                        if gl_mem_obj != 0
                            && let Some(del_mem) = gl.delete_memory_objects_ext
                        {
                            unsafe { del_mem(1, &gl_mem_obj) };
                        }
                        if let Some(alloc) = vk_alloc {
                            unsafe { alloc.free_slot(vk_image, vk_memory) };
                        }
                    }
                }
            }
        }

        fn is_slot_ready(&mut self, gl: &GlFuncs, idx: usize) -> bool {
            let slot = &mut self.slots[idx];
            if slot.host_busy {
                return false;
            }
            match slot.sync {
                GlSlotSync::Ready => true,
                GlSlotSync::GlSync(s) => {
                    if s.is_null() {
                        slot.sync = GlSlotSync::Ready;
                        return true;
                    }
                    let Some(wait) = gl.client_wait_sync else {
                        slot.sync = GlSlotSync::Ready;
                        return true;
                    };
                    let status = unsafe { wait(s, 0, 0) };
                    if status == GL_ALREADY_SIGNALED || status == GL_CONDITION_SATISFIED {
                        if let Some(del) = gl.delete_sync {
                            unsafe { del(s) };
                        }
                        slot.sync = GlSlotSync::Ready;
                        true
                    } else {
                        false
                    }
                }
                GlSlotSync::SyncFd(fd) => {
                    if !poll_sync_fd_signaled(fd) {
                        return false;
                    }
                    unsafe { libc::close(fd) };
                    slot.sync = GlSlotSync::Ready;
                    true
                }
            }
        }
    }

    struct GlContextEntry {
        gl: GlFuncs,
        capture: Option<GlSurfaceCapture>,
        force_linear: bool,
        failed_dims: Option<(u32, u32)>,
        last_drawable: Option<usize>,
        last_real_swap_size: Option<(u32, u32)>,
        skipped_since_real: u32,
    }

    struct GlInner {
        client: Option<DmabufClient>,
        client_attempted: bool,
        vk_alloc: Option<GlxVkAllocator>,
        vk_alloc_attempted: bool,
        contexts: HashMap<usize, GlContextEntry>,
    }

    unsafe impl Send for GlInner {}

    struct GlState {
        inner: crate::linux::Mutex<GlInner>,
        pacer: crate::linux::Mutex<FramePacer>,
    }

    static GL_STATE: OnceLock<GlState> = OnceLock::new();
    static NEXT_GL_GENERATION: AtomicU32 = AtomicU32::new(1);

    fn gl_state() -> &'static GlState {
        GL_STATE.get_or_init(|| GlState {
            inner: crate::linux::Mutex::new(GlInner {
                client: None,
                client_attempted: false,
                vk_alloc: None,
                vk_alloc_attempted: false,
                contexts: HashMap::new(),
            }),
            pacer: crate::linux::Mutex::new(FramePacer::default()),
        })
    }

    fn next_generation() -> u32 {
        loop {
            let cur = NEXT_GL_GENERATION.fetch_add(1, Ordering::Relaxed);
            if cur != 0 {
                return cur;
            }
        }
    }

    /// Checks whether all exported plane fds (`fds[0..plane_count]`) refer to the same
    /// underlying Linux DMA-BUF object (`st_dev`, `st_ino`). When true, closes duplicate
    /// plane fds `fds[1..plane_count]` and returns `Some(fds[0])`.
    unsafe fn collapse_single_bo_fds(fds: &[c_int], plane_count: usize) -> Option<RawFd> {
        if plane_count == 0 || fds.len() < plane_count || fds[0] < 0 {
            return None;
        }
        if plane_count == 1 {
            return Some(fds[0]);
        }
        let mut st0: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fds[0], &mut st0) } != 0 {
            return None;
        }
        for &fd in &fds[1..plane_count] {
            if fd < 0 {
                return None;
            }
            let mut st: libc::stat = unsafe { std::mem::zeroed() };
            if unsafe { libc::fstat(fd, &mut st) } != 0
                || st.st_dev != st0.st_dev
                || st.st_ino != st0.st_ino
            {
                return None;
            }
        }
        for &fd in &fds[1..plane_count] {
            unsafe { libc::close(fd) };
        }
        Some(fds[0])
    }

    unsafe fn create_egl_capture(
        gl: &GlFuncs,
        egl: &EglFuncs,
        egl_dpy: *mut c_void,
        egl_ctx: *mut c_void,
        width: u32,
        height: u32,
        client: &mut DmabufClient,
    ) -> Option<GlSurfaceCapture> {
        let (Some(create_image), Some(destroy_image), Some(export_query), Some(export_image)) = (
            egl.create_image,
            egl.destroy_image,
            egl.export_query,
            egl.export_image,
        ) else {
            return None;
        };
        let ext_ptr = unsafe { (egl.query_string)(egl_dpy, EGL_EXTENSIONS) };
        if ext_ptr.is_null() {
            return None;
        }
        let exts = unsafe { CStr::from_ptr(ext_ptr) }.to_str().ok()?;
        if !ext_string_has(exts, "EGL_MESA_image_dma_buf_export")
            || !ext_string_has(exts, "EGL_KHR_gl_texture_2D_image")
        {
            return None;
        }
        let has_native_fence = ext_string_has(exts, "EGL_ANDROID_native_fence_sync")
            && ext_string_has(exts, "EGL_KHR_fence_sync")
            && egl.create_sync.is_some()
            && egl.destroy_sync.is_some()
            && egl.dup_native_fence_fd.is_some();

        let host_supports_modifiers = client.host_caps().is_some_and(|c| c.supports_modifiers);

        let mut prev_tex = 0i32;
        let mut prev_draw_fbo = 0i32;
        let mut prev_pbo = 0i32;
        unsafe {
            (gl.get_integerv)(GL_TEXTURE_BINDING_2D, &mut prev_tex);
            (gl.get_integerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
            if let Some(bind_buf) = gl.bind_buffer {
                (gl.get_integerv)(GL_PIXEL_UNPACK_BUFFER_BINDING, &mut prev_pbo);
                if prev_pbo != 0 {
                    bind_buf(GL_PIXEL_UNPACK_BUFFER, 0);
                }
            }
        }

        let mut slots = Vec::with_capacity(SLOTS);
        let mut export_fds = Vec::with_capacity(SLOTS);
        let mut surface_vk_fmt = 0u32;
        let mut surface_dxgi_fmt = 0u32;
        let mut surface_modifier = DRM_FORMAT_MOD_LINEAR;
        let mut surface_plane_count = 1usize;
        let mut surface_planes = [DmabufPlane::default(); MAX_PLANES];
        let mut failed = false;

        let img_attribs = [EGL_IMAGE_PRESERVED_KHR, EGL_TRUE as c_int, EGL_NONE];
        for _ in 0..SLOTS {
            let mut tex = 0u32;
            let mut fbo = 0u32;
            unsafe {
                (gl.gen_textures)(1, &mut tex);
                (gl.bind_texture)(GL_TEXTURE_2D, tex);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
                (gl.tex_image_2d)(
                    GL_TEXTURE_2D,
                    0,
                    GL_RGBA8,
                    width as i32,
                    height as i32,
                    0,
                    GL_RGBA,
                    GL_UNSIGNED_BYTE,
                    ptr::null(),
                );
                (gl.gen_framebuffers)(1, &mut fbo);
                (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, fbo);
                (gl.framebuffer_texture_2d)(
                    GL_DRAW_FRAMEBUFFER,
                    GL_COLOR_ATTACHMENT0,
                    GL_TEXTURE_2D,
                    tex,
                    0,
                );
            }
            if unsafe { (gl.check_framebuffer_status)(GL_DRAW_FRAMEBUFFER) }
                != GL_FRAMEBUFFER_COMPLETE
            {
                unsafe {
                    (gl.delete_framebuffers)(1, &fbo);
                    (gl.delete_textures)(1, &tex);
                }
                failed = true;
                break;
            }
            let egl_img = unsafe {
                create_image(
                    egl_dpy,
                    egl_ctx,
                    EGL_GL_TEXTURE_2D_KHR,
                    tex as usize as *mut c_void,
                    img_attribs.as_ptr(),
                )
            };
            if egl_img.is_null() {
                unsafe {
                    (gl.delete_framebuffers)(1, &fbo);
                    (gl.delete_textures)(1, &tex);
                }
                failed = true;
                break;
            }

            let mut fourcc_val: c_int = 0;
            let mut num_planes: c_int = 0;
            let mut modifier: u64 = DRM_FORMAT_MOD_LINEAR;
            let q_ok = unsafe {
                export_query(
                    egl_dpy,
                    egl_img,
                    &mut fourcc_val,
                    &mut num_planes,
                    &mut modifier,
                )
            };
            let Some((vk_fmt, dxgi_fmt)) = (q_ok == EGL_TRUE)
                .then(|| {
                    validate_export_query(num_planes, modifier, host_supports_modifiers)?;
                    drm_fourcc_to_formats(fourcc_val as u32)
                })
                .flatten()
            else {
                unsafe {
                    destroy_image(egl_dpy, egl_img);
                    (gl.delete_framebuffers)(1, &fbo);
                    (gl.delete_textures)(1, &tex);
                }
                failed = true;
                break;
            };

            let mut raw_fds = [-1 as c_int; MAX_PLANES];
            let mut strides = [0 as c_int; MAX_PLANES];
            let mut offsets = [0 as c_int; MAX_PLANES];
            let e_ok = unsafe {
                export_image(
                    egl_dpy,
                    egl_img,
                    raw_fds.as_mut_ptr(),
                    strides.as_mut_ptr(),
                    offsets.as_mut_ptr(),
                )
            };
            let validated = (e_ok == EGL_TRUE)
                .then(|| {
                    validate_exported_planes(
                        num_planes,
                        modifier,
                        &offsets,
                        &strides,
                        host_supports_modifiers,
                    )
                })
                .flatten();
            let Some((pc, planes)) = validated else {
                close_fds(&raw_fds);
                unsafe {
                    destroy_image(egl_dpy, egl_img);
                    (gl.delete_framebuffers)(1, &fbo);
                    (gl.delete_textures)(1, &tex);
                }
                failed = true;
                break;
            };
            let Some(single_fd) = (unsafe { collapse_single_bo_fds(&raw_fds, pc) }) else {
                close_fds(&raw_fds);
                unsafe {
                    destroy_image(egl_dpy, egl_img);
                    (gl.delete_framebuffers)(1, &fbo);
                    (gl.delete_textures)(1, &tex);
                }
                failed = true;
                break;
            };

            if slots.is_empty() {
                surface_vk_fmt = vk_fmt;
                surface_dxgi_fmt = dxgi_fmt;
                surface_modifier = modifier;
                surface_plane_count = pc;
                surface_planes = planes;
            } else if vk_fmt != surface_vk_fmt
                || modifier != surface_modifier
                || pc != surface_plane_count
                || planes != surface_planes
            {
                unsafe {
                    libc::close(single_fd);
                    destroy_image(egl_dpy, egl_img);
                    (gl.delete_framebuffers)(1, &fbo);
                    (gl.delete_textures)(1, &tex);
                }
                failed = true;
                break;
            }

            slots.push(GlSlot {
                tex,
                fbo,
                backing: SlotBacking::Egl {
                    egl_dpy,
                    egl_image: egl_img,
                },
                sync: GlSlotSync::Ready,
                host_busy: false,
            });
            export_fds.push(single_fd);
        }

        unsafe {
            if prev_pbo != 0
                && let Some(bind_buf) = gl.bind_buffer
            {
                bind_buf(GL_PIXEL_UNPACK_BUFFER, prev_pbo.max(0) as u32);
            }
            (gl.bind_texture)(GL_TEXTURE_2D, prev_tex.max(0) as u32);
            (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, prev_draw_fbo.max(0) as u32);
        }

        let generation = next_generation();
        let mut capture = GlSurfaceCapture {
            generation,
            width,
            height,
            is_egl: true,
            has_native_fence,
            egl_dpy,
            slots,
            default_fb_props: None,
            seq: 0,
        };

        if failed || capture.slots.len() != SLOTS {
            close_fds(&export_fds);
            unsafe { capture.destroy(gl, None) };
            return None;
        }

        let surface = DmabufSurface {
            generation,
            width,
            height,
            vk_format: surface_vk_fmt,
            dxgi_format: surface_dxgi_fmt,
            color_space: frame_ring::COLOR_SPACE_SRGB,
            drm_modifier: surface_modifier,
            plane_count: surface_plane_count as u8,
            slot_count: SLOTS as u8,
            planes: surface_planes,
            y_flip: true,
        };
        let send_res = client.send_msg(&DmabufMsg::Surface(surface), &export_fds);
        close_fds(&export_fds);
        if send_res.is_err() {
            unsafe { capture.destroy(gl, None) };
            return None;
        }
        Some(capture)
    }

    unsafe fn create_vk_mem_capture(
        gl: &GlFuncs,
        vk_alloc: &mut Option<GlxVkAllocator>,
        vk_alloc_attempted: &mut bool,
        width: u32,
        height: u32,
        client: &mut DmabufClient,
    ) -> Option<GlSurfaceCapture> {
        let (
            Some(get_uuid),
            Some(create_mem_objs),
            Some(delete_mem_objs),
            Some(mem_obj_param),
            Some(import_mem_fd),
            Some(tex_storage_mem),
        ) = (
            gl.get_unsigned_bytei_v_ext,
            gl.create_memory_objects_ext,
            gl.delete_memory_objects_ext,
            gl.memory_object_parameteriv_ext,
            gl.import_memory_fd_ext,
            gl.tex_storage_mem_2d_ext,
        )
        else {
            return None;
        };

        if !unsafe { gl.has_extension("GL_EXT_memory_object") }
            || !unsafe { gl.has_extension("GL_EXT_memory_object_fd") }
        {
            return None;
        }

        if !*vk_alloc_attempted {
            *vk_alloc_attempted = true;
            let mut num_uuids = 0i32;
            unsafe { (gl.get_integerv)(GL_NUM_DEVICE_UUIDS_EXT, &mut num_uuids) };
            if num_uuids > 0 {
                let mut uuid = [0u8; 16];
                unsafe { get_uuid(GL_DEVICE_UUID_EXT, 0, uuid.as_mut_ptr()) };
                *vk_alloc = unsafe { GlxVkAllocator::new(uuid) };
            }
        }
        let alloc = vk_alloc.as_ref()?;
        let want_sync_relay = alloc.supports_sync_relay() && unsafe { gl.supports_semaphore_fd() };

        let mut prev_tex = 0i32;
        let mut prev_draw_fbo = 0i32;
        unsafe {
            (gl.get_integerv)(GL_TEXTURE_BINDING_2D, &mut prev_tex);
            (gl.get_integerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
        }

        let mut slots = Vec::with_capacity(SLOTS);
        let mut export_fds = Vec::with_capacity(SLOTS);
        let mut surface_plane = DmabufPlane::default();
        let mut failed = false;

        for _ in 0..SLOTS {
            let Some((vk_image, vk_memory, alloc_size, opaque_fd, dmabuf_fd, plane)) =
                (unsafe { alloc.alloc_linear_slot(width, height) })
            else {
                failed = true;
                break;
            };

            let mut mem_obj = 0u32;
            let mut tex = 0u32;
            let mut fbo = 0u32;
            let dedicated_val = 1i32;
            unsafe {
                create_mem_objs(1, &mut mem_obj);
                mem_obj_param(mem_obj, GL_DEDICATED_MEMORY_OBJECT_EXT, &dedicated_val);
                // Clear any prior GL error before checking import failure (bounded so
                // `GL_CONTEXT_LOST` can never spin forever).
                for _ in 0..16 {
                    if (gl.get_error)() == 0 {
                        break;
                    }
                }
                import_mem_fd(mem_obj, alloc_size, GL_HANDLE_TYPE_OPAQUE_FD_EXT, opaque_fd);
            }
            if unsafe { (gl.get_error)() } != 0 {
                unsafe {
                    libc::close(opaque_fd);
                    libc::close(dmabuf_fd);
                    delete_mem_objs(1, &mem_obj);
                    alloc.free_slot(vk_image, vk_memory);
                }
                failed = true;
                break;
            }

            unsafe {
                (gl.gen_textures)(1, &mut tex);
                (gl.bind_texture)(GL_TEXTURE_2D, tex);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_TILING_EXT, GL_LINEAR_TILING_EXT);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
                (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
                tex_storage_mem(
                    GL_TEXTURE_2D,
                    1,
                    GL_RGBA8 as u32,
                    width as i32,
                    height as i32,
                    mem_obj,
                    0,
                );
                (gl.gen_framebuffers)(1, &mut fbo);
                (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, fbo);
                (gl.framebuffer_texture_2d)(
                    GL_DRAW_FRAMEBUFFER,
                    GL_COLOR_ATTACHMENT0,
                    GL_TEXTURE_2D,
                    tex,
                    0,
                );
            }

            let complete = unsafe { (gl.check_framebuffer_status)(GL_DRAW_FRAMEBUFFER) }
                == GL_FRAMEBUFFER_COMPLETE;
            if !complete || (!slots.is_empty() && plane != surface_plane) {
                unsafe {
                    libc::close(dmabuf_fd);
                    (gl.delete_framebuffers)(1, &fbo);
                    (gl.delete_textures)(1, &tex);
                    delete_mem_objs(1, &mem_obj);
                    alloc.free_slot(vk_image, vk_memory);
                }
                failed = true;
                break;
            }

            let sync_relay = if want_sync_relay
                && let (Some(gen_sems), Some(del_sems), Some(import_sem_fd)) = (
                    gl.gen_semaphores_ext,
                    gl.delete_semaphores_ext,
                    gl.import_semaphore_fd_ext,
                )
                && let Some((vk_gl_to_vk_sem, vk_export_sem, opaque_sem_fd)) =
                    (unsafe { alloc.create_sync_relay() })
            {
                let mut gl_sem = 0u32;
                unsafe {
                    gen_sems(1, &mut gl_sem);
                    for _ in 0..16 {
                        if (gl.get_error)() == 0 {
                            break;
                        }
                    }
                    import_sem_fd(gl_sem, GL_HANDLE_TYPE_OPAQUE_FD_EXT, opaque_sem_fd);
                }
                if gl_sem != 0 && unsafe { (gl.get_error)() } == 0 {
                    Some(GlxSyncRelay {
                        gl_sem,
                        vk_gl_to_vk_sem,
                        vk_export_sem,
                    })
                } else {
                    unsafe {
                        libc::close(opaque_sem_fd);
                        if gl_sem != 0 {
                            del_sems(1, &gl_sem);
                        }
                        alloc.free_sync_relay_no_wait(vk_gl_to_vk_sem, vk_export_sem);
                    }
                    None
                }
            } else {
                None
            };

            if slots.is_empty() {
                surface_plane = plane;
            }
            slots.push(GlSlot {
                tex,
                fbo,
                backing: SlotBacking::VkMem {
                    gl_mem_obj: mem_obj,
                    vk_image,
                    vk_memory,
                    sync_relay,
                },
                sync: GlSlotSync::Ready,
                host_busy: false,
            });
            export_fds.push(dmabuf_fd);
        }

        unsafe {
            (gl.bind_texture)(GL_TEXTURE_2D, prev_tex.max(0) as u32);
            (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, prev_draw_fbo.max(0) as u32);
        }

        let generation = next_generation();
        let mut capture = GlSurfaceCapture {
            generation,
            width,
            height,
            is_egl: false,
            has_native_fence: false,
            egl_dpy: ptr::null_mut(),
            slots,
            default_fb_props: None,
            seq: 0,
        };

        if failed || capture.slots.len() != SLOTS {
            close_fds(&export_fds);
            unsafe { capture.destroy(gl, Some(alloc)) };
            return None;
        }

        let mut planes = [DmabufPlane::default(); MAX_PLANES];
        planes[0] = surface_plane;
        let surface = DmabufSurface {
            generation,
            width,
            height,
            vk_format: 37,   // VK_FORMAT_R8G8B8A8_UNORM
            dxgi_format: 28, // DXGI_FORMAT_R8G8B8A8_UNORM
            color_space: frame_ring::COLOR_SPACE_SRGB,
            drm_modifier: DRM_FORMAT_MOD_LINEAR,
            plane_count: 1,
            slot_count: SLOTS as u8,
            planes,
            y_flip: true,
        };
        let send_res = client.send_msg(&DmabufMsg::Surface(surface), &export_fds);
        close_fds(&export_fds);
        if send_res.is_err() {
            unsafe { capture.destroy(gl, Some(alloc)) };
            return None;
        }
        Some(capture)
    }

    #[derive(Default)]
    struct GlCaptureResult {
        pace_ring: Option<Arc<PaceRing>>,
        skip_real_swap: bool,
    }

    unsafe fn capture_current_frame(
        ctx_key: usize,
        drawable_key: usize,
        width: u32,
        height: u32,
        egl_ctx_info: Option<(*mut c_void, *mut c_void)>,
    ) -> GlCaptureResult {
        if !gl_layer_enabled() || crate::vk_capture_active() {
            return GlCaptureResult::default();
        }
        if !(1..=MAX_DIMENSION).contains(&width) || !(1..=MAX_DIMENSION).contains(&height) {
            return GlCaptureResult::default();
        }
        let Some((sx0, sy0, sx1, sy1)) = upright_blit_rect(width, height) else {
            return GlCaptureResult::default();
        };

        let mut inner = gl_state().inner.lock();
        if !inner.client_attempted {
            inner.client_attempted = true;
            if let Some(mut c) = DmabufClient::connect() {
                c.wait_for_host_caps(Duration::from_millis(10));
                if !c.is_dead() {
                    inner.client = Some(c);
                }
            }
        }
        let Some(client) = inner.client.as_mut() else {
            return GlCaptureResult::default();
        };
        if client.is_dead() {
            return GlCaptureResult::default();
        }

        let prefer_egl = egl_ctx_info.is_some();
        if !inner.contexts.contains_key(&ctx_key) {
            if inner.contexts.len() >= 8 {
                return GlCaptureResult::default();
            }
            let Some(gl) = (unsafe { GlFuncs::load(prefer_egl) }) else {
                return GlCaptureResult::default();
            };
            inner.contexts.insert(
                ctx_key,
                GlContextEntry {
                    gl,
                    capture: None,
                    force_linear: false,
                    failed_dims: None,
                    last_drawable: None,
                    last_real_swap_size: None,
                    skipped_since_real: 0,
                },
            );
        }

        // Split borrows cleanly across `inner` fields.
        let GlInner {
            client,
            vk_alloc,
            vk_alloc_attempted,
            contexts,
            ..
        } = &mut *inner;
        let Some(client) = client.as_mut() else {
            return GlCaptureResult::default();
        };
        let Some(entry) = contexts.get_mut(&ctx_key) else {
            return GlCaptureResult::default();
        };
        on_drawable_change(
            &mut entry.last_drawable,
            drawable_key,
            &mut entry.last_real_swap_size,
            &mut entry.skipped_since_real,
            entry.capture.as_mut().map(|c| &mut c.default_fb_props),
        );
        let gl = entry.gl;

        // Drain host replies (`Release`, `SurfaceReject`, `PaceRing`) without blocking.
        let active_gen = entry.capture.as_ref().map(|c| c.generation);
        let mut rejected_linear = false;
        if client
            .try_recv_messages(
                |rel| {
                    if let Some(cap) = entry.capture.as_mut()
                        && rel.generation == cap.generation
                        && let Some(slot) = cap.slots.get_mut(usize::from(rel.slot))
                    {
                        slot.host_busy = false;
                    }
                },
                |rej| {
                    if active_gen == Some(rej.generation) && rej.force_linear {
                        rejected_linear = true;
                    }
                },
            )
            .is_err()
        {
            entry.skipped_since_real = 0;
            entry.last_real_swap_size = Some((width, height));
            return GlCaptureResult::default();
        }

        if rejected_linear {
            entry.force_linear = true;
            entry.failed_dims = None;
            if let Some(mut old) = entry.capture.take() {
                unsafe { old.destroy(&gl, vk_alloc.as_ref()) };
            }
        }

        let need_rebuild = match entry.capture.as_ref() {
            Some(c) => c.width != width || c.height != height,
            None => true,
        };
        if need_rebuild {
            if entry.failed_dims == Some((width, height)) {
                entry.skipped_since_real = 0;
                entry.last_real_swap_size = Some((width, height));
                return GlCaptureResult {
                    pace_ring: client.pace_ring(),
                    skip_real_swap: false,
                };
            }
            if let Some(mut old) = entry.capture.take() {
                unsafe { old.destroy(&gl, vk_alloc.as_ref()) };
            }
            let created = if let (Some((egl_dpy, egl_ctx)), Some(egl)) = (egl_ctx_info, egl_funcs())
                && !entry.force_linear
            {
                unsafe { create_egl_capture(&gl, egl, egl_dpy, egl_ctx, width, height, client) }
                    .or_else(|| unsafe {
                        create_vk_mem_capture(
                            &gl,
                            vk_alloc,
                            vk_alloc_attempted,
                            width,
                            height,
                            client,
                        )
                    })
            } else {
                unsafe {
                    create_vk_mem_capture(&gl, vk_alloc, vk_alloc_attempted, width, height, client)
                }
            };
            match created {
                Some(c) => {
                    entry.capture = Some(c);
                    entry.failed_dims = None;
                }
                None => {
                    entry.failed_dims = Some((width, height));
                    entry.skipped_since_real = 0;
                    entry.last_real_swap_size = Some((width, height));
                    return GlCaptureResult::default();
                }
            }
        }

        let Some(cap) = entry.capture.as_mut() else {
            entry.skipped_since_real = 0;
            entry.last_real_swap_size = Some((width, height));
            return GlCaptureResult::default();
        };
        let mut ready = [false; SLOTS];
        let count = cap.slots.len().min(SLOTS);
        for (i, r) in ready.iter_mut().take(count).enumerate() {
            *r = cap.is_slot_ready(&gl, i);
        }
        let Some(slot_idx) = select_free_slot(cap.seq, &ready[..count]) else {
            entry.skipped_since_real = 0;
            entry.last_real_swap_size = Some((width, height));
            return GlCaptureResult {
                pace_ring: client.pace_ring(),
                skip_real_swap: false,
            };
        };

        let slot_fbo = cap.slots[slot_idx].fbo;
        {
            let check_srgb = cap.default_fb_props.is_none_or(|(_, srgb)| srgb);
            let mut guard = unsafe { GlBlitStateGuard::enter(gl, check_srgb) };
            let is_double_buffered = match cap.default_fb_props {
                Some((double_buf, _)) => double_buf,
                None => {
                    let mut double_buf = 1i32;
                    if !gl.is_gles {
                        unsafe { (gl.get_integerv)(GL_DOUBLEBUFFER, &mut double_buf) };
                    }
                    let is_double = double_buf != 0;
                    let needs_srgb_disable = if gl.has_framebuffer_srgb
                        && let Some(get_att) = gl.get_framebuffer_attachment_parameteriv
                    {
                        let attachment = if gl.is_gles {
                            GL_BACK
                        } else if is_double {
                            GL_BACK_LEFT
                        } else {
                            GL_FRONT_LEFT
                        };
                        let mut encoding = 0i32;
                        unsafe {
                            get_att(
                                GL_READ_FRAMEBUFFER,
                                attachment,
                                GL_FRAMEBUFFER_ATTACHMENT_COLOR_ENCODING,
                                &mut encoding,
                            );
                        }
                        if encoding == 0 {
                            // Clear any error if an older driver rejected the query.
                            unsafe { (gl.get_error)() };
                        }
                        // Both `slot_fbo` (GL_RGBA8) and a linear default framebuffer have
                        // linear color encoding, where `GL_FRAMEBUFFER_SRGB` is a no-op.
                        encoding != GL_LINEAR
                    } else {
                        gl.has_framebuffer_srgb
                    };
                    cap.default_fb_props = Some((is_double, needs_srgb_disable));
                    is_double
                }
            };
            // Single-pass upright blit works for both MSAA resolves and non-MSAA backbuffers;
            // the host compositor performs the vertical flip in its shader (`y_flip = true`).
            unsafe {
                guard.set_read_buffer(if is_double_buffered {
                    GL_BACK
                } else {
                    GL_FRONT
                });
                (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, slot_fbo);
                (gl.blit_framebuffer)(
                    sx0,
                    sy0,
                    sx1,
                    sy1,
                    sx0,
                    sy0,
                    sx1,
                    sy1,
                    GL_COLOR_BUFFER_BIT,
                    GL_NEAREST as u32,
                );
            }
        }

        let slot = &mut cap.slots[slot_idx];
        let sync_outcome = if cap.is_egl
            && cap.has_native_fence
            && let Some(egl) = egl_funcs()
            && let (Some(create_sync), Some(destroy_sync), Some(dup_fd)) =
                (egl.create_sync, egl.destroy_sync, egl.dup_native_fence_fd)
        {
            let egl_sync =
                unsafe { create_sync(cap.egl_dpy, EGL_SYNC_NATIVE_FENCE_ANDROID, ptr::null()) };
            unsafe { (gl.flush)() };
            if !egl_sync.is_null() {
                let fd = unsafe { dup_fd(cap.egl_dpy, egl_sync) };
                unsafe { destroy_sync(cap.egl_dpy, egl_sync) };
                if fd != EGL_NO_NATIVE_FENCE_FD_ANDROID && fd >= 0 {
                    SyncRelayOutcome::SyncFd(fd)
                } else {
                    SyncRelayOutcome::Fallback
                }
            } else {
                SyncRelayOutcome::Fallback
            }
        } else if let SlotBacking::VkMem { sync_relay, .. } = &mut slot.backing
            && let Some(relay) = sync_relay.as_ref().copied()
            && let Some(signal_sem) = gl.signal_semaphore_ext
            && let Some(alloc) = vk_alloc.as_ref()
        {
            let dst_layout = GL_LAYOUT_GENERAL_EXT;
            let slot_tex = slot.tex;
            unsafe {
                signal_sem(relay.gl_sem, 0, ptr::null(), 1, &slot_tex, &dst_layout);
                (gl.flush)();
            }
            let outcome =
                unsafe { alloc.relay_sync_fd(relay.vk_gl_to_vk_sem, relay.vk_export_sem) };
            if outcome == SyncRelayOutcome::Fallback {
                *sync_relay = None;
                if let Some(del_sems) = gl.delete_semaphores_ext {
                    unsafe { del_sems(1, &relay.gl_sem) };
                }
                unsafe { alloc.free_sync_relay(relay.vk_gl_to_vk_sem, relay.vk_export_sem) };
            }
            outcome
        } else {
            SyncRelayOutcome::Fallback
        };

        let (sync_fd, slot_sync) = match sync_outcome {
            SyncRelayOutcome::SyncFd(fd) => (fd, GlSlotSync::SyncFd(fd)),
            SyncRelayOutcome::AlreadySignaled => (-1, GlSlotSync::Ready),
            SyncRelayOutcome::Fallback => {
                if let Some(fence_sync) = gl.fence_sync {
                    let s = unsafe { fence_sync(GL_SYNC_GPU_COMMANDS_COMPLETE, 0) };
                    // Flush once after inserting the fence so both the blit and the fence are
                    // submitted together without an extra driver flush round-trip.
                    unsafe { (gl.flush)() };
                    (
                        -1,
                        if !s.is_null() {
                            GlSlotSync::GlSync(s)
                        } else {
                            GlSlotSync::Ready
                        },
                    )
                } else {
                    unsafe { (gl.flush)() };
                    (-1, GlSlotSync::Ready)
                }
            }
        };
        slot.sync = slot_sync;

        let seq = cap.seq.wrapping_add(1);
        cap.seq = seq;
        let frame = DmabufFrame {
            generation: cap.generation,
            slot: slot_idx as u8,
            has_sync_fd: sync_fd >= 0,
            seq,
        };
        let send_fds = if sync_fd >= 0 { &[sync_fd][..] } else { &[] };
        let send_ok = client.send_msg(&DmabufMsg::Frame(frame), send_fds).is_ok();
        if send_ok {
            slot.host_busy = true;
        }
        let pace_ring = client.pace_ring();
        let (dmabuf_active, compositor_live, pace_active) =
            pace_ring.as_ref().map_or((false, false, false), |ring| {
                let h = ring.header();
                (
                    h.dmabuf_active(),
                    (h.flags.load(Ordering::Acquire) & FLAG_COMPOSITOR_LIVE) != 0,
                    h.pace_active(),
                )
            });
        let skip_real_swap = should_skip_real_swap(
            gl_skip_swap_enabled(),
            send_ok,
            crate::vk_capture_active(),
            dmabuf_active,
            compositor_live,
            pace_active,
            (width, height),
            entry.last_real_swap_size,
            entry.skipped_since_real,
        );
        if skip_real_swap {
            entry.skipped_since_real = entry.skipped_since_real.saturating_add(1);
        } else {
            entry.last_real_swap_size = Some((width, height));
            entry.skipped_since_real = 0;
        }
        GlCaptureResult {
            pace_ring,
            skip_real_swap,
        }
    }

    unsafe fn query_glx_size(
        dpy: *mut c_void,
        drawable: usize,
        glx: &GlxFuncs,
    ) -> Option<(u32, u32)> {
        if let Some(query) = glx.query_drawable {
            let mut w = 0u32;
            let mut h = 0u32;
            unsafe {
                query(dpy, drawable, GLX_WIDTH, &mut w);
                query(dpy, drawable, GLX_HEIGHT, &mut h);
            }
            if (1..=MAX_DIMENSION).contains(&w) && (1..=MAX_DIMENSION).contains(&h) {
                return Some((w, h));
            }
        }
        if let Some(x_geo) = glx.x_get_geometry {
            let mut root = 0usize;
            let mut x = 0i32;
            let mut y = 0i32;
            let mut w = 0u32;
            let mut h = 0u32;
            let mut bw = 0u32;
            let mut depth = 0u32;
            if unsafe {
                x_geo(
                    dpy, drawable, &mut root, &mut x, &mut y, &mut w, &mut h, &mut bw, &mut depth,
                )
            } != 0
                && (1..=MAX_DIMENSION).contains(&w)
                && (1..=MAX_DIMENSION).contains(&h)
            {
                return Some((w, h));
            }
        }
        let get_iv_p = resolve_gl_symbol(c"glGetIntegerv", false);
        if !get_iv_p.is_null() {
            let get_iv: PfnGlGetIntegerv = unsafe { std::mem::transmute(get_iv_p) };
            let mut vp = [0i32; 4];
            unsafe { get_iv(GL_VIEWPORT, vp.as_mut_ptr()) };
            if let (Ok(w), Ok(h)) = (u32::try_from(vp[2]), u32::try_from(vp[3]))
                && (1..=MAX_DIMENSION).contains(&w)
                && (1..=MAX_DIMENSION).contains(&h)
            {
                return Some((w, h));
            }
        }
        None
    }

    thread_local! {
        static IN_GL_SWAP: Cell<bool> = const { Cell::new(false) };
        static GLX_SIZE_CACHE: Cell<Option<GlxSizeCache>> = const { Cell::new(None) };
    }

    struct SwapGuard;
    impl Drop for SwapGuard {
        fn drop(&mut self) {
            IN_GL_SWAP.with(|f| f.set(false));
        }
    }

    // --- Exported C FFI hooks ------------------------------------------------------------

    ffi_fn! {
        /// # Safety
        /// Intercepts `glXSwapBuffers` when preloaded via `LD_PRELOAD`. Never panics across FFI.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn glXSwapBuffers(dpy: *mut c_void, drawable: usize) {
            unsafe {
                let outer = !IN_GL_SWAP.with(|f| f.replace(true));
                let _guard = outer.then_some(SwapGuard);
                let mut result = GlCaptureResult::default();
                if outer
                    && !dpy.is_null()
                    && drawable != 0
                    && gl_layer_enabled()
                    && !crate::vk_capture_active()
                    && let Some(glx) = glx_funcs()
                {
                    let ctx = (glx.get_current_context)();
                    if !ctx.is_null() {
                        let size = GLX_SIZE_CACHE.with(|cell| {
                            let mut cached = cell.get();
                            let s = GlxSizeCache::lookup_or_query(
                                &mut cached,
                                dpy as usize,
                                drawable,
                                || query_glx_size(dpy, drawable, glx),
                            );
                            cell.set(cached);
                            s
                        });
                        if let Some((w, h)) = size {
                            result = capture_current_frame(ctx as usize, drawable, w, h, None);
                        }
                    }
                }
                if !result.skip_real_swap
                    && let Some(real) = next_glx_swap()
                {
                    real(dpy, drawable);
                }
                if outer && let Some(ring) = result.pace_ring {
                    gl_state().pacer.lock().pace(&ring);
                }
            }
        }
    }

    ffi_fn! {
        /// # Safety
        /// Intercepts `glXGetProcAddress` so dynamically resolved `glXSwapBuffers` pointers route
        /// through PeerParty's capture hook when enabled.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn glXGetProcAddress(proc_name: *const c_char) -> *mut c_void {
            unsafe {
                if !proc_name.is_null()
                    && gl_layer_enabled()
                    && CStr::from_ptr(proc_name) == c"glXSwapBuffers"
                    && next_glx_swap().is_some()
                {
                    return glXSwapBuffers as *mut c_void;
                }
                next_glx_get_proc().map_or(ptr::null_mut(), |f| f(proc_name))
            }
        }
    }

    ffi_fn! {
        /// # Safety
        /// Intercepts `glXGetProcAddressARB` so dynamically resolved `glXSwapBuffers` pointers
        /// route through PeerParty's capture hook when enabled.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn glXGetProcAddressARB(proc_name: *const c_char) -> *mut c_void {
            unsafe {
                if !proc_name.is_null()
                    && gl_layer_enabled()
                    && CStr::from_ptr(proc_name) == c"glXSwapBuffers"
                    && next_glx_swap().is_some()
                {
                    return glXSwapBuffers as *mut c_void;
                }
                next_glx_get_proc_arb()
                    .or_else(next_glx_get_proc)
                    .map_or(ptr::null_mut(), |f| f(proc_name))
            }
        }
    }

    ffi_fn! {
        /// # Safety
        /// Intercepts `eglSwapBuffers` when preloaded via `LD_PRELOAD`. Never panics across FFI.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn eglSwapBuffers(dpy: *mut c_void, surface: *mut c_void) -> u32 {
            unsafe {
                let outer = !IN_GL_SWAP.with(|f| f.replace(true));
                let _guard = outer.then_some(SwapGuard);
                let mut result = GlCaptureResult::default();
                if outer
                    && !dpy.is_null()
                    && !surface.is_null()
                    && gl_layer_enabled()
                    && !crate::vk_capture_active()
                    && let Some(egl) = egl_funcs()
                {
                    let ctx = (egl.get_current_context)();
                    if !ctx.is_null() {
                        let mut w = 0i32;
                        let mut h = 0i32;
                        if (egl.query_surface)(dpy, surface, EGL_WIDTH, &mut w) == EGL_TRUE
                            && (egl.query_surface)(dpy, surface, EGL_HEIGHT, &mut h) == EGL_TRUE
                            && let (Ok(wu), Ok(hu)) = (u32::try_from(w), u32::try_from(h))
                        {
                            result = capture_current_frame(
                                ctx as usize,
                                surface as usize,
                                wu,
                                hu,
                                Some((dpy, ctx)),
                            );
                        }
                    }
                }
                let rc = if result.skip_real_swap {
                    EGL_TRUE
                } else {
                    next_egl_swap().map_or(0, |real| real(dpy, surface))
                };
                if outer && let Some(ring) = result.pace_ring {
                    gl_state().pacer.lock().pace(&ring);
                }
                rc
            }
        }
    }

    ffi_fn! {
        /// # Safety
        /// Intercepts `eglGetProcAddress` so dynamically resolved `eglSwapBuffers` pointers route
        /// through PeerParty's capture hook when enabled.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn eglGetProcAddress(proc_name: *const c_char) -> *mut c_void {
            unsafe {
                if !proc_name.is_null()
                    && gl_layer_enabled()
                    && CStr::from_ptr(proc_name) == c"eglSwapBuffers"
                    && next_egl_swap().is_some()
                {
                    return eglSwapBuffers as *mut c_void;
                }
                next_egl_get_proc().map_or(ptr::null_mut(), |f| f(proc_name))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gl_layer_env_gating_requires_socket_and_respects_opt_out() {
        assert!(!check_gl_enabled(None, None));
        assert!(!check_gl_enabled(None, Some("")));
        assert!(!check_gl_enabled(None, Some("   ")));
        assert!(check_gl_enabled(None, Some("/run/user/1000/pp.sock")));
        assert!(check_gl_enabled(Some("1"), Some("/run/user/1000/pp.sock")));
        assert!(check_gl_enabled(Some("on"), Some("/run/user/1000/pp.sock")));
        assert!(check_gl_enabled(
            Some("true"),
            Some("/run/user/1000/pp.sock")
        ));
        assert!(!check_gl_enabled(Some("0"), Some("/run/user/1000/pp.sock")));
        assert!(!check_gl_enabled(
            Some("off"),
            Some("/run/user/1000/pp.sock")
        ));
        assert!(!check_gl_enabled(
            Some("false"),
            Some("/run/user/1000/pp.sock")
        ));
        assert!(!check_gl_enabled(
            Some("no"),
            Some("/run/user/1000/pp.sock")
        ));
        assert!(!check_gl_enabled(
            Some(" OFF "),
            Some("/run/user/1000/pp.sock")
        ));
    }

    #[test]
    fn drm_fourcc_maps_supported_formats_and_rejects_unknown() {
        assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_ABGR8888), Some((37, 28)));
        assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_XBGR8888), Some((37, 28)));
        assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_ARGB8888), Some((44, 87)));
        assert_eq!(drm_fourcc_to_formats(DRM_FORMAT_XRGB8888), Some((44, 87)));
        assert_eq!(
            drm_fourcc_to_formats(DRM_FORMAT_ABGR2101010),
            Some((64, 24))
        );
        assert_eq!(
            drm_fourcc_to_formats(DRM_FORMAT_ABGR16161616F),
            Some((97, 10))
        );
        assert_eq!(drm_fourcc_to_formats(fourcc(b'N', b'V', b'1', b'2')), None);
        assert_eq!(drm_fourcc_to_formats(0), None);
    }

    #[test]
    fn upright_blit_rect_bounds_dimensions() {
        assert_eq!(upright_blit_rect(1280, 720), Some((0, 0, 1280, 720)));
        assert_eq!(upright_blit_rect(1, 1), Some((0, 0, 1, 1)));
        assert_eq!(upright_blit_rect(0, 720), None);
        assert_eq!(upright_blit_rect(1280, 0), None);
        assert_eq!(upright_blit_rect(MAX_DIMENSION + 1, 720), None);
        assert_eq!(upright_blit_rect(1280, MAX_DIMENSION + 1), None);
    }

    #[test]
    fn glx_size_cache_throttles_queries_and_invalidates_on_change() {
        let mut cache = None;
        let mut calls = 0u32;
        let mut cur_size = Some((1280, 720));

        // First frame queries immediately.
        assert_eq!(
            GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x100, || {
                calls += 1;
                cur_size
            }),
            Some((1280, 720))
        );
        assert_eq!(calls, 1);

        // Next `GLX_SIZE_REQUERY_INTERVAL - 1` frames on same (dpy, drawable) hit cache.
        for _ in 1..GLX_SIZE_REQUERY_INTERVAL {
            assert_eq!(
                GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x100, || {
                    calls += 1;
                    Some((1920, 1080))
                }),
                Some((1280, 720))
            );
        }
        assert_eq!(calls, 1);

        // Interval elapsed: re-queries and picks up resize.
        cur_size = Some((1920, 1080));
        assert_eq!(
            GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x100, || {
                calls += 1;
                cur_size
            }),
            Some((1920, 1080))
        );
        assert_eq!(calls, 2);

        // Switching drawable or display invalidates immediately.
        assert_eq!(
            GlxSizeCache::lookup_or_query(&mut cache, 0x10, 0x200, || {
                calls += 1;
                Some((800, 600))
            }),
            Some((800, 600))
        );
        assert_eq!(calls, 3);
        assert_eq!(
            GlxSizeCache::lookup_or_query(&mut cache, 0x20, 0x200, || {
                calls += 1;
                Some((640, 480))
            }),
            Some((640, 480))
        );
        assert_eq!(calls, 4);

        // Failed query clears the cache.
        assert_eq!(
            GlxSizeCache::lookup_or_query(&mut cache, 0x20, 0x300, || {
                calls += 1;
                None
            }),
            None
        );
        assert_eq!(cache, None);
        assert_eq!(calls, 5);
    }

    #[test]
    fn validate_exported_planes_enforces_modifier_and_stride_invariants() {
        // Valid linear single-plane export.
        let (pc, planes) =
            validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[0], &[5120], false).unwrap();
        assert_eq!(pc, 1);
        assert_eq!(
            planes[0],
            DmabufPlane {
                offset: 0,
                stride: 5120
            }
        );

        // Linear with >1 plane is rejected.
        assert_eq!(
            validate_exported_planes(2, DRM_FORMAT_MOD_LINEAR, &[0, 4096], &[5120, 256], true),
            None
        );

        // Non-linear modifier requires host modifier support.
        let tiled = 0x0200_0000_0000_0001u64;
        assert_eq!(
            validate_exported_planes(2, tiled, &[0, 4096], &[5120, 256], false),
            None
        );
        let (pc2, planes2) =
            validate_exported_planes(2, tiled, &[0, 4096], &[5120, 256], true).unwrap();
        assert_eq!(pc2, 2);
        assert_eq!(
            planes2[0],
            DmabufPlane {
                offset: 0,
                stride: 5120
            }
        );
        assert_eq!(
            planes2[1],
            DmabufPlane {
                offset: 4096,
                stride: 256
            }
        );

        // Zero/negative stride, negative offset, or out-of-range plane count rejected.
        assert_eq!(
            validate_exported_planes(0, DRM_FORMAT_MOD_LINEAR, &[0], &[5120], true),
            None
        );
        assert_eq!(
            validate_exported_planes((MAX_PLANES as i32) + 1, tiled, &[0; 5], &[5120; 5], true),
            None
        );
        assert_eq!(
            validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[-1], &[5120], true),
            None
        );
        assert_eq!(
            validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[0], &[0], true),
            None
        );
        assert_eq!(
            validate_exported_planes(1, DRM_FORMAT_MOD_LINEAR, &[0], &[-4], true),
            None
        );
    }

    #[test]
    fn ext_string_has_matches_exact_tokens_only() {
        let exts = "EGL_KHR_image_base EGL_MESA_image_dma_buf_export EGL_KHR_gl_texture_2D_image";
        assert!(ext_string_has(exts, "EGL_MESA_image_dma_buf_export"));
        assert!(ext_string_has(exts, "EGL_KHR_image_base"));
        assert!(!ext_string_has(exts, "EGL_MESA_image_dma_buf"));
        assert!(!ext_string_has(exts, ""));
    }

    #[test]
    fn select_free_slot_rotates_from_seq_and_handles_all_busy() {
        assert_eq!(select_free_slot(0, &[true, true, true]), Some(0));
        assert_eq!(select_free_slot(1, &[true, false, true]), Some(2));
        assert_eq!(select_free_slot(2, &[true, false, false]), Some(0));
        assert_eq!(select_free_slot(0, &[false, false, false]), None);
        assert_eq!(select_free_slot(0, &[]), None);
    }

    #[test]
    fn validate_export_query_bounds_plane_count_before_export() {
        assert_eq!(
            validate_export_query(1, DRM_FORMAT_MOD_LINEAR, false),
            Some(1)
        );
        assert_eq!(validate_export_query(0, DRM_FORMAT_MOD_LINEAR, true), None);
        assert_eq!(validate_export_query(-1, DRM_FORMAT_MOD_LINEAR, true), None);
        assert_eq!(
            validate_export_query((MAX_PLANES as i32) + 1, 0x0200_0000_0000_0001, true),
            None
        );
        assert_eq!(validate_export_query(2, DRM_FORMAT_MOD_LINEAR, true), None);
        assert_eq!(validate_export_query(2, 0x0200_0000_0000_0001, false), None);
        assert_eq!(
            validate_export_query(2, 0x0200_0000_0000_0001, true),
            Some(2)
        );
    }

    #[test]
    fn vk_capture_active_tracks_live_swapchain_refcount() {
        assert!(!crate::vk_capture_active());
        crate::inc_vk_capture_swapchains();
        assert!(crate::vk_capture_active());
        crate::inc_vk_capture_swapchains();
        crate::dec_vk_capture_swapchains(1);
        assert!(crate::vk_capture_active());
        crate::dec_vk_capture_swapchains(1);
        assert!(!crate::vk_capture_active());
        // Saturating decrement never underflows.
        crate::dec_vk_capture_swapchains(3);
        assert!(!crate::vk_capture_active());
    }

    #[test]
    fn gl_skip_swap_env_defaults_on_and_respects_opt_out() {
        assert!(check_gl_skip_swap(None));
        assert!(check_gl_skip_swap(Some("")));
        assert!(check_gl_skip_swap(Some("1")));
        assert!(check_gl_skip_swap(Some("on")));
        assert!(check_gl_skip_swap(Some("true")));
        assert!(check_gl_skip_swap(Some("yes")));
        assert!(!check_gl_skip_swap(Some("0")));
        assert!(!check_gl_skip_swap(Some("false")));
        assert!(!check_gl_skip_swap(Some("off")));
        assert!(!check_gl_skip_swap(Some("no")));
        assert!(!check_gl_skip_swap(Some(" OFF ")));
    }

    #[test]
    fn should_skip_real_swap_enforces_dmabuf_live_pacing_zink_resize_and_keepalive() {
        let dims = (1280, 720);
        // Steady-state captured frame with active DMA-BUF, live compositor, and pacer -> skip.
        assert!(should_skip_real_swap(
            true,
            true,
            false,
            true,
            true,
            true,
            dims,
            Some(dims),
            0
        ));
        // Opt-out env var -> do not skip.
        assert!(!should_skip_real_swap(
            false,
            true,
            false,
            true,
            true,
            true,
            dims,
            Some(dims),
            0
        ));
        // Frame was not captured/published this swap -> do not skip.
        assert!(!should_skip_real_swap(
            true,
            false,
            false,
            true,
            true,
            true,
            dims,
            Some(dims),
            0
        ));
        // Lower Vulkan layer (e.g. Zink) active -> do not skip.
        assert!(!should_skip_real_swap(
            true,
            true,
            true,
            true,
            true,
            true,
            dims,
            Some(dims),
            0
        ));
        // Host DMA-BUF surface not active yet -> do not skip.
        assert!(!should_skip_real_swap(
            true,
            true,
            false,
            false,
            true,
            true,
            dims,
            Some(dims),
            0
        ));
        // Compositor not live -> do not skip.
        assert!(!should_skip_real_swap(
            true,
            true,
            false,
            true,
            false,
            true,
            dims,
            Some(dims),
            0
        ));
        // FramePacer not active -> do not skip (prevents VSync'd games from spinning uncapped).
        assert!(!should_skip_real_swap(
            true,
            true,
            false,
            true,
            true,
            false,
            dims,
            Some(dims),
            0
        ));
        // First frame or resize -> force real swap so DRI3/Wayland reallocates backbuffer.
        assert!(!should_skip_real_swap(
            true, true, false, true, true, true, dims, None, 0
        ));
        assert!(!should_skip_real_swap(
            true,
            true,
            false,
            true,
            true,
            true,
            (1920, 1080),
            Some(dims),
            0
        ));
        assert!(!should_skip_real_swap(
            true,
            true,
            false,
            true,
            true,
            true,
            (0, 720),
            Some((0, 720)),
            0
        ));
        // Periodic keepalive: allow skipping frames 1..59, force real swap on 60th.
        assert!(should_skip_real_swap(
            true,
            true,
            false,
            true,
            true,
            true,
            dims,
            Some(dims),
            KEEPALIVE_SWAP_INTERVAL - 2
        ));
        assert!(!should_skip_real_swap(
            true,
            true,
            false,
            true,
            true,
            true,
            dims,
            Some(dims),
            KEEPALIVE_SWAP_INTERVAL - 1
        ));
    }

    #[test]
    fn on_drawable_change_invalidates_cached_fb_props_and_skip_state() {
        let mut last_drawable = None;
        let mut last_real_swap_size = Some((1280, 720));
        let mut skipped_since_real = 12;
        let mut fb_props = Some((false, true));

        // First binding to drawable 0x1001 invalidates initial state.
        assert!(on_drawable_change(
            &mut last_drawable,
            0x1001,
            &mut last_real_swap_size,
            &mut skipped_since_real,
            Some(&mut fb_props),
        ));
        assert_eq!(last_drawable, Some(0x1001));
        assert_eq!(last_real_swap_size, None);
        assert_eq!(skipped_since_real, 0);
        assert_eq!(fb_props, None);

        // Steady-state frames on the same drawable preserve cached props and skip counters.
        last_real_swap_size = Some((1280, 720));
        skipped_since_real = 5;
        fb_props = Some((true, true));
        assert!(!on_drawable_change(
            &mut last_drawable,
            0x1001,
            &mut last_real_swap_size,
            &mut skipped_since_real,
            Some(&mut fb_props),
        ));
        assert_eq!(last_real_swap_size, Some((1280, 720)));
        assert_eq!(skipped_since_real, 5);
        assert_eq!(fb_props, Some((true, true)));

        // Switching to a different drawable/surface (even at the same resolution) forces
        // re-querying GL_DOUBLEBUFFER/sRGB encoding and a real first swap.
        assert!(on_drawable_change(
            &mut last_drawable,
            0x2002,
            &mut last_real_swap_size,
            &mut skipped_since_real,
            Some(&mut fb_props),
        ));
        assert_eq!(last_drawable, Some(0x2002));
        assert_eq!(last_real_swap_size, None);
        assert_eq!(skipped_since_real, 0);
        assert_eq!(fb_props, None);
        assert!(!should_skip_real_swap(
            true,
            true,
            false,
            true,
            true,
            true,
            (1280, 720),
            last_real_swap_size,
            skipped_since_real,
        ));
    }

    #[test]
    fn has_gl_semaphore_fd_exts_requires_both_exact_extensions() {
        assert!(has_gl_semaphore_fd_exts(
            "GL_EXT_memory_object GL_EXT_semaphore GL_EXT_semaphore_fd GL_ARB_sync"
        ));
        assert!(!has_gl_semaphore_fd_exts(
            "GL_EXT_semaphore GL_EXT_semaphore_win32"
        ));
        assert!(!has_gl_semaphore_fd_exts("GL_EXT_semaphore_fd"));
        assert!(!has_gl_semaphore_fd_exts(
            "GL_EXT_semaphore_fd_extra GL_EXT_semaphore"
        ));
        assert!(!has_gl_semaphore_fd_exts(""));
    }

    #[test]
    fn vk_supports_sync_relay_requires_extension_and_both_exportable_handle_types() {
        let exp = crate::vk::VK_EXTERNAL_SEMAPHORE_FEATURE_EXPORTABLE_BIT;
        assert!(vk_supports_sync_relay(true, exp, exp));
        assert!(vk_supports_sync_relay(true, exp | 0x2, exp | 0x2));
        assert!(!vk_supports_sync_relay(false, exp, exp));
        assert!(!vk_supports_sync_relay(true, 0, exp));
        assert!(!vk_supports_sync_relay(true, exp, 0));
        assert!(!vk_supports_sync_relay(true, 0x2, exp));
    }

    #[test]
    fn classify_sync_fd_export_distinguishes_live_fd_already_signaled_and_error() {
        assert_eq!(
            classify_sync_fd_export(crate::vk::VK_SUCCESS, 17),
            SyncRelayOutcome::SyncFd(17)
        );
        assert_eq!(
            classify_sync_fd_export(crate::vk::VK_SUCCESS, 0),
            SyncRelayOutcome::SyncFd(0)
        );
        assert_eq!(
            classify_sync_fd_export(crate::vk::VK_SUCCESS, -1),
            SyncRelayOutcome::AlreadySignaled
        );
        assert_eq!(
            classify_sync_fd_export(crate::vk::VK_ERROR_INITIALIZATION_FAILED, 17),
            SyncRelayOutcome::Fallback
        );
        assert_eq!(
            classify_sync_fd_export(crate::vk::VK_ERROR_INITIALIZATION_FAILED, -1),
            SyncRelayOutcome::Fallback
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn glx_sync_relay_submits_two_semaphore_handoff_and_cleans_up() {
        use std::ffi::{c_int, c_void};
        use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};

        use crate::vk;

        static NEXT_SEM: AtomicU64 = AtomicU64::new(100);
        static CREATED_HANDLE_TYPES: [AtomicU32; 2] = [AtomicU32::new(0), AtomicU32::new(0)];
        static CREATED_COUNT: AtomicU32 = AtomicU32::new(0);
        static DESTROYED_COUNT: AtomicU32 = AtomicU32::new(0);
        static WAIT_IDLE_BEFORE_DESTROY: AtomicBool = AtomicBool::new(false);
        static WAIT_IDLE_CALLED: AtomicBool = AtomicBool::new(false);
        static LAST_WAIT_SEM: AtomicU64 = AtomicU64::new(0);
        static LAST_SIGNAL_SEM: AtomicU64 = AtomicU64::new(0);
        static LAST_WAIT_STAGE: AtomicU32 = AtomicU32::new(0);
        static LAST_CMD_BUF_COUNT: AtomicU32 = AtomicU32::new(99);
        static SUBMIT_RC: AtomicI32 = AtomicI32::new(vk::VK_SUCCESS);
        static GET_FD_RC: AtomicI32 = AtomicI32::new(vk::VK_SUCCESS);
        static EXPORT_SYNC_FD: AtomicI32 = AtomicI32::new(42);

        unsafe extern "C" fn mock_create_sem(
            _: vk::VkDevice,
            info: *const vk::VkSemaphoreCreateInfo,
            _: *const c_void,
            out: *mut vk::VkSemaphore,
        ) -> vk::VkResult {
            let idx = CREATED_COUNT.fetch_add(1, Ordering::SeqCst) as usize;
            let p_next = unsafe { (*info).p_next }.cast::<vk::VkExportSemaphoreCreateInfo>();
            if !p_next.is_null() && idx < CREATED_HANDLE_TYPES.len() {
                CREATED_HANDLE_TYPES[idx]
                    .store(unsafe { (*p_next).handle_types }, Ordering::SeqCst);
            }
            unsafe { *out = NEXT_SEM.fetch_add(1, Ordering::SeqCst) };
            vk::VK_SUCCESS
        }

        unsafe extern "C" fn mock_destroy_sem(
            _: vk::VkDevice,
            _: vk::VkSemaphore,
            _: *const c_void,
        ) {
            if WAIT_IDLE_CALLED.load(Ordering::SeqCst) {
                WAIT_IDLE_BEFORE_DESTROY.store(true, Ordering::SeqCst);
            }
            DESTROYED_COUNT.fetch_add(1, Ordering::SeqCst);
        }

        unsafe extern "C" fn mock_get_sem_fd(
            _: vk::VkDevice,
            info: *const vk::VkSemaphoreGetFdInfoKHR,
            out_fd: *mut c_int,
        ) -> vk::VkResult {
            let handle_type = unsafe { (*info).handle_type };
            if handle_type == vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT {
                unsafe { *out_fd = 11 };
                vk::VK_SUCCESS
            } else {
                let rc = GET_FD_RC.load(Ordering::SeqCst);
                if rc == vk::VK_SUCCESS {
                    unsafe { *out_fd = EXPORT_SYNC_FD.load(Ordering::SeqCst) };
                }
                rc
            }
        }

        unsafe extern "C" fn mock_queue_submit(
            _: vk::VkQueue,
            count: u32,
            submits: *const vk::VkSubmitInfo,
            _: vk::VkFence,
        ) -> vk::VkResult {
            assert_eq!(count, 1);
            let s = unsafe { &*submits };
            LAST_CMD_BUF_COUNT.store(s.command_buffer_count, Ordering::SeqCst);
            LAST_WAIT_SEM.store(unsafe { *s.p_wait_semaphores }, Ordering::SeqCst);
            LAST_WAIT_STAGE.store(unsafe { *s.p_wait_dst_stage_mask }, Ordering::SeqCst);
            LAST_SIGNAL_SEM.store(unsafe { *s.p_signal_semaphores }, Ordering::SeqCst);
            SUBMIT_RC.load(Ordering::SeqCst)
        }

        unsafe extern "C" fn mock_wait_idle(_: vk::VkDevice) -> vk::VkResult {
            WAIT_IDLE_CALLED.store(true, Ordering::SeqCst);
            vk::VK_SUCCESS
        }

        unsafe extern "C" fn noop_destroy_inst(_: vk::VkInstance, _: *const c_void) {}
        unsafe extern "C" fn noop_destroy_dev(_: vk::VkDevice, _: *const c_void) {}
        unsafe extern "C" fn noop_create_img(
            _: vk::VkDevice,
            _: *const vk::VkImageCreateInfo,
            _: *const c_void,
            _: *mut vk::VkImage,
        ) -> vk::VkResult {
            vk::VK_ERROR_INITIALIZATION_FAILED
        }
        unsafe extern "C" fn noop_destroy_img(_: vk::VkDevice, _: vk::VkImage, _: *const c_void) {}
        unsafe extern "C" fn noop_get_reqs(
            _: vk::VkDevice,
            _: vk::VkImage,
            _: *mut vk::VkMemoryRequirements,
        ) {
        }
        unsafe extern "C" fn noop_get_layout(
            _: vk::VkDevice,
            _: vk::VkImage,
            _: *const vk::VkImageSubresource,
            _: *mut vk::VkSubresourceLayout,
        ) {
        }
        unsafe extern "C" fn noop_alloc_mem(
            _: vk::VkDevice,
            _: *const vk::VkMemoryAllocateInfo,
            _: *const c_void,
            _: *mut vk::VkDeviceMemory,
        ) -> vk::VkResult {
            vk::VK_ERROR_INITIALIZATION_FAILED
        }
        unsafe extern "C" fn noop_free_mem(
            _: vk::VkDevice,
            _: vk::VkDeviceMemory,
            _: *const c_void,
        ) {
        }
        unsafe extern "C" fn noop_bind_mem(
            _: vk::VkDevice,
            _: vk::VkImage,
            _: vk::VkDeviceMemory,
            _: vk::VkDeviceSize,
        ) -> vk::VkResult {
            vk::VK_ERROR_INITIALIZATION_FAILED
        }
        unsafe extern "C" fn noop_get_mem_fd(
            _: vk::VkDevice,
            _: *const vk::VkMemoryGetFdInfoKHR,
            _: *mut c_int,
        ) -> vk::VkResult {
            vk::VK_ERROR_INITIALIZATION_FAILED
        }

        let alloc = imp::GlxVkAllocator::new_for_test(
            mock_queue_submit,
            mock_create_sem,
            mock_destroy_sem,
            mock_get_sem_fd,
            mock_wait_idle,
            noop_destroy_inst,
            noop_destroy_dev,
            noop_create_img,
            noop_destroy_img,
            noop_get_reqs,
            noop_get_layout,
            noop_alloc_mem,
            noop_free_mem,
            noop_bind_mem,
            noop_get_mem_fd,
        );

        assert!(alloc.supports_sync_relay());
        let (gl_to_vk, export_sem, opaque_fd) = unsafe { alloc.create_sync_relay() }.unwrap();
        assert_eq!(gl_to_vk, 100);
        assert_eq!(export_sem, 101);
        assert_eq!(opaque_fd, 11);
        assert_eq!(
            CREATED_HANDLE_TYPES[0].load(Ordering::SeqCst),
            vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT
        );
        assert_eq!(
            CREATED_HANDLE_TYPES[1].load(Ordering::SeqCst),
            vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT
        );

        // Live sync_fd export via 0-command-buffer queue submit.
        assert_eq!(
            unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
            SyncRelayOutcome::SyncFd(42)
        );
        assert_eq!(LAST_CMD_BUF_COUNT.load(Ordering::SeqCst), 0);
        assert_eq!(LAST_WAIT_SEM.load(Ordering::SeqCst), gl_to_vk);
        assert_eq!(
            LAST_WAIT_STAGE.load(Ordering::SeqCst),
            vk::VK_PIPELINE_STAGE_ALL_COMMANDS_BIT
        );
        assert_eq!(LAST_SIGNAL_SEM.load(Ordering::SeqCst), export_sem);

        // Already-signaled (-1) sync_fd export.
        EXPORT_SYNC_FD.store(-1, Ordering::SeqCst);
        assert_eq!(
            unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
            SyncRelayOutcome::AlreadySignaled
        );

        // Export error falls back cleanly.
        GET_FD_RC.store(vk::VK_ERROR_INITIALIZATION_FAILED, Ordering::SeqCst);
        assert_eq!(
            unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
            SyncRelayOutcome::Fallback
        );

        // Submit error falls back cleanly.
        GET_FD_RC.store(vk::VK_SUCCESS, Ordering::SeqCst);
        SUBMIT_RC.store(vk::VK_ERROR_INITIALIZATION_FAILED, Ordering::SeqCst);
        assert_eq!(
            unsafe { alloc.relay_sync_fd(gl_to_vk, export_sem) },
            SyncRelayOutcome::Fallback
        );

        // Cleanup waits idle before destroying both semaphores.
        unsafe { alloc.free_sync_relay(gl_to_vk, export_sem) };
        assert!(WAIT_IDLE_BEFORE_DESTROY.load(Ordering::SeqCst));
        assert_eq!(DESTROYED_COUNT.load(Ordering::SeqCst), 2);
    }
}

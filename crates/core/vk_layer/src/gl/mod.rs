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

use peerparty_protocol::env;
use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufPlane, MAX_DIMENSION, MAX_PLANES,
};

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

#[derive(Clone, Copy, Debug)]
pub(crate) struct SwapSkipFrame {
    pub(crate) skip_enabled: bool,
    pub(crate) captured_this_frame: bool,
    pub(crate) vk_capture_active: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SwapSkipHost {
    pub(crate) dmabuf_active: bool,
    pub(crate) compositor_live: bool,
    pub(crate) pace_active: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SwapSkipState {
    pub(crate) size: (u32, u32),
    pub(crate) last_real_swap_size: Option<(u32, u32)>,
    pub(crate) skipped_since_real: u32,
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
pub(crate) fn should_skip_real_swap(
    frame: SwapSkipFrame,
    host: SwapSkipHost,
    state: SwapSkipState,
) -> bool {
    if !frame.skip_enabled
        || !frame.captured_this_frame
        || frame.vk_capture_active
        || !host.dmabuf_active
        || !host.compositor_live
        || !host.pace_active
    {
        return false;
    }
    if state.size.0 == 0 || state.size.1 == 0 || state.last_real_swap_size != Some(state.size) {
        return false;
    }
    state.skipped_since_real.saturating_add(1) < KEEPALIVE_SWAP_INTERVAL
}

/// Cached properties of the default framebuffer, queried once per drawable/surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DefaultFbProps {
    pub is_double_buffered: bool,
    pub needs_srgb_disable: bool,
    /// True when the default framebuffer's `GL_READ_BUFFER` already matches the expected
    /// buffer (`GL_BACK`/`GL_BACK_LEFT` for double-buffered, `GL_FRONT`/`GL_FRONT_LEFT`
    /// for single-buffered), allowing `glBlitNamedFramebuffer` without querying or
    /// mutating framebuffer bindings or `GL_READ_BUFFER`.
    pub default_read_buf_ok: bool,
}

/// Returns `true` when `read_buf` matches the default read buffer for a default
/// framebuffer with the given double-buffering mode.
pub(crate) fn is_default_read_buffer(read_buf: i32, is_double_buffered: bool) -> bool {
    const FRONT_LEFT: i32 = 0x0400;
    const BACK_LEFT: i32 = 0x0402;
    const FRONT: i32 = 0x0404;
    const BACK: i32 = 0x0405;
    if is_double_buffered {
        read_buf == BACK || read_buf == BACK_LEFT
    } else {
        read_buf == FRONT || read_buf == FRONT_LEFT
    }
}

/// Parses a desktop OpenGL `GL_VERSION` string (e.g. `"4.5 (Core Profile) Mesa 24.1"`)
/// and returns `true` when its `(major, minor)` version is at least `(want_major, want_minor)`.
/// Returns `false` for OpenGL ES or malformed version strings.
pub(crate) fn gl_version_at_least(version: &str, want_major: u32, want_minor: u32) -> bool {
    let token = version.split_ascii_whitespace().next().unwrap_or("");
    let mut parts = token.split('.');
    let (Some(maj), Some(min)) = (
        parts.next().and_then(|s| s.parse::<u32>().ok()),
        parts.next().and_then(|s| s.parse::<u32>().ok()),
    ) else {
        return false;
    };
    (maj, min) >= (want_major, want_minor)
}

/// Tracks drawable/surface changes on a GL context entry. Returns `true` when the
/// drawable changed, invalidating cached default-framebuffer properties and forcing a
/// real swap on the new drawable's first frame.
pub(crate) fn on_drawable_change(
    last_drawable: &mut Option<usize>,
    drawable_key: usize,
    last_real_swap_size: &mut Option<(u32, u32)>,
    skipped_since_real: &mut u32,
    default_fb_props: Option<&mut Option<DefaultFbProps>>,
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
#[cfg(test)]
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
pub(crate) mod imp;

#[cfg(test)]
mod tests;

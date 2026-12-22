//! OpenGL capture slot management, blit state guard, and per-frame capture loop.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::RawFd;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, SLOTS};
use peerparty_vk_proto::dmabuf::{DmabufFrame, DmabufMsg, MAX_DIMENSION};

use crate::capture::{poll_sync_fd_signaled, should_upgrade_on_host_caps};
use crate::ipc::DmabufClient;
use crate::pace::{FramePacer, PaceRing};
use crate::sync::Mutex;
use crate::vk;

use super::super::{
    DefaultFbProps, SyncRelayOutcome, is_default_read_buffer, on_drawable_change, select_free_slot,
    should_skip_real_swap, upright_blit_rect,
};
use super::export::{create_egl_capture, create_vk_mem_capture};
use super::symbols::{GlFuncs, egl_funcs};
use super::sys::*;
use super::vk_alloc::GlxVkAllocator;
use super::{gl_layer_enabled, gl_skip_swap_enabled};

#[path = "capture_ops.rs"]
mod ops;

pub(super) use ops::capture_current_frame;

// --- RAII OpenGL state guard ---------------------------------------------------------

struct GlBlitStateGuard {
    gl: GlFuncs,
    use_dsa: bool,
    prev_read_fbo: i32,
    prev_draw_fbo: i32,
    prev_read_buf: i32,
    changed_read_buf: bool,
    prev_scissor: bool,
    prev_srgb: bool,
}

impl GlBlitStateGuard {
    /// Direct State Access fast path (`glBlitNamedFramebuffer`): skips querying and
    /// mutating `GL_READ_FRAMEBUFFER_BINDING`, `GL_DRAW_FRAMEBUFFER_BINDING`, and
    /// `GL_READ_BUFFER`, cutting per-frame synchronous `glthread` round-trips down to
    /// `GL_SCISSOR_TEST` (and `GL_FRAMEBUFFER_SRGB` only when the default framebuffer
    /// is sRGB-encoded).
    unsafe fn enter_dsa(gl: GlFuncs, check_srgb: bool) -> Self {
        // SAFETY: Caller guarantees an active GL context.
        let prev_scissor = unsafe { (gl.is_enabled)(GL_SCISSOR_TEST) } != 0;
        let prev_srgb = check_srgb
            && gl.has_framebuffer_srgb
            // SAFETY: Caller guarantees an active GL context.
            && unsafe { (gl.is_enabled)(GL_FRAMEBUFFER_SRGB) } != 0;
        // SAFETY: Disabling scissor/sRGB for the duration of the blit; restored in `Drop`.
        unsafe {
            if prev_scissor {
                (gl.disable)(GL_SCISSOR_TEST);
            }
            if prev_srgb {
                (gl.disable)(GL_FRAMEBUFFER_SRGB);
            }
        }
        Self {
            gl,
            use_dsa: true,
            prev_read_fbo: -1,
            prev_draw_fbo: -1,
            prev_read_buf: -1,
            changed_read_buf: false,
            prev_scissor,
            prev_srgb,
        }
    }

    unsafe fn enter(gl: GlFuncs, check_srgb: bool, skip_read_buf_query: bool) -> Self {
        let mut prev_read_fbo = 0i32;
        let mut prev_draw_fbo = 0i32;
        let mut prev_read_buf = -1i32;
        // Batch all state queries back-to-back BEFORE issuing any mutating GL calls
        // (`glBindFramebuffer`, `glDisable`) so Mesa `glthread` drains at most once
        // in the common `prev_read_fbo == 0` path instead of stalling multiple times.
        // SAFETY: Caller guarantees an active GL context; all out-parameters are valid locals.
        unsafe {
            (gl.get_integerv)(GL_READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (gl.get_integerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
            if !skip_read_buf_query && prev_read_fbo == 0 {
                (gl.get_integerv)(GL_READ_BUFFER, &mut prev_read_buf);
            }
        }
        // SAFETY: Caller guarantees an active GL context.
        let prev_scissor = unsafe { (gl.is_enabled)(GL_SCISSOR_TEST) } != 0;
        let prev_srgb = check_srgb
            && gl.has_framebuffer_srgb
            // SAFETY: Caller guarantees an active GL context.
            && unsafe { (gl.is_enabled)(GL_FRAMEBUFFER_SRGB) } != 0;

        // SAFETY: Temporarily modifying GL state on the active context; restored in `Drop`.
        unsafe {
            if prev_read_fbo != 0 {
                (gl.bind_framebuffer)(GL_READ_FRAMEBUFFER, 0);
                if !skip_read_buf_query {
                    (gl.get_integerv)(GL_READ_BUFFER, &mut prev_read_buf);
                }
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
            use_dsa: false,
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
            // SAFETY: Caller guarantees an active GL context; restored in `Drop`.
            unsafe { (self.gl.read_buffer)(buf) };
            self.changed_read_buf = true;
        }
    }
}

impl Drop for GlBlitStateGuard {
    fn drop(&mut self) {
        // SAFETY: Guard is dropped on the same active GL context where it was entered.
        unsafe {
            if self.prev_srgb {
                (self.gl.enable)(GL_FRAMEBUFFER_SRGB);
            }
            if self.prev_scissor {
                (self.gl.enable)(GL_SCISSOR_TEST);
            }
            if !self.use_dsa {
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
}

// --- Capture slot & context state ----------------------------------------------------

pub(super) enum GlSlotSync {
    Ready,
    GlSync(*mut c_void),
    SyncFd(RawFd),
}

#[derive(Clone, Copy)]
pub(super) struct GlxSyncRelay {
    pub(super) gl_sem: u32,
    pub(super) vk_gl_to_vk_sem: vk::VkSemaphore,
    pub(super) vk_export_sem: vk::VkSemaphore,
}

pub(super) enum SlotBacking {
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

pub(super) struct GlSlot {
    pub(super) tex: u32,
    pub(super) fbo: u32,
    pub(super) backing: SlotBacking,
    pub(super) sync: GlSlotSync,
    pub(super) host_busy: bool,
}

pub(super) struct GlSurfaceCapture {
    pub(super) generation: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) is_egl: bool,
    pub(super) has_native_fence: bool,
    pub(super) negotiated_with_caps: bool,
    pub(super) egl_dpy: *mut c_void,
    pub(super) slots: Vec<GlSlot>,
    /// Cached default-framebuffer properties, queried once on first blit for this surface.
    pub(super) default_fb_props: Option<DefaultFbProps>,
    pub(super) seq: u32,
}

// SAFETY: Raw GL/EGL pointers are only accessed while holding `GlState::inner` on the owning context's thread.
unsafe impl Send for GlSurfaceCapture {}

impl GlSurfaceCapture {
    pub(super) unsafe fn destroy(&mut self, gl: &GlFuncs, vk_alloc: Option<&GlxVkAllocator>) {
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
            // SAFETY: Waiting for headless Vulkan queue idle before destroying relay semaphores.
            unsafe { alloc.wait_idle_for_relay() };
        }
        for slot in self.slots.drain(..) {
            match slot.sync {
                GlSlotSync::Ready => {}
                GlSlotSync::GlSync(s) => {
                    if !s.is_null()
                        && let Some(del) = gl.delete_sync
                    {
                        // SAFETY: `s` is a live GL sync object on the current context.
                        unsafe { del(s) };
                    }
                }
                GlSlotSync::SyncFd(fd) => {
                    if fd >= 0 {
                        // SAFETY: `fd` is owned by this slot and closed once.
                        unsafe { libc::close(fd) };
                    }
                }
            }
            if slot.fbo != 0 {
                // SAFETY: `slot.fbo` belongs to this capture on the current GL context.
                unsafe { (gl.delete_framebuffers)(1, &slot.fbo) };
            }
            if slot.tex != 0 {
                // SAFETY: `slot.tex` belongs to this capture on the current GL context.
                unsafe { (gl.delete_textures)(1, &slot.tex) };
            }
            match slot.backing {
                SlotBacking::Egl { egl_dpy, egl_image } => {
                    if !egl_image.is_null()
                        && let Some(destroy_img) = egl.and_then(|e| e.destroy_image)
                    {
                        // SAFETY: `egl_image` was created on `egl_dpy`.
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
                            // SAFETY: `relay.gl_sem` is a live GL semaphore object.
                            unsafe { del_sems(1, &relay.gl_sem) };
                        }
                        if let Some(alloc) = vk_alloc {
                            // SAFETY: Queue was drained above before freeing relay semaphores.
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
                        // SAFETY: `gl_mem_obj` is a live GL memory object.
                        unsafe { del_mem(1, &gl_mem_obj) };
                    }
                    if let Some(alloc) = vk_alloc {
                        // SAFETY: `vk_image` and `vk_memory` belong to `alloc`.
                        unsafe { alloc.free_slot(vk_image, vk_memory) };
                    }
                }
            }
        }
    }

    /// Releases all non-GL resources (`SyncFd`, `EGLImage`, headless Vulkan
    /// images/memory/semaphores) when the owning GL context is being destroyed and may
    /// not be current on the calling thread.
    pub(super) unsafe fn destroy_external_only(&mut self, vk_alloc: Option<&GlxVkAllocator>) {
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
            // SAFETY: Waiting for headless Vulkan queue idle before freeing relay semaphores.
            unsafe { alloc.wait_idle_for_relay() };
        }
        for slot in self.slots.drain(..) {
            if let GlSlotSync::SyncFd(fd) = slot.sync
                && fd >= 0
            {
                // SAFETY: `fd` is owned by this slot and closed once.
                unsafe { libc::close(fd) };
            }
            match slot.backing {
                SlotBacking::Egl { egl_dpy, egl_image } => {
                    if !egl_image.is_null()
                        && let Some(destroy_img) = egl.and_then(|e| e.destroy_image)
                    {
                        // SAFETY: `egl_image` was created on `egl_dpy`.
                        unsafe { destroy_img(egl_dpy, egl_image) };
                    }
                }
                SlotBacking::VkMem {
                    vk_image,
                    vk_memory,
                    sync_relay,
                    ..
                } => {
                    if let Some(relay) = sync_relay
                        && let Some(alloc) = vk_alloc
                    {
                        // SAFETY: Queue was drained above before freeing relay semaphores.
                        unsafe {
                            alloc.free_sync_relay_no_wait(
                                relay.vk_gl_to_vk_sem,
                                relay.vk_export_sem,
                            );
                        }
                    }
                    if let Some(alloc) = vk_alloc {
                        // SAFETY: `vk_image` and `vk_memory` belong to `alloc`.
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
                // SAFETY: `s` is a valid GL sync object on the active context.
                let status = unsafe { wait(s, 0, 0) };
                if status == GL_ALREADY_SIGNALED || status == GL_CONDITION_SATISFIED {
                    if let Some(del) = gl.delete_sync {
                        // SAFETY: Signaled sync object is deleted once.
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
                // SAFETY: Signaled sync fd is owned by this slot and closed once.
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
    pending_linear_rebuild: bool,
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

// SAFETY: `GlInner` is only accessed while holding `GlState::inner`.
unsafe impl Send for GlInner {}

pub(super) struct GlState {
    inner: Mutex<GlInner>,
    pub(super) pacer: Mutex<FramePacer>,
}

static GL_STATE: OnceLock<GlState> = OnceLock::new();
static NEXT_GL_GENERATION: AtomicU32 = AtomicU32::new(1);

pub(super) fn gl_state() -> &'static GlState {
    GL_STATE.get_or_init(|| GlState {
        inner: Mutex::new(GlInner {
            client: None,
            client_attempted: false,
            vk_alloc: None,
            vk_alloc_attempted: false,
            contexts: HashMap::new(),
        }),
        pacer: Mutex::new(FramePacer::default()),
    })
}

pub(super) fn next_generation() -> u32 {
    loop {
        let cur = NEXT_GL_GENERATION.fetch_add(1, Ordering::Relaxed);
        if cur != 0 {
            return cur;
        }
    }
}

#[derive(Default)]
pub(super) struct GlCaptureResult {
    pub(super) pace_ring: Option<Arc<PaceRing>>,
    pub(super) skip_real_swap: bool,
}

#[inline]
fn reset_swap_skip(entry: &mut GlContextEntry, size: (u32, u32)) {
    entry.skipped_since_real = 0;
    entry.last_real_swap_size = Some(size);
}

pub(super) fn take_context_capture(ctx_key: usize) -> Option<GlSurfaceCapture> {
    let mut inner = gl_state().inner.lock();
    inner
        .contexts
        .remove(&ctx_key)
        .and_then(|entry| entry.capture)
}

pub(super) unsafe fn destroy_detached_capture(mut cap: GlSurfaceCapture) {
    let inner = gl_state().inner.lock();
    // SAFETY: Caller detached `cap` on context destruction; only external non-GL resources are freed.
    unsafe { cap.destroy_external_only(inner.vk_alloc.as_ref()) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destroy_external_only_closes_sync_fds_without_gl_calls() {
        let mut pipe_fds = [-1 as libc::c_int; 2];
        // SAFETY: `pipe_fds` is a valid 2-element array for `pipe(2)`.
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let sync_fd = pipe_fds[0];
        let write_end = pipe_fds[1];

        let mut cap = GlSurfaceCapture {
            generation: 1,
            width: 640,
            height: 480,
            is_egl: false,
            has_native_fence: false,
            negotiated_with_caps: true,
            egl_dpy: ptr::null_mut(),
            slots: vec![GlSlot {
                tex: 7,
                fbo: 8,
                backing: SlotBacking::VkMem {
                    gl_mem_obj: 9,
                    vk_image: 0,
                    vk_memory: 0,
                    sync_relay: None,
                },
                sync: GlSlotSync::SyncFd(sync_fd),
                host_busy: false,
            }],
            default_fb_props: None,
            seq: 0,
        };

        // SAFETY: Test capture has no live Vulkan allocator; closes `sync_fd` only.
        unsafe { cap.destroy_external_only(None) };
        assert!(cap.slots.is_empty());
        // SAFETY: Verifying `sync_fd` was closed.
        assert_eq!(unsafe { libc::fcntl(sync_fd, libc::F_GETFD) }, -1);
        // SAFETY: Closing write end of test pipe once.
        unsafe { libc::close(write_end) };
    }
}

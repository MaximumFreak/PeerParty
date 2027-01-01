//! OpenGL capture slot management, blit state guard, and per-frame capture loop.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::fd::RawFd;
use std::ptr;
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use peerparty_protocol::frame_ring::{FLAG_COMPOSITOR_LIVE, SLOTS};
use peerparty_vk_proto::dmabuf::{DmabufFrame, DmabufMsg, MAX_DIMENSION};

use crate::capture::should_upgrade_on_host_caps;
use crate::ipc::DmabufClient;
use crate::pace::{FramePacer, PaceRing};
use crate::sync::Mutex;

use super::super::{
    DefaultFbProps, SyncRelayOutcome, is_default_read_buffer, on_drawable_change, select_free_slot,
    should_skip_real_swap, upright_blit_rect,
};
use super::export::{create_egl_capture, create_vk_mem_capture};
#[cfg(test)]
use super::surface::GlSlot;
use super::surface::{GlSlotSync, GlSurfaceCapture, SlotBacking};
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

// --- Capture context state -----------------------------------------------------------

struct GlContextEntry {
    gl: GlFuncs,
    capture: Option<GlSurfaceCapture>,
    force_linear: bool,
    pending_linear_rebuild: bool,
    failed_dims: Option<(u32, u32)>,
    last_drawable: Option<usize>,
    last_real_swap_size: Option<(u32, u32)>,
    skipped_since_real: u32,
    last_upgrade_caps: Option<Arc<peerparty_vk_proto::dmabuf::DmabufHostCaps>>,
}

struct GlInner {
    client: Option<DmabufClient>,
    client_attempted: bool,
    vk_alloc: Option<Arc<Mutex<GlxVkAllocator>>>,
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
    let vk_alloc = {
        let inner = gl_state().inner.lock();
        inner.vk_alloc.clone()
    };
    let alloc_guard = vk_alloc.as_deref().map(Mutex::lock);
    // SAFETY: Caller detached `cap` on context destruction; only external non-GL resources are
    // freed, and `gl_state().inner` is released before `vkDeviceWaitIdle`.
    unsafe { cap.destroy_external_only(alloc_guard.as_deref()) };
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

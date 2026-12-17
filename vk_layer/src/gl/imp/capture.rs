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
        let prev_scissor = unsafe { (gl.is_enabled)(GL_SCISSOR_TEST) } != 0;
        let prev_srgb = check_srgb
            && gl.has_framebuffer_srgb
            && unsafe { (gl.is_enabled)(GL_FRAMEBUFFER_SRGB) } != 0;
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
        unsafe {
            (gl.get_integerv)(GL_READ_FRAMEBUFFER_BINDING, &mut prev_read_fbo);
            (gl.get_integerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
            if !skip_read_buf_query && prev_read_fbo == 0 {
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
            unsafe { alloc.wait_idle_for_relay() };
        }
        for slot in self.slots.drain(..) {
            if let GlSlotSync::SyncFd(fd) = slot.sync
                && fd >= 0
            {
                unsafe { libc::close(fd) };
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
                    vk_image,
                    vk_memory,
                    sync_relay,
                    ..
                } => {
                    if let Some(relay) = sync_relay
                        && let Some(alloc) = vk_alloc
                    {
                        unsafe {
                            alloc.free_sync_relay_no_wait(
                                relay.vk_gl_to_vk_sem,
                                relay.vk_export_sem,
                            );
                        }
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

/// Connects the shared `DmabufClient` on first use and ensures a `GlContextEntry`
/// exists for `ctx_key` (capped at 8 contexts), returning split mutable borrows across
/// `GlInner` or `None` if capture cannot proceed.
unsafe fn ensure_client_and_context(
    inner: &mut GlInner,
    ctx_key: usize,
    prefer_egl: bool,
) -> Option<(
    &mut DmabufClient,
    &mut Option<GlxVkAllocator>,
    &mut bool,
    &mut HashMap<usize, GlContextEntry>,
)> {
    if !inner.client_attempted {
        inner.client_attempted = true;
        if let Some(mut c) = DmabufClient::connect() {
            c.wait_for_host_caps(Duration::from_millis(10));
            if !c.is_dead() {
                inner.client = Some(c);
            }
        }
    }
    if inner.client.as_ref().is_none_or(DmabufClient::is_dead) {
        return None;
    }
    if !inner.contexts.contains_key(&ctx_key) {
        if inner.contexts.len() >= 8 {
            return None;
        }
        let gl = unsafe { GlFuncs::load(prefer_egl) }?;
        inner.contexts.insert(
            ctx_key,
            GlContextEntry {
                gl,
                capture: None,
                force_linear: false,
                pending_linear_rebuild: false,
                failed_dims: None,
                last_drawable: None,
                last_real_swap_size: None,
                skipped_since_real: 0,
            },
        );
    }
    let GlInner {
        client,
        vk_alloc,
        vk_alloc_attempted,
        contexts,
        ..
    } = inner;
    let client = client.as_mut()?;
    Some((client, vk_alloc, vk_alloc_attempted, contexts))
}

/// Drains non-blocking host replies (`Release`, `SurfaceReject`, `PaceRing`) and
/// dispatches them across every tracked GL context so replies for sibling contexts are
/// never dropped. Only tears down `current_ctx`'s capture inline (since only its GL
/// context is current on this thread); rejected sibling contexts are marked
/// `pending_linear_rebuild` to tear down and rebuild safely on their own next frame.
/// Returns `false` if the host socket failed.
unsafe fn drain_host_messages(
    client: &mut DmabufClient,
    contexts: &mut HashMap<usize, GlContextEntry>,
    current_ctx: usize,
    vk_alloc: Option<&GlxVkAllocator>,
) -> bool {
    let mut releases = Vec::new();
    let mut rejects = Vec::new();
    if client
        .try_recv_messages(|rel| releases.push(rel), |rej| rejects.push(rej))
        .is_err()
    {
        return false;
    }
    for rel in releases {
        for ctx_entry in contexts.values_mut() {
            if let Some(cap) = ctx_entry.capture.as_mut()
                && rel.generation == cap.generation
                && let Some(slot) = cap.slots.get_mut(usize::from(rel.slot))
            {
                slot.host_busy = false;
            }
        }
    }
    let mut rejected_current = false;
    for rej in rejects {
        if rej.force_linear {
            for (&key, ctx_entry) in contexts.iter_mut() {
                if ctx_entry
                    .capture
                    .as_ref()
                    .is_some_and(|c| c.generation == rej.generation)
                {
                    ctx_entry.force_linear = true;
                    ctx_entry.failed_dims = None;
                    ctx_entry.pending_linear_rebuild = true;
                    if key == current_ctx {
                        rejected_current = true;
                    }
                }
            }
        }
    }
    if rejected_current && let Some(entry) = contexts.get_mut(&current_ctx) {
        entry.pending_linear_rebuild = false;
        let gl = entry.gl;
        if let Some(mut old) = entry.capture.take() {
            unsafe { old.destroy(&gl, vk_alloc) };
        }
    }
    true
}

/// Ensures `entry.capture` matches `(width, height)` and the latest host modifier
/// capabilities, rebuilding via EGL or Vulkan external-memory export when needed.
/// Returns `Err(result)` when capture creation is suppressed or failed for these dims.
unsafe fn ensure_surface_capture<'a>(
    entry: &'a mut GlContextEntry,
    client: &mut DmabufClient,
    vk_alloc: &mut Option<GlxVkAllocator>,
    vk_alloc_attempted: &mut bool,
    size: (u32, u32),
    egl_ctx_info: Option<(*mut c_void, *mut c_void)>,
) -> Result<&'a mut GlSurfaceCapture, GlCaptureResult> {
    let (width, height) = size;
    let gl = entry.gl;
    let upgrade_tiled = entry.capture.as_ref().is_some_and(|c| {
        !c.is_egl
            && should_upgrade_on_host_caps(
                c.negotiated_with_caps,
                vk_alloc
                    .as_ref()
                    .is_some_and(GlxVkAllocator::supports_drm_modifiers),
                entry.force_linear,
                vk_alloc.as_ref().and_then(GlxVkAllocator::local_modifiers),
                client.host_caps(),
                37,
            )
    });
    let need_rebuild = entry.pending_linear_rebuild
        || upgrade_tiled
        || entry
            .capture
            .as_ref()
            .is_none_or(|c| c.width != width || c.height != height);
    if need_rebuild {
        entry.pending_linear_rebuild = false;
        if entry.failed_dims == Some(size) {
            reset_swap_skip(entry, size);
            return Err(GlCaptureResult {
                pace_ring: client.pace_ring(),
                skip_real_swap: false,
            });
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
                        entry.force_linear,
                        client,
                    )
                })
        } else {
            unsafe {
                create_vk_mem_capture(
                    &gl,
                    vk_alloc,
                    vk_alloc_attempted,
                    width,
                    height,
                    entry.force_linear,
                    client,
                )
            }
        };
        match created {
            Some(c) => {
                entry.capture = Some(c);
                entry.failed_dims = None;
            }
            None => {
                entry.failed_dims = Some(size);
                reset_swap_skip(entry, size);
                return Err(GlCaptureResult::default());
            }
        }
    }
    if entry.capture.is_none() {
        reset_swap_skip(entry, size);
        return Err(GlCaptureResult::default());
    }
    entry.capture.as_mut().ok_or_else(GlCaptureResult::default)
}

/// Queries the default framebuffer's double-buffering, sRGB encoding, and read-buffer
/// state once per drawable so subsequent frames can use the DSA fast path.
unsafe fn query_default_fb_props(gl: GlFuncs, prev_read_buf: i32) -> DefaultFbProps {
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
    DefaultFbProps {
        is_double_buffered: is_double,
        needs_srgb_disable,
        default_read_buf_ok: is_default_read_buffer(prev_read_buf, is_double),
    }
}

/// Blits the default framebuffer upright into `slot_fbo`, preserving all caller GL state
/// via `GlBlitStateGuard` and using DSA (`glBlitNamedFramebuffer`) once default-FB
/// properties have been verified.
unsafe fn blit_backbuffer_to_slot(
    gl: GlFuncs,
    cap: &mut GlSurfaceCapture,
    slot_fbo: u32,
    rect: (i32, i32, i32, i32),
) {
    let (sx0, sy0, sx1, sy1) = rect;
    if let Some(props) = cap.default_fb_props
        && props.default_read_buf_ok
        && let Some(blit_named) = gl.blit_named_framebuffer
    {
        // DSA fast path: avoids querying/mutating READ/DRAW_FRAMEBUFFER_BINDING and
        // GL_READ_BUFFER on every frame.
        let _guard = unsafe { GlBlitStateGuard::enter_dsa(gl, props.needs_srgb_disable) };
        unsafe {
            blit_named(
                0,
                slot_fbo,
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
        return;
    }

    let check_srgb = cap.default_fb_props.is_none_or(|p| p.needs_srgb_disable);
    let skip_read_buf = cap.default_fb_props.is_some_and(|p| p.default_read_buf_ok);
    let mut guard = unsafe { GlBlitStateGuard::enter(gl, check_srgb, skip_read_buf) };
    let props = *cap
        .default_fb_props
        .get_or_insert_with(|| unsafe { query_default_fb_props(gl, guard.prev_read_buf) });
    // Single-pass upright blit works for both MSAA resolves and non-MSAA backbuffers;
    // the host compositor performs the vertical flip in its shader (`y_flip = true`).
    unsafe {
        if !skip_read_buf {
            guard.set_read_buffer(if props.is_double_buffered {
                GL_BACK
            } else {
                GL_FRONT
            });
        }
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

/// Exports a GPU completion sync handle for the blitted slot in priority order:
/// EGL native fence FD -> GLX/Vulkan semaphore relay -> `glFenceSync` + single `glFlush`.
unsafe fn export_slot_sync(
    gl: GlFuncs,
    cap: &mut GlSurfaceCapture,
    slot_idx: usize,
    vk_alloc: Option<&GlxVkAllocator>,
) -> (RawFd, GlSlotSync) {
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
        && let Some(alloc) = vk_alloc
    {
        let dst_layout = GL_LAYOUT_GENERAL_EXT;
        let slot_tex = slot.tex;
        unsafe {
            signal_sem(relay.gl_sem, 0, ptr::null(), 1, &slot_tex, &dst_layout);
            (gl.flush)();
        }
        let outcome = unsafe { alloc.relay_sync_fd(relay.vk_gl_to_vk_sem, relay.vk_export_sem) };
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

    match sync_outcome {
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
    }
}

/// Publishes the captured slot to the host compositor over `client`, updates swap-skip
/// tracking, and returns the pace ring and whether the real `SwapBuffers` can be skipped.
fn publish_frame_and_decide_swap_skip(
    client: &mut DmabufClient,
    entry: &mut GlContextEntry,
    slot_idx: usize,
    sync_fd: RawFd,
    size: (u32, u32),
) -> GlCaptureResult {
    let Some(cap) = entry.capture.as_mut() else {
        reset_swap_skip(entry, size);
        return GlCaptureResult::default();
    };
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
        cap.slots[slot_idx].host_busy = true;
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
        size,
        entry.last_real_swap_size,
        entry.skipped_since_real,
    );
    if skip_real_swap {
        entry.skipped_since_real = entry.skipped_since_real.saturating_add(1);
    } else {
        reset_swap_skip(entry, size);
    }
    GlCaptureResult {
        pace_ring,
        skip_real_swap,
    }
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
    unsafe { cap.destroy_external_only(inner.vk_alloc.as_ref()) };
}

pub(super) unsafe fn capture_current_frame(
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
    let Some(rect) = upright_blit_rect(width, height) else {
        return GlCaptureResult::default();
    };
    let size = (width, height);

    let mut inner = gl_state().inner.lock();
    let Some((client, vk_alloc, vk_alloc_attempted, contexts)) =
        (unsafe { ensure_client_and_context(&mut inner, ctx_key, egl_ctx_info.is_some()) })
    else {
        return GlCaptureResult::default();
    };

    if !unsafe { drain_host_messages(client, contexts, ctx_key, vk_alloc.as_ref()) } {
        if let Some(entry) = contexts.get_mut(&ctx_key) {
            reset_swap_skip(entry, size);
        }
        return GlCaptureResult::default();
    }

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

    let cap = match unsafe {
        ensure_surface_capture(
            entry,
            client,
            vk_alloc,
            vk_alloc_attempted,
            size,
            egl_ctx_info,
        )
    } {
        Ok(cap) => cap,
        Err(res) => return res,
    };

    let mut ready = [false; SLOTS];
    let count = cap.slots.len().min(SLOTS);
    for (i, r) in ready.iter_mut().take(count).enumerate() {
        *r = cap.is_slot_ready(&gl, i);
    }
    let Some(slot_idx) = select_free_slot(cap.seq, &ready[..count]) else {
        reset_swap_skip(entry, size);
        return GlCaptureResult {
            pace_ring: client.pace_ring(),
            skip_real_swap: false,
        };
    };

    let slot_fbo = cap.slots[slot_idx].fbo;
    unsafe { blit_backbuffer_to_slot(gl, cap, slot_fbo, rect) };
    let (sync_fd, slot_sync) = unsafe { export_slot_sync(gl, cap, slot_idx, vk_alloc.as_ref()) };
    cap.slots[slot_idx].sync = slot_sync;

    publish_frame_and_decide_swap_skip(client, entry, slot_idx, sync_fd, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn destroy_external_only_closes_sync_fds_without_gl_calls() {
        let mut pipe_fds = [-1 as libc::c_int; 2];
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

        unsafe { cap.destroy_external_only(None) };
        assert!(cap.slots.is_empty());
        assert_eq!(unsafe { libc::fcntl(sync_fd, libc::F_GETFD) }, -1);
        unsafe { libc::close(write_end) };
    }
}

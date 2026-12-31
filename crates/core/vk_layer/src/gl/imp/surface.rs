//! OpenGL capture slot types, surface container, and monotonic generation counter.

use std::ffi::c_void;
use std::os::fd::RawFd;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::capture::poll_sync_fd_signaled;
use crate::vk;

use super::super::DefaultFbProps;
use super::symbols::{GlFuncs, egl_funcs};
use super::sys::*;
use super::vk_alloc::GlxVkAllocator;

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
        // SAFETY: Caller guarantees the owning GL context is current.
        unsafe { self.destroy_inner(Some(gl), vk_alloc) };
    }

    /// Releases all non-GL resources (`SyncFd`, `EGLImage`, headless Vulkan
    /// images/memory/semaphores) when the owning GL context is being destroyed and may
    /// not be current on the calling thread.
    pub(super) unsafe fn destroy_external_only(&mut self, vk_alloc: Option<&GlxVkAllocator>) {
        // SAFETY: Only non-GL resources are destroyed when `gl` is `None`.
        unsafe { self.destroy_inner(None, vk_alloc) };
    }

    unsafe fn destroy_inner(&mut self, gl: Option<&GlFuncs>, vk_alloc: Option<&GlxVkAllocator>) {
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
                    if let Some(gl) = gl
                        && !s.is_null()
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
            if let Some(gl) = gl {
                if slot.fbo != 0 {
                    // SAFETY: `slot.fbo` belongs to this capture on the current GL context.
                    unsafe { (gl.delete_framebuffers)(1, &slot.fbo) };
                }
                if slot.tex != 0 {
                    // SAFETY: `slot.tex` belongs to this capture on the current GL context.
                    unsafe { (gl.delete_textures)(1, &slot.tex) };
                }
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
                        if let Some(gl) = gl
                            && relay.gl_sem != 0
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
                    if let Some(gl) = gl
                        && gl_mem_obj != 0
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

    pub(super) fn is_slot_ready(&mut self, gl: &GlFuncs, idx: usize) -> bool {
        let Some(slot) = self.slots.get_mut(idx) else {
            return false;
        };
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
                    if let Some(del) = gl.delete_sync {
                        // SAFETY: `s` is a valid non-null GL sync object owned by this slot.
                        unsafe { del(s) };
                    }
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

static NEXT_GL_GENERATION: AtomicU32 = AtomicU32::new(1);

pub(super) fn next_generation() -> u32 {
    loop {
        let cur = NEXT_GL_GENERATION.fetch_add(1, Ordering::Relaxed);
        if cur != 0 {
            return cur;
        }
    }
}

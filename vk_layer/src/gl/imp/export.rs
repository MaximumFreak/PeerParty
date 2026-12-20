//! EGL DMA-BUF and Vulkan external-memory export paths for OpenGL capture slots.

use std::ffi::{CStr, c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;

use peerparty_protocol::frame_ring::{self, SLOTS};
use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_LINEAR, DmabufMsg, DmabufPlane, DmabufSurface, MAX_PLANES,
};

use crate::capture::{close_fds, negotiate_modifiers};
use crate::ipc::DmabufClient;

use super::super::{
    drm_fourcc_to_formats, ext_string_has, validate_export_query, validate_exported_planes,
};
use super::capture::{
    GlSlot, GlSlotSync, GlSurfaceCapture, GlxSyncRelay, SlotBacking, next_generation,
};
use super::symbols::{EglFuncs, GlFuncs};
use super::sys::*;
use super::vk_alloc::GlxVkAllocator;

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
    for (i, &fd) in fds[..plane_count].iter().enumerate().skip(1) {
        if !fds[..i].contains(&fd) {
            unsafe { libc::close(fd) };
        }
    }
    Some(fds[0])
}

pub(super) unsafe fn create_egl_capture(
    gl: &GlFuncs,
    egl: &EglFuncs,
    egl_dpy: *mut c_void,
    egl_ctx: *mut c_void,
    width: u32,
    height: u32,
    client: &mut DmabufClient,
) -> Option<GlSurfaceCapture> {
    let gl_width = i32::try_from(width).ok()?;
    let gl_height = i32::try_from(height).ok()?;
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
                gl_width,
                gl_height,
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
        if unsafe { (gl.check_framebuffer_status)(GL_DRAW_FRAMEBUFFER) } != GL_FRAMEBUFFER_COMPLETE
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
        negotiated_with_caps: true,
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

type VkMemSlotBuild = (
    Vec<GlSlot>,
    Vec<RawFd>,
    u64,
    usize,
    [DmabufPlane; MAX_PLANES],
);

#[allow(clippy::too_many_arguments)]
unsafe fn build_vk_mem_slots(
    gl: &GlFuncs,
    alloc: &GlxVkAllocator,
    create_mem_objs: PfnGlCreateMemoryObjectsExt,
    delete_mem_objs: PfnGlDeleteMemoryObjectsExt,
    mem_obj_param: PfnGlMemoryObjectParameterivExt,
    import_mem_fd: PfnGlImportMemoryFdExt,
    tex_storage_mem: PfnGlTexStorageMem2DExt,
    width: u32,
    height: u32,
    want_sync_relay: bool,
    negotiated_modifiers: &[(u64, u32)],
) -> Option<VkMemSlotBuild> {
    let gl_width = i32::try_from(width).ok()?;
    let gl_height = i32::try_from(height).ok()?;
    let mut slots = Vec::with_capacity(SLOTS);
    let mut export_fds = Vec::with_capacity(SLOTS);
    let mut surface_modifier = DRM_FORMAT_MOD_LINEAR;
    let mut surface_plane_count = 1usize;
    let mut surface_planes = [DmabufPlane::default(); MAX_PLANES];
    let mut failed = false;

    for _ in 0..SLOTS {
        let Some(allocated) = (unsafe { alloc.alloc_slot(width, height, negotiated_modifiers) })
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
            import_mem_fd(
                mem_obj,
                allocated.alloc_size,
                GL_HANDLE_TYPE_OPAQUE_FD_EXT,
                allocated.opaque_fd,
            );
        }
        if unsafe { (gl.get_error)() } != 0 {
            unsafe {
                libc::close(allocated.opaque_fd);
                libc::close(allocated.dmabuf_fd);
                delete_mem_objs(1, &mem_obj);
                alloc.free_slot(allocated.image, allocated.memory);
            }
            failed = true;
            break;
        }

        let gl_tiling = if allocated.optimal_tiling {
            GL_OPTIMAL_TILING_EXT
        } else {
            GL_LINEAR_TILING_EXT
        };
        unsafe {
            (gl.gen_textures)(1, &mut tex);
            (gl.bind_texture)(GL_TEXTURE_2D, tex);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_TILING_EXT, gl_tiling);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_S, GL_CLAMP_TO_EDGE);
            (gl.tex_parameteri)(GL_TEXTURE_2D, GL_TEXTURE_WRAP_T, GL_CLAMP_TO_EDGE);
            tex_storage_mem(
                GL_TEXTURE_2D,
                1,
                GL_RGBA8 as u32,
                gl_width,
                gl_height,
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
        let layout_matches = slots.is_empty()
            || (allocated.drm_modifier == surface_modifier
                && allocated.plane_count == surface_plane_count
                && allocated.planes == surface_planes);
        if !complete || !layout_matches {
            unsafe {
                libc::close(allocated.dmabuf_fd);
                (gl.delete_framebuffers)(1, &fbo);
                (gl.delete_textures)(1, &tex);
                delete_mem_objs(1, &mem_obj);
                alloc.free_slot(allocated.image, allocated.memory);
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
            surface_modifier = allocated.drm_modifier;
            surface_plane_count = allocated.plane_count;
            surface_planes = allocated.planes;
        }
        slots.push(GlSlot {
            tex,
            fbo,
            backing: SlotBacking::VkMem {
                gl_mem_obj: mem_obj,
                vk_image: allocated.image,
                vk_memory: allocated.memory,
                sync_relay,
            },
            sync: GlSlotSync::Ready,
            host_busy: false,
        });
        export_fds.push(allocated.dmabuf_fd);
    }

    if failed || slots.len() != SLOTS {
        close_fds(&export_fds);
        let mut partial = GlSurfaceCapture {
            generation: 0,
            width,
            height,
            is_egl: false,
            has_native_fence: false,
            negotiated_with_caps: false,
            egl_dpy: ptr::null_mut(),
            slots,
            default_fb_props: None,
            seq: 0,
        };
        unsafe { partial.destroy(gl, Some(alloc)) };
        return None;
    }

    Some((
        slots,
        export_fds,
        surface_modifier,
        surface_plane_count,
        surface_planes,
    ))
}

pub(super) unsafe fn create_vk_mem_capture(
    gl: &GlFuncs,
    vk_alloc: &mut Option<GlxVkAllocator>,
    vk_alloc_attempted: &mut bool,
    width: u32,
    height: u32,
    force_linear: bool,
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
    let negotiated = negotiate_modifiers(
        alloc.local_modifiers(),
        client.host_caps(),
        37,
        force_linear,
    );
    let negotiated_with_caps =
        force_linear || !alloc.supports_drm_modifiers() || client.host_caps().is_some();

    let mut prev_tex = 0i32;
    let mut prev_draw_fbo = 0i32;
    unsafe {
        (gl.get_integerv)(GL_TEXTURE_BINDING_2D, &mut prev_tex);
        (gl.get_integerv)(GL_DRAW_FRAMEBUFFER_BINDING, &mut prev_draw_fbo);
    }

    // Try negotiated DRM format modifiers (`GL_OPTIMAL_TILING_EXT`) first when both host
    // and headless Vulkan device support them, falling back cleanly to linear.
    let built = if !negotiated.is_empty() {
        unsafe {
            build_vk_mem_slots(
                gl,
                alloc,
                create_mem_objs,
                delete_mem_objs,
                mem_obj_param,
                import_mem_fd,
                tex_storage_mem,
                width,
                height,
                want_sync_relay,
                &negotiated,
            )
        }
        .or_else(|| unsafe {
            build_vk_mem_slots(
                gl,
                alloc,
                create_mem_objs,
                delete_mem_objs,
                mem_obj_param,
                import_mem_fd,
                tex_storage_mem,
                width,
                height,
                want_sync_relay,
                &[],
            )
        })
    } else {
        unsafe {
            build_vk_mem_slots(
                gl,
                alloc,
                create_mem_objs,
                delete_mem_objs,
                mem_obj_param,
                import_mem_fd,
                tex_storage_mem,
                width,
                height,
                want_sync_relay,
                &[],
            )
        }
    };

    unsafe {
        (gl.bind_texture)(GL_TEXTURE_2D, prev_tex.max(0) as u32);
        (gl.bind_framebuffer)(GL_DRAW_FRAMEBUFFER, prev_draw_fbo.max(0) as u32);
    }

    let (slots, export_fds, surface_modifier, surface_plane_count, surface_planes) = built?;

    let generation = next_generation();
    let mut capture = GlSurfaceCapture {
        generation,
        width,
        height,
        is_egl: false,
        has_native_fence: false,
        negotiated_with_caps,
        egl_dpy: ptr::null_mut(),
        slots,
        default_fb_props: None,
        seq: 0,
    };

    let surface = DmabufSurface {
        generation,
        width,
        height,
        vk_format: 37,   // VK_FORMAT_R8G8B8A8_UNORM
        dxgi_format: 28, // DXGI_FORMAT_R8G8B8A8_UNORM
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
        unsafe { capture.destroy(gl, Some(alloc)) };
        return None;
    }
    Some(capture)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapse_single_bo_fds_preserves_primary_when_planes_share_numeric_fd() {
        let mut pipe_fds = [-1 as c_int; 2];
        assert_eq!(unsafe { libc::pipe(pipe_fds.as_mut_ptr()) }, 0);
        let fd0 = pipe_fds[0];
        let write_end = pipe_fds[1];
        let dup_fd = unsafe { libc::dup(fd0) };
        assert!(dup_fd >= 0);

        // Same numeric fd repeated across planes must not close fd0.
        let collapsed = unsafe { collapse_single_bo_fds(&[fd0, fd0], 2) };
        assert_eq!(collapsed, Some(fd0));
        assert_ne!(unsafe { libc::fcntl(fd0, libc::F_GETFD) }, -1);

        // Distinct dup fd repeated in later planes closes dup_fd once and keeps fd0 open.
        let collapsed = unsafe { collapse_single_bo_fds(&[fd0, dup_fd, dup_fd], 3) };
        assert_eq!(collapsed, Some(fd0));
        assert_ne!(unsafe { libc::fcntl(fd0, libc::F_GETFD) }, -1);
        assert_eq!(unsafe { libc::fcntl(dup_fd, libc::F_GETFD) }, -1);

        close_fds(&[fd0, write_end]);
    }
}

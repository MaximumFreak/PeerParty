//! DMA-BUF image, memory, plane, and sync-object allocation helpers for `capture.rs`.

use std::ffi::{c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;

use peerparty_protocol::frame_ring::SLOTS;
use peerparty_vk_proto::dmabuf::{DRM_FORMAT_MOD_LINEAR, DmabufPlane, MAX_PLANES};

use crate::vk;

use super::{
    CaptureFuncs, DmabufImageSpec, ExportedSlotResources, ExportedSlotSet, close_fds,
    destroy_exported_slot, find_memory_type,
};

fn build_dmabuf_image_create_info(
    p_next: *const c_void,
    spec: &DmabufImageSpec<'_>,
    tiling: u32,
) -> vk::VkImageCreateInfo {
    let (q_count, q_ptr) = if spec.sharing_mode == vk::VK_SHARING_MODE_CONCURRENT {
        (
            spec.queue_families.len() as u32,
            spec.queue_families.as_ptr(),
        )
    } else {
        (0, ptr::null())
    };
    vk::VkImageCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
        p_next,
        flags: spec.flags,
        image_type: vk::VK_IMAGE_TYPE_2D,
        format: spec.vk_format,
        extent: vk::VkExtent3D {
            width: spec.width,
            height: spec.height,
            depth: 1,
        },
        mip_levels: 1,
        array_layers: 1,
        samples: vk::VK_SAMPLE_COUNT_1_BIT,
        tiling,
        usage: spec.usage,
        sharing_mode: spec.sharing_mode,
        queue_family_index_count: q_count,
        p_queue_family_indices: q_ptr,
        initial_layout: vk::VK_IMAGE_LAYOUT_UNDEFINED,
    }
}

struct SlotCleanup<'a> {
    device: vk::VkDevice,
    funcs: &'a CaptureFuncs,
    image: vk::VkImage,
    memory: vk::VkDeviceMemory,
    done_semaphore: vk::VkSemaphore,
    export_fence: vk::VkFence,
    dmabuf_fd: c_int,
}

impl Drop for SlotCleanup<'_> {
    fn drop(&mut self) {
        // SAFETY: Any non-zero Vulkan handle or non-negative fd still held here is owned
        // exclusively by this cleanup guard on the failure path.
        unsafe {
            if self.dmabuf_fd >= 0 {
                libc::close(self.dmabuf_fd);
            }
            if self.export_fence != 0 {
                (self.funcs.destroy_fence)(self.device, self.export_fence, ptr::null());
            }
            if self.done_semaphore != 0 {
                (self.funcs.destroy_semaphore)(self.device, self.done_semaphore, ptr::null());
            }
            if self.image != 0 {
                (self.funcs.destroy_image)(self.device, self.image, ptr::null());
            }
            if self.memory != 0 {
                (self.funcs.free_memory)(self.device, self.memory, ptr::null());
            }
        }
    }
}

unsafe fn create_dmabuf_image(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    spec: &DmabufImageSpec<'_>,
    can_drm_mod: bool,
    mod_candidates: &[u64],
) -> Option<(vk::VkImage, bool)> {
    let linear_mod = DRM_FORMAT_MOD_LINEAR;
    let mut image: vk::VkImage = 0;
    let mut used_drm_mod = false;

    let format_list_info =
        (!spec.view_formats.is_empty()).then_some(vk::VkImageFormatListCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_FORMAT_LIST_CREATE_INFO,
            p_next: ptr::null(),
            view_format_count: spec.view_formats.len() as u32,
            p_view_formats: spec.view_formats.as_ptr(),
        });
    let format_list_ptr = format_list_info.as_ref().map_or(ptr::null(), |f| {
        (f as *const vk::VkImageFormatListCreateInfo).cast::<c_void>()
    });

    if can_drm_mod {
        let (mod_ptr, mod_count) = if !mod_candidates.is_empty() {
            (mod_candidates.as_ptr(), mod_candidates.len() as u32)
        } else {
            (&linear_mod as *const u64, 1u32)
        };
        let mod_list = vk::VkImageDrmFormatModifierListCreateInfoEXT {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
            p_next: format_list_ptr,
            drm_format_modifier_count: mod_count,
            p_drm_format_modifiers: mod_ptr,
        };
        let ext_img = vk::VkExternalMemoryImageCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
            p_next: (&mod_list as *const vk::VkImageDrmFormatModifierListCreateInfoEXT)
                .cast::<c_void>(),
            handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
        };
        let img_info = build_dmabuf_image_create_info(
            (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast::<c_void>(),
            spec,
            vk::VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
        );
        // SAFETY: `device` is valid and `img_info` with its chained structs remains alive.
        if unsafe { (funcs.create_image)(device, &img_info, ptr::null(), &mut image) }
            == vk::VK_SUCCESS
            && image != 0
        {
            used_drm_mod = true;
        } else if !mod_candidates.is_empty() {
            // Negotiated tiled modifier attempt failed: let caller fall back cleanly to linear.
            return None;
        }
    }

    if image == 0 {
        let ext_img = vk::VkExternalMemoryImageCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
            p_next: format_list_ptr,
            handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
        };
        let img_info = build_dmabuf_image_create_info(
            (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast::<c_void>(),
            spec,
            vk::VK_IMAGE_TILING_LINEAR,
        );
        // SAFETY: `device` is valid and `img_info` with its chained structs remains alive.
        if unsafe { (funcs.create_image)(device, &img_info, ptr::null(), &mut image) }
            != vk::VK_SUCCESS
            || image == 0
        {
            return None;
        }
    }
    Some((image, used_drm_mod))
}

unsafe fn query_slot_planes(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    image: vk::VkImage,
    used_drm_mod: bool,
    negotiated: &[(u64, u32)],
) -> Option<(u64, usize, [DmabufPlane; MAX_PLANES])> {
    let mut drm_mod = DRM_FORMAT_MOD_LINEAR;
    let mut plane_count = 1usize;
    if used_drm_mod {
        let get_mod = funcs.get_image_drm_format_modifier_properties?;
        let mut props = vk::VkImageDrmFormatModifierPropertiesEXT {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
            p_next: ptr::null_mut(),
            drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
        };
        // SAFETY: `image` was created with DRM format modifier tiling on `device`.
        if unsafe { get_mod(device, image, &mut props) } != vk::VK_SUCCESS {
            return None;
        }
        drm_mod = props.drm_format_modifier;
        if !negotiated.is_empty() {
            let &(_, pc) = negotiated.iter().find(|&&(m, _)| m == drm_mod)?;
            plane_count = (pc as usize).clamp(1, MAX_PLANES);
        }
    }

    let mut planes = [DmabufPlane::default(); MAX_PLANES];
    for (p, plane) in planes.iter_mut().enumerate().take(plane_count) {
        let aspect_mask = if used_drm_mod {
            vk::VK_IMAGE_ASPECT_MEMORY_PLANE_0_BIT_EXT << p
        } else {
            vk::VK_IMAGE_ASPECT_COLOR_BIT
        };
        let subres = vk::VkImageSubresource {
            aspect_mask,
            mip_level: 0,
            array_layer: 0,
        };
        let mut layout = vk::VkSubresourceLayout::default();
        // SAFETY: `image` is bound on `device` with valid tiling and aspect mask.
        unsafe { (funcs.get_image_subresource_layout)(device, image, &subres, &mut layout) };
        let offset = u32::try_from(layout.offset).ok()?;
        let stride = u32::try_from(layout.row_pitch).ok().filter(|&s| s > 0)?;
        *plane = DmabufPlane { offset, stride };
    }
    Some((drm_mod, plane_count, planes))
}

struct NegotiatedMods<'a> {
    entries: &'a [(u64, u32)],
    candidates: &'a [u64],
}

unsafe fn allocate_dmabuf_slot(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    mem_props: &vk::VkPhysicalDeviceMemoryProperties,
    spec: &DmabufImageSpec<'_>,
    can_drm_mod: bool,
    use_fence_fd: bool,
    mods: &NegotiatedMods<'_>,
) -> Option<(
    ExportedSlotResources,
    RawFd,
    u64,
    usize,
    [DmabufPlane; MAX_PLANES],
)> {
    // SAFETY: Caller guarantees `device` and `funcs` are valid.
    let (image, used_drm_mod) =
        unsafe { create_dmabuf_image(device, funcs, spec, can_drm_mod, mods.candidates) }?;

    let mut cleanup = SlotCleanup {
        device,
        funcs,
        image,
        memory: 0,
        done_semaphore: 0,
        export_fence: 0,
        dmabuf_fd: -1,
    };

    let mut mem_reqs = vk::VkMemoryRequirements::default();
    // SAFETY: `image` was just created on `device`.
    unsafe { (funcs.get_image_memory_requirements)(device, image, &mut mem_reqs) };
    let mem_type_index = find_memory_type(mem_props, mem_reqs.memory_type_bits)?;

    let dedicated = vk::VkMemoryDedicatedAllocateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_MEMORY_DEDICATED_ALLOCATE_INFO,
        p_next: ptr::null(),
        image,
        buffer: 0,
    };
    let export_alloc = vk::VkExportMemoryAllocateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_EXPORT_MEMORY_ALLOCATE_INFO,
        p_next: (&dedicated as *const vk::VkMemoryDedicatedAllocateInfo).cast::<c_void>(),
        handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    let alloc_info = vk::VkMemoryAllocateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO,
        p_next: (&export_alloc as *const vk::VkExportMemoryAllocateInfo).cast::<c_void>(),
        allocation_size: mem_reqs.size,
        memory_type_index: mem_type_index,
    };

    let mut memory: vk::VkDeviceMemory = 0;
    // SAFETY: `device` is valid and `alloc_info` with its chained structs remains alive.
    if unsafe { (funcs.allocate_memory)(device, &alloc_info, ptr::null(), &mut memory) }
        != vk::VK_SUCCESS
        || memory == 0
    {
        return None;
    }
    cleanup.memory = memory;

    // SAFETY: `image` and `memory` were created on `device` with matching requirements.
    if unsafe { (funcs.bind_image_memory)(device, image, memory, 0) } != vk::VK_SUCCESS {
        return None;
    }

    // SAFETY: `image` is bound on `device`.
    let (drm_mod, plane_count, planes) =
        unsafe { query_slot_planes(device, funcs, image, used_drm_mod, mods.entries) }?;

    let fd_info = vk::VkMemoryGetFdInfoKHR {
        s_type: vk::VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
        p_next: ptr::null(),
        memory,
        handle_type: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
    };
    let mut dmabuf_fd: c_int = -1;
    // SAFETY: `memory` was allocated with `DMA_BUF_BIT_EXT` export support.
    if unsafe { (funcs.get_memory_fd)(device, &fd_info, &mut dmabuf_fd) } != vk::VK_SUCCESS
        || dmabuf_fd < 0
    {
        return None;
    }
    cleanup.dmabuf_fd = dmabuf_fd;

    let sem_info = vk::VkSemaphoreCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_SEMAPHORE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
    };
    let mut done_semaphore: vk::VkSemaphore = 0;
    // SAFETY: `device` is valid and `sem_info` is properly initialized.
    if unsafe { (funcs.create_semaphore)(device, &sem_info, ptr::null(), &mut done_semaphore) }
        != vk::VK_SUCCESS
        || done_semaphore == 0
    {
        return None;
    }
    cleanup.done_semaphore = done_semaphore;

    let export_fence_ext = vk::VkExportFenceCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_EXPORT_FENCE_CREATE_INFO,
        p_next: ptr::null(),
        handle_types: vk::VK_EXTERNAL_FENCE_HANDLE_TYPE_SYNC_FD_BIT,
    };
    let fence_info = vk::VkFenceCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_FENCE_CREATE_INFO,
        p_next: if use_fence_fd {
            (&export_fence_ext as *const vk::VkExportFenceCreateInfo).cast::<c_void>()
        } else {
            ptr::null()
        },
        flags: vk::VK_FENCE_CREATE_SIGNALED_BIT,
    };
    let mut export_fence: vk::VkFence = 0;
    // SAFETY: `device` is valid and `fence_info` with its optional chained struct remains alive.
    if unsafe { (funcs.create_fence)(device, &fence_info, ptr::null(), &mut export_fence) }
        != vk::VK_SUCCESS
        || export_fence == 0
    {
        return None;
    }
    cleanup.export_fence = export_fence;

    std::mem::forget(cleanup);
    Some((
        ExportedSlotResources {
            image,
            memory,
            done_semaphore,
            export_fence,
        },
        dmabuf_fd,
        drm_mod,
        plane_count,
        planes,
    ))
}

/// Allocates `SLOTS` uniform DMA-BUF-exportable image slots (preferring `negotiated`
/// tiled/compressed modifiers and falling back to linear when `negotiated` is empty).
///
/// # Safety
/// Caller must ensure `device` is live, `funcs` matches `device`, and `mem_props` came from
/// `device`'s physical device.
pub(crate) unsafe fn allocate_dmabuf_slot_set(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    mem_props: &vk::VkPhysicalDeviceMemoryProperties,
    spec: &DmabufImageSpec<'_>,
    can_drm_mod: bool,
    use_fence_fd: bool,
    negotiated: &[(u64, u32)],
) -> Option<ExportedSlotSet> {
    let mut slots = Vec::with_capacity(SLOTS);
    let mut export_fds = Vec::with_capacity(SLOTS);
    let mut surface_modifier = DRM_FORMAT_MOD_LINEAR;
    let mut surface_plane_count = 1usize;
    let mut surface_planes = [DmabufPlane::default(); MAX_PLANES];

    let mod_candidates: Vec<u64> = negotiated.iter().map(|&(m, _)| m).collect();
    let mods = NegotiatedMods {
        entries: negotiated,
        candidates: &mod_candidates,
    };
    for _ in 0..SLOTS {
        // SAFETY: Caller guarantees `device`, `funcs`, and `mem_props` are valid.
        let Some((slot, fd, drm_mod, plane_count, planes)) = (unsafe {
            allocate_dmabuf_slot(
                device,
                funcs,
                mem_props,
                spec,
                can_drm_mod,
                use_fence_fd,
                &mods,
            )
        }) else {
            close_fds(&export_fds);
            for s in slots {
                // SAFETY: Each previously allocated slot is idle and owned here.
                unsafe { destroy_exported_slot(device, funcs, s) };
            }
            return None;
        };
        if slots.is_empty() {
            surface_modifier = drm_mod;
            surface_plane_count = plane_count;
            surface_planes = planes;
        } else if drm_mod != surface_modifier
            || plane_count != surface_plane_count
            || planes != surface_planes
        {
            // SAFETY: Cleaning up the mismatched slot and all previously allocated slots.
            unsafe {
                libc::close(fd);
                destroy_exported_slot(device, funcs, slot);
            }
            close_fds(&export_fds);
            for s in slots {
                // SAFETY: Each previously allocated slot is idle and owned here.
                unsafe { destroy_exported_slot(device, funcs, s) };
            }
            return None;
        }
        slots.push(slot);
        export_fds.push(fd);
    }
    Some((
        slots,
        export_fds,
        surface_modifier,
        surface_plane_count,
        surface_planes,
    ))
}

/// Allocates `SLOTS` DMA-BUF-exportable image slots trying `negotiated` modifiers first
/// and seamlessly falling back to linear (`&[]`) if unavailable or if allocation fails.
///
/// # Safety
/// Caller must ensure `device` is live, `funcs` matches `device`, and `mem_props` came from
/// `device`'s physical device.
pub(crate) unsafe fn allocate_dmabuf_slots_with_fallback(
    device: vk::VkDevice,
    funcs: &CaptureFuncs,
    mem_props: &vk::VkPhysicalDeviceMemoryProperties,
    spec: &DmabufImageSpec<'_>,
    can_drm_mod: bool,
    use_fence_fd: bool,
    negotiated: &[(u64, u32)],
) -> Option<ExportedSlotSet> {
    if !negotiated.is_empty() {
        // SAFETY: Caller guarantees `device`, `funcs`, and `mem_props` are valid.
        let tiled = unsafe {
            allocate_dmabuf_slot_set(
                device,
                funcs,
                mem_props,
                spec,
                can_drm_mod,
                use_fence_fd,
                negotiated,
            )
        };
        if tiled.is_some() {
            return tiled;
        }
    }
    // SAFETY: Caller guarantees `device`, `funcs`, and `mem_props` are valid.
    unsafe {
        allocate_dmabuf_slot_set(
            device,
            funcs,
            mem_props,
            spec,
            can_drm_mod,
            use_fence_fd,
            &[],
        )
    }
}

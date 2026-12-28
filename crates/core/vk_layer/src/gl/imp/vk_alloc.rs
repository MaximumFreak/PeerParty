//! Headless Vulkan DMA-BUF and `OPAQUE_FD` allocator for GLX capture (with optional
//! `VK_EXT_image_drm_format_modifier` negotiation and linear fallback).

use std::ffi::{CStr, c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;

use peerparty_vk_proto::dmabuf::{DRM_FORMAT_MOD_LINEAR, DmabufPlane, MAX_PLANES};

use crate::capture::{LocalModifierSupport, find_memory_type};
use crate::vk;

use super::super::{SyncRelayOutcome, classify_sync_fd_export};

#[cfg(test)]
pub(in crate::gl) struct TestSyncRelayFuncs {
    pub queue_submit: vk::PfnVkQueueSubmit,
    pub create_semaphore: vk::PfnVkCreateSemaphore,
    pub destroy_semaphore: vk::PfnVkDestroySemaphore,
    pub get_semaphore_fd: vk::PfnVkGetSemaphoreFdKHR,
    pub device_wait_idle: vk::PfnVkDeviceWaitIdle,
}

#[cfg(test)]
pub(in crate::gl) struct TestImageFuncs {
    pub destroy_instance: vk::PfnVkDestroyInstance,
    pub destroy_device: vk::PfnVkDestroyDevice,
    pub create_image: vk::PfnVkCreateImage,
    pub destroy_image: vk::PfnVkDestroyImage,
    pub get_image_memory_requirements: vk::PfnVkGetImageMemoryRequirements,
}

#[cfg(test)]
pub(in crate::gl) struct TestMemoryFuncs {
    pub get_image_subresource_layout: vk::PfnVkGetImageSubresourceLayout,
    pub allocate_memory: vk::PfnVkAllocateMemory,
    pub free_memory: vk::PfnVkFreeMemory,
    pub bind_image_memory: vk::PfnVkBindImageMemory,
    pub get_memory_fd: vk::PfnVkGetMemoryFdKHR,
}

#[path = "vk_alloc_init.rs"]
mod init;

const GLX_VK_FORMAT: u32 = 37; // VK_FORMAT_R8G8B8A8_UNORM (matches GL_RGBA8)
const EXT_DRM_FORMAT_MODIFIER: &CStr = c"VK_EXT_image_drm_format_modifier";
const DRM_MODIFIER_DEPS: [&CStr; 4] = [
    c"VK_KHR_bind_memory2",
    c"VK_KHR_image_format_list",
    c"VK_KHR_sampler_ycbcr_conversion",
    c"VK_KHR_maintenance1",
];

pub(super) struct AllocatedSlot {
    pub(super) image: vk::VkImage,
    pub(super) memory: vk::VkDeviceMemory,
    pub(super) alloc_size: u64,
    pub(super) opaque_fd: RawFd,
    pub(super) dmabuf_fd: RawFd,
    pub(super) drm_modifier: u64,
    pub(super) plane_count: usize,
    pub(super) planes: [DmabufPlane; MAX_PLANES],
    pub(super) optimal_tiling: bool,
}

// --- Headless Vulkan DMA-BUF + OPAQUE_FD allocator for GLX ---------------------------

struct VkSyncRelayFuncs {
    queue: vk::VkQueue,
    queue_submit: vk::PfnVkQueueSubmit,
    create_semaphore: vk::PfnVkCreateSemaphore,
    destroy_semaphore: vk::PfnVkDestroySemaphore,
    get_semaphore_fd: vk::PfnVkGetSemaphoreFdKHR,
    device_wait_idle: vk::PfnVkDeviceWaitIdle,
}

pub(in crate::gl) struct GlxVkAllocator {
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
    get_image_drm_format_modifier_properties:
        Option<vk::PfnVkGetImageDrmFormatModifierPropertiesEXT>,
    allocate_memory: vk::PfnVkAllocateMemory,
    free_memory: vk::PfnVkFreeMemory,
    bind_image_memory: vk::PfnVkBindImageMemory,
    get_memory_fd: vk::PfnVkGetMemoryFdKHR,
    local_modifiers: Option<LocalModifierSupport>,
    sync_relay: Option<VkSyncRelayFuncs>,
}

// SAFETY: `GlxVkAllocator` exclusively owns its headless Vulkan instance, device, and dlopen handle.
unsafe impl Send for GlxVkAllocator {}

impl Drop for GlxVkAllocator {
    fn drop(&mut self) {
        // SAFETY: `self` exclusively owns the headless device, instance, and dlopen handle.
        unsafe {
            if let Some(relay) = self.sync_relay.as_ref() {
                (relay.device_wait_idle)(self.device);
            }
            (self.destroy_device)(self.device, ptr::null());
            (self.destroy_instance)(self.instance, ptr::null());
            if !self._lib.is_null() {
                libc::dlclose(self._lib);
            }
        }
    }
}

impl GlxVkAllocator {
    /// Creates a headless Vulkan 1.1 allocator bound to the physical device matching
    /// `gl_device_uuid`.
    ///
    /// # Safety
    /// Must be called when loading `libvulkan.so.1` and creating a headless Vulkan
    /// instance/device is safe in the current process context.
    pub(super) unsafe fn new(gl_device_uuid: [u8; 16]) -> Option<Self> {
        // SAFETY: Caller satisfies the safety contract of `create_glx_vk_allocator`.
        unsafe { init::create_glx_vk_allocator(gl_device_uuid) }
    }

    pub(super) fn local_modifiers(&self) -> Option<&LocalModifierSupport> {
        self.local_modifiers.as_ref()
    }

    pub(super) fn supports_drm_modifiers(&self) -> bool {
        self.get_image_drm_format_modifier_properties.is_some() && self.local_modifiers.is_some()
    }

    /// Allocates a `VK_FORMAT_R8G8B8A8_UNORM` image exportable as both `OPAQUE_FD` (for
    /// `GL_EXT_memory_object_fd`) and `DMA_BUF_BIT_EXT` (for the Linux compositor). When
    /// `negotiated_modifiers` is non-empty and `VK_EXT_image_drm_format_modifier` is
    /// enabled, uses `VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT` so the driver can pick a
    /// tiled/compressed modifier; otherwise falls back to `VK_IMAGE_TILING_LINEAR`.
    ///
    /// # Safety
    /// Caller must ensure `self.device` is live and externally synchronized as required by
    /// Vulkan for image/memory creation and fd export.
    pub(super) unsafe fn alloc_slot(
        &self,
        width: u32,
        height: u32,
        negotiated_modifiers: &[(u64, u32)],
    ) -> Option<AllocatedSlot> {
        let handle_types = vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT
            | vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT;
        let use_drm_mod = !negotiated_modifiers.is_empty();
        if use_drm_mod && self.get_image_drm_format_modifier_properties.is_none() {
            return None;
        }
        let mod_candidates: Vec<u64> = negotiated_modifiers.iter().map(|&(m, _)| m).collect();
        let mod_list = vk::VkImageDrmFormatModifierListCreateInfoEXT {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_LIST_CREATE_INFO_EXT,
            p_next: ptr::null(),
            drm_format_modifier_count: mod_candidates.len() as u32,
            p_drm_format_modifiers: mod_candidates.as_ptr(),
        };
        let ext_img = vk::VkExternalMemoryImageCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_IMAGE_CREATE_INFO,
            p_next: if use_drm_mod {
                (&mod_list as *const vk::VkImageDrmFormatModifierListCreateInfoEXT).cast()
            } else {
                ptr::null()
            },
            handle_types,
        };
        let img_info = vk::VkImageCreateInfo {
            s_type: vk::VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO,
            p_next: (&ext_img as *const vk::VkExternalMemoryImageCreateInfo).cast(),
            flags: 0,
            image_type: vk::VK_IMAGE_TYPE_2D,
            format: GLX_VK_FORMAT,
            extent: vk::VkExtent3D {
                width,
                height,
                depth: 1,
            },
            mip_levels: 1,
            array_layers: 1,
            samples: vk::VK_SAMPLE_COUNT_1_BIT,
            tiling: if use_drm_mod {
                vk::VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT
            } else {
                vk::VK_IMAGE_TILING_LINEAR
            },
            usage: vk::VK_IMAGE_USAGE_TRANSFER_DST_BIT
                | vk::VK_IMAGE_USAGE_SAMPLED_BIT
                | vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT,
            sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            p_queue_family_indices: ptr::null(),
            initial_layout: vk::VK_IMAGE_LAYOUT_UNDEFINED,
        };
        let mut image: vk::VkImage = 0;
        // SAFETY: `self.device` is live and `img_info` with its chained structs remains valid.
        if unsafe { (self.create_image)(self.device, &img_info, ptr::null(), &mut image) }
            != vk::VK_SUCCESS
            || image == 0
        {
            return None;
        }
        let mut reqs = vk::VkMemoryRequirements::default();
        // SAFETY: `image` was just created on `self.device`.
        unsafe { (self.get_image_memory_requirements)(self.device, image, &mut reqs) };
        let Some(mem_type_index) = find_memory_type(&self.mem_props, reqs.memory_type_bits) else {
            // SAFETY: `image` is owned here and not yet bound or returned.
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
        // SAFETY: `self.device` is live and `alloc_info` with its chained structs remains valid.
        if unsafe { (self.allocate_memory)(self.device, &alloc_info, ptr::null(), &mut memory) }
            != vk::VK_SUCCESS
            || memory == 0
        {
            // SAFETY: `image` is owned here and allocation failed.
            unsafe { (self.destroy_image)(self.device, image, ptr::null()) };
            return None;
        }
        // SAFETY: `image` and `memory` were created on `self.device` with matching requirements.
        if unsafe { (self.bind_image_memory)(self.device, image, memory, 0) } != vk::VK_SUCCESS {
            // SAFETY: Binding failed; freeing owned `memory` and `image`.
            unsafe {
                (self.free_memory)(self.device, memory, ptr::null());
                (self.destroy_image)(self.device, image, ptr::null());
            }
            return None;
        }

        let (drm_modifier, plane_count) = if use_drm_mod {
            let Some(get_mod) = self.get_image_drm_format_modifier_properties else {
                // SAFETY: `image` and `memory` are owned here and not yet returned.
                unsafe { self.free_slot(image, memory) };
                return None;
            };
            let mut props = vk::VkImageDrmFormatModifierPropertiesEXT {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
                p_next: ptr::null_mut(),
                drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
            };
            // SAFETY: `image` was created with DRM format modifier tiling on `self.device`.
            if unsafe { get_mod(self.device, image, &mut props) } != vk::VK_SUCCESS {
                // SAFETY: `image` and `memory` are owned here.
                unsafe { self.free_slot(image, memory) };
                return None;
            }
            let Some(&(_, pc)) = negotiated_modifiers
                .iter()
                .find(|&&(m, _)| m == props.drm_format_modifier)
            else {
                // SAFETY: `image` and `memory` are owned here.
                unsafe { self.free_slot(image, memory) };
                return None;
            };
            (
                props.drm_format_modifier,
                (pc as usize).clamp(1, MAX_PLANES),
            )
        } else {
            (DRM_FORMAT_MOD_LINEAR, 1)
        };

        let mut planes = [DmabufPlane::default(); MAX_PLANES];
        for (p, plane_out) in planes.iter_mut().take(plane_count).enumerate() {
            let aspect_mask = if use_drm_mod {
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
            // SAFETY: `image` is bound on `self.device` with valid tiling/aspect mask.
            unsafe {
                (self.get_image_subresource_layout)(self.device, image, &subres, &mut layout);
            };
            let (Some(offset), Some(stride)) = (
                u32::try_from(layout.offset).ok(),
                u32::try_from(layout.row_pitch).ok().filter(|&s| s > 0),
            ) else {
                // SAFETY: `image` and `memory` are owned here.
                unsafe { self.free_slot(image, memory) };
                return None;
            };
            *plane_out = DmabufPlane { offset, stride };
        }

        let opaque_info = vk::VkMemoryGetFdInfoKHR {
            s_type: vk::VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
            p_next: ptr::null(),
            memory,
            handle_type: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
        };
        let mut opaque_fd: c_int = -1;
        // SAFETY: `memory` was allocated with `OPAQUE_FD_BIT` export support on `self.device`.
        if unsafe { (self.get_memory_fd)(self.device, &opaque_info, &mut opaque_fd) }
            != vk::VK_SUCCESS
            || opaque_fd < 0
        {
            // SAFETY: `image` and `memory` are owned here.
            unsafe { self.free_slot(image, memory) };
            return None;
        }

        let dmabuf_info = vk::VkMemoryGetFdInfoKHR {
            s_type: vk::VK_STRUCTURE_TYPE_MEMORY_GET_FD_INFO_KHR,
            p_next: ptr::null(),
            memory,
            handle_type: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
        };
        let mut dmabuf_fd: c_int = -1;
        // SAFETY: `memory` was allocated with `DMA_BUF_BIT_EXT` export support on `self.device`.
        if unsafe { (self.get_memory_fd)(self.device, &dmabuf_info, &mut dmabuf_fd) }
            != vk::VK_SUCCESS
            || dmabuf_fd < 0
        {
            // SAFETY: `opaque_fd`, `image`, and `memory` are owned here and not yet returned.
            unsafe {
                libc::close(opaque_fd);
                self.free_slot(image, memory);
            }
            return None;
        }

        Some(AllocatedSlot {
            image,
            memory,
            alloc_size: reqs.size,
            opaque_fd,
            dmabuf_fd,
            drm_modifier,
            plane_count,
            planes,
            optimal_tiling: drm_modifier != DRM_FORMAT_MOD_LINEAR,
        })
    }

    /// # Safety
    /// `image` and `memory` must have been allocated on `self.device` and must no longer be
    /// in use by the GPU.
    pub(super) unsafe fn free_slot(&self, image: vk::VkImage, memory: vk::VkDeviceMemory) {
        // SAFETY: Caller guarantees `image` and `memory` are idle and belong to `self.device`.
        unsafe {
            (self.free_memory)(self.device, memory, ptr::null());
            (self.destroy_image)(self.device, image, ptr::null());
        }
    }

    pub(in crate::gl) fn supports_sync_relay(&self) -> bool {
        self.sync_relay.is_some()
    }

    #[cfg(test)]
    pub(in crate::gl) fn new_for_test(
        sync: TestSyncRelayFuncs,
        img: TestImageFuncs,
        mem: TestMemoryFuncs,
    ) -> Self {
        Self {
            _lib: ptr::null_mut(),
            instance: ptr::null_mut(),
            device: ptr::null_mut(),
            mem_props: vk::VkPhysicalDeviceMemoryProperties::default(),
            destroy_instance: img.destroy_instance,
            destroy_device: img.destroy_device,
            create_image: img.create_image,
            destroy_image: img.destroy_image,
            get_image_memory_requirements: img.get_image_memory_requirements,
            get_image_subresource_layout: mem.get_image_subresource_layout,
            get_image_drm_format_modifier_properties: None,
            allocate_memory: mem.allocate_memory,
            free_memory: mem.free_memory,
            bind_image_memory: mem.bind_image_memory,
            get_memory_fd: mem.get_memory_fd,
            local_modifiers: None,
            sync_relay: Some(VkSyncRelayFuncs {
                queue: ptr::null_mut(),
                queue_submit: sync.queue_submit,
                create_semaphore: sync.create_semaphore,
                destroy_semaphore: sync.destroy_semaphore,
                get_semaphore_fd: sync.get_semaphore_fd,
                device_wait_idle: sync.device_wait_idle,
            }),
        }
    }

    /// Creates a per-slot two-semaphore relay:
    /// - `vk_gl_to_vk_sem` (`OPAQUE_FD_BIT`), exported once as `opaque_fd` for
    ///   `glImportSemaphoreFdEXT` so OpenGL can signal it after each blit;
    /// - `vk_export_sem` (`SYNC_FD_BIT`), signaled by an empty `vkQueueSubmit` waiting
    ///   on `vk_gl_to_vk_sem` and exported per frame as a fresh `sync_fd`.
    ///
    /// # Safety
    /// Caller must ensure `self.device` is live and externally synchronized as required by
    /// Vulkan.
    pub(in crate::gl) unsafe fn create_sync_relay(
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
        // SAFETY: `self.device` is live and `opaque_info` remains valid for the call.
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
        // SAFETY: `gl_to_vk_sem` was created with `OPAQUE_FD_BIT` export support.
        if unsafe { (sem.get_semaphore_fd)(self.device, &get_fd_info, &mut opaque_fd) }
            != vk::VK_SUCCESS
            || opaque_fd < 0
        {
            // SAFETY: `gl_to_vk_sem` is owned here and unused.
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
        // SAFETY: `self.device` is live and `sync_info` remains valid for the call.
        if unsafe { (sem.create_semaphore)(self.device, &sync_info, ptr::null(), &mut export_sem) }
            != vk::VK_SUCCESS
            || export_sem == 0
        {
            // SAFETY: `opaque_fd` and `gl_to_vk_sem` are owned here and not yet returned.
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
    ///
    /// # Safety
    /// `gl_to_vk_sem` and `export_sem` must be valid semaphores created by `create_sync_relay`
    /// on `self.device`, with a signal operation queued on `gl_to_vk_sem`.
    pub(in crate::gl) unsafe fn relay_sync_fd(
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
        // SAFETY: Caller guarantees both semaphores are valid and `gl_to_vk_sem` has a pending signal.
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
        // SAFETY: `export_sem` was just submitted as a signal semaphore with `SYNC_FD_BIT` export.
        let rc = unsafe { (sem.get_semaphore_fd)(self.device, &fd_info, &mut fd) };
        classify_sync_fd_export(rc, fd)
    }

    /// # Safety
    /// Caller must ensure `self.device` is live and externally synchronized for `vkDeviceWaitIdle`.
    pub(super) unsafe fn wait_idle_for_relay(&self) {
        if let Some(sem) = self.sync_relay.as_ref() {
            // SAFETY: Caller guarantees `self.device` is live and synchronized.
            unsafe { (sem.device_wait_idle)(self.device) };
        }
    }

    /// # Safety
    /// `gl_to_vk_sem` and `export_sem` must be 0 or idle semaphores owned by `self.device`.
    pub(super) unsafe fn free_sync_relay_no_wait(
        &self,
        gl_to_vk_sem: vk::VkSemaphore,
        export_sem: vk::VkSemaphore,
    ) {
        if let Some(sem) = self.sync_relay.as_ref() {
            // SAFETY: Caller guarantees any non-zero semaphore is idle and belongs to `self.device`.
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

    /// # Safety
    /// `gl_to_vk_sem` and `export_sem` must be 0 or semaphores owned by `self.device`.
    pub(in crate::gl) unsafe fn free_sync_relay(
        &self,
        gl_to_vk_sem: vk::VkSemaphore,
        export_sem: vk::VkSemaphore,
    ) {
        // SAFETY: Waiting for device idle before destroying the relay semaphores.
        unsafe {
            self.wait_idle_for_relay();
            self.free_sync_relay_no_wait(gl_to_vk_sem, export_sem);
        }
    }
}

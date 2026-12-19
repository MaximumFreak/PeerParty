//! Headless Vulkan DMA-BUF and `OPAQUE_FD` allocator for GLX capture (with optional
//! `VK_EXT_image_drm_format_modifier` negotiation and linear fallback).

use std::ffi::{CStr, c_int, c_void};
use std::os::fd::RawFd;
use std::ptr;

use peerparty_vk_proto::dmabuf::{
    DRM_FORMAT_MOD_INVALID, DRM_FORMAT_MOD_LINEAR, DmabufPlane, MAX_PLANES,
};

use crate::capture::{LocalModifierSupport, find_memory_type};
use crate::vk;

use super::super::{SyncRelayOutcome, classify_sync_fd_export, vk_supports_sync_relay};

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

unsafe impl Send for GlxVkAllocator {}

impl Drop for GlxVkAllocator {
    fn drop(&mut self) {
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
    pub(super) unsafe fn new(gl_device_uuid: [u8; 16]) -> Option<Self> {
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
            let Some(f) = gipa(ptr::null_mut(), c"vkCreateInstance".as_ptr()) else {
                libc::dlclose(lib);
                return None;
            };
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
                        if let Some(d) = unsafe { gipa(instance, c"vkDestroyInstance".as_ptr()) } {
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
        let mut matched_driver_uuid = [0u8; 16];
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
                matched_driver_uuid = id_props.driver_uuid;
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

        let (has_ext_sem_fd, has_drm_modifier) = if let Some(enum_ext_fn) =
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
                if unsafe { enum_ext(matched_phys, ptr::null(), &mut ext_count, exts.as_mut_ptr()) }
                    >= 0
                {
                    let has_ext = |target: &CStr| {
                        exts.iter().take(ext_count as usize).any(|e| {
                            let name = unsafe { CStr::from_ptr(e.extension_name.as_ptr()) };
                            name == target
                        })
                    };
                    let sem_fd = has_ext(c"VK_KHR_external_semaphore_fd");
                    let drm_mod = has_ext(EXT_DRM_FORMAT_MODIFIER)
                        && DRM_MODIFIER_DEPS.into_iter().all(has_ext);
                    (sem_fd, drm_mod)
                } else {
                    (false, false)
                }
            } else {
                (false, false)
            }
        } else {
            (false, false)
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
        if has_drm_modifier {
            for dep in DRM_MODIFIER_DEPS {
                dev_exts.push(dep.as_ptr());
            }
            dev_exts.push(EXT_DRM_FORMAT_MODIFIER.as_ptr());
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

        let get_image_drm_format_modifier_properties = if has_drm_modifier {
            opt_dev_fn!(
                c"vkGetImageDrmFormatModifierPropertiesEXT",
                vk::PfnVkGetImageDrmFormatModifierPropertiesEXT
            )
        } else {
            None
        };

        let local_modifiers = if get_image_drm_format_modifier_properties.is_some()
            && gl_device_uuid != [0u8; 16]
            && let (Some(fmt2_fn), Some(img_fmt2_fn)) = (
                unsafe { gipa(instance, c"vkGetPhysicalDeviceFormatProperties2".as_ptr()) },
                unsafe {
                    gipa(
                        instance,
                        c"vkGetPhysicalDeviceImageFormatProperties2".as_ptr(),
                    )
                },
            ) {
            let get_fmt2: vk::PfnVkGetPhysicalDeviceFormatProperties2 =
                unsafe { std::mem::transmute_copy(&fmt2_fn) };
            let get_img_fmt2: vk::PfnVkGetPhysicalDeviceImageFormatProperties2 =
                unsafe { std::mem::transmute_copy(&img_fmt2_fn) };
            unsafe {
                query_glx_local_modifiers(
                    matched_phys,
                    gl_device_uuid,
                    matched_driver_uuid,
                    get_fmt2,
                    get_img_fmt2,
                )
            }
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
            get_image_drm_format_modifier_properties,
            allocate_memory: dev_fn!(c"vkAllocateMemory", vk::PfnVkAllocateMemory),
            free_memory: dev_fn!(c"vkFreeMemory", vk::PfnVkFreeMemory),
            bind_image_memory: dev_fn!(c"vkBindImageMemory", vk::PfnVkBindImageMemory),
            get_memory_fd: dev_fn!(c"vkGetMemoryFdKHR", vk::PfnVkGetMemoryFdKHR),
            local_modifiers,
            sync_relay,
        })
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
        if unsafe { (self.create_image)(self.device, &img_info, ptr::null(), &mut image) }
            != vk::VK_SUCCESS
            || image == 0
        {
            return None;
        }
        let mut reqs = vk::VkMemoryRequirements::default();
        unsafe { (self.get_image_memory_requirements)(self.device, image, &mut reqs) };
        let Some(mem_type_index) = find_memory_type(&self.mem_props, reqs.memory_type_bits) else {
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
        if unsafe { (self.bind_image_memory)(self.device, image, memory, 0) } != vk::VK_SUCCESS {
            unsafe {
                (self.free_memory)(self.device, memory, ptr::null());
                (self.destroy_image)(self.device, image, ptr::null());
            }
            return None;
        }

        let (drm_modifier, plane_count) = if use_drm_mod {
            let Some(get_mod) = self.get_image_drm_format_modifier_properties else {
                unsafe { self.free_slot(image, memory) };
                return None;
            };
            let mut props = vk::VkImageDrmFormatModifierPropertiesEXT {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_DRM_FORMAT_MODIFIER_PROPERTIES_EXT,
                p_next: ptr::null_mut(),
                drm_format_modifier: DRM_FORMAT_MOD_LINEAR,
            };
            if unsafe { get_mod(self.device, image, &mut props) } != vk::VK_SUCCESS {
                unsafe { self.free_slot(image, memory) };
                return None;
            }
            let Some(&(_, pc)) = negotiated_modifiers
                .iter()
                .find(|&&(m, _)| m == props.drm_format_modifier)
            else {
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
            unsafe {
                (self.get_image_subresource_layout)(self.device, image, &subres, &mut layout)
            };
            let (Some(offset), Some(stride)) = (
                u32::try_from(layout.offset).ok(),
                u32::try_from(layout.row_pitch).ok().filter(|&s| s > 0),
            ) else {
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
        if unsafe { (self.get_memory_fd)(self.device, &opaque_info, &mut opaque_fd) }
            != vk::VK_SUCCESS
            || opaque_fd < 0
        {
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
        if unsafe { (self.get_memory_fd)(self.device, &dmabuf_info, &mut dmabuf_fd) }
            != vk::VK_SUCCESS
            || dmabuf_fd < 0
        {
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

    pub(super) unsafe fn free_slot(&self, image: vk::VkImage, memory: vk::VkDeviceMemory) {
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
            get_image_drm_format_modifier_properties: None,
            allocate_memory,
            free_memory,
            bind_image_memory,
            get_memory_fd,
            local_modifiers: None,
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
        if unsafe { (sem.create_semaphore)(self.device, &sync_info, ptr::null(), &mut export_sem) }
            != vk::VK_SUCCESS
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

    pub(super) unsafe fn wait_idle_for_relay(&self) {
        if let Some(sem) = self.sync_relay.as_ref() {
            unsafe { (sem.device_wait_idle)(self.device) };
        }
    }

    pub(super) unsafe fn free_sync_relay_no_wait(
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

    pub(in crate::gl) unsafe fn free_sync_relay(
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

/// Queries exportable DRM format modifiers on `phys` for `GLX_VK_FORMAT`
/// (`VK_FORMAT_R8G8B8A8_UNORM`) supporting color attachment + transfer dst + sampled
/// usage and DMA-BUF export.
unsafe fn query_glx_local_modifiers(
    phys: vk::VkPhysicalDevice,
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    get_fmt2: vk::PfnVkGetPhysicalDeviceFormatProperties2,
    get_img_fmt2: vk::PfnVkGetPhysicalDeviceImageFormatProperties2,
) -> Option<LocalModifierSupport> {
    let need_features = vk::VK_FORMAT_FEATURE_TRANSFER_DST_BIT
        | vk::VK_FORMAT_FEATURE_SAMPLED_IMAGE_BIT
        | vk::VK_FORMAT_FEATURE_COLOR_ATTACHMENT_BIT;
    let usage = vk::VK_IMAGE_USAGE_TRANSFER_DST_BIT
        | vk::VK_IMAGE_USAGE_SAMPLED_BIT
        | vk::VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT;

    let mut mod_list = vk::VkDrmFormatModifierPropertiesListEXT {
        s_type: vk::VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
        p_next: ptr::null_mut(),
        drm_format_modifier_count: 0,
        p_drm_format_modifier_properties: ptr::null_mut(),
    };
    let mut fmt_props2 = vk::VkFormatProperties2 {
        s_type: vk::VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
        p_next: (&mut mod_list as *mut vk::VkDrmFormatModifierPropertiesListEXT).cast(),
        format_properties: vk::VkFormatProperties::default(),
    };
    unsafe { get_fmt2(phys, GLX_VK_FORMAT, &mut fmt_props2) };
    let count = (mod_list.drm_format_modifier_count as usize).min(256);
    if count == 0 {
        return None;
    }
    let mut entries = vec![vk::VkDrmFormatModifierPropertiesEXT::default(); count];
    mod_list.drm_format_modifier_count = count as u32;
    mod_list.p_drm_format_modifier_properties = entries.as_mut_ptr();
    unsafe { get_fmt2(phys, GLX_VK_FORMAT, &mut fmt_props2) };

    let mut supported_mods = Vec::new();
    for entry in entries
        .iter()
        .take(mod_list.drm_format_modifier_count as usize)
    {
        let m = entry.drm_format_modifier;
        let planes = entry.drm_format_modifier_plane_count;
        // `GL_EXT_memory_object_fd` imports a single opaque fd into a single `GL_RGBA8`
        // texture and cannot describe auxiliary CCS/DCC modifier planes, so only single-plane
        // modifiers are safe to negotiate on the GLX path.
        if m == DRM_FORMAT_MOD_INVALID
            || planes != 1
            || (entry.drm_format_modifier_tiling_features & need_features) != need_features
        {
            continue;
        }
        let mod_info = vk::VkPhysicalDeviceImageDrmFormatModifierInfoEXT {
            s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
            p_next: ptr::null(),
            drm_format_modifier: m,
            sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
            queue_family_index_count: 0,
            p_queue_family_indices: ptr::null(),
        };
        let query_handle = |handle_type: vk::VkFlags| -> Option<vk::VkExternalMemoryProperties> {
            let ext_info = vk::VkPhysicalDeviceExternalImageFormatInfo {
                s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
                p_next: (&mod_info as *const vk::VkPhysicalDeviceImageDrmFormatModifierInfoEXT)
                    .cast(),
                handle_type,
            };
            let img_info = vk::VkPhysicalDeviceImageFormatInfo2 {
                s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
                p_next: (&ext_info as *const vk::VkPhysicalDeviceExternalImageFormatInfo).cast(),
                format: GLX_VK_FORMAT,
                image_type: vk::VK_IMAGE_TYPE_2D,
                tiling: vk::VK_IMAGE_TILING_DRM_FORMAT_MODIFIER_EXT,
                usage,
                flags: 0,
            };
            let mut ext_props = vk::VkExternalImageFormatProperties {
                s_type: vk::VK_STRUCTURE_TYPE_EXTERNAL_IMAGE_FORMAT_PROPERTIES,
                p_next: ptr::null_mut(),
                external_memory_properties: vk::VkExternalMemoryProperties::default(),
            };
            let mut img_props2 = vk::VkImageFormatProperties2 {
                s_type: vk::VK_STRUCTURE_TYPE_IMAGE_FORMAT_PROPERTIES_2,
                p_next: (&mut ext_props as *mut vk::VkExternalImageFormatProperties).cast(),
                image_format_properties: vk::VkImageFormatProperties::default(),
            };
            (unsafe { get_img_fmt2(phys, &img_info, &mut img_props2) } == vk::VK_SUCCESS)
                .then_some(ext_props.external_memory_properties)
        };
        if let (Some(dma_props), Some(opaque_props)) = (
            query_handle(vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT),
            query_handle(vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT),
        ) && glx_modifier_compatible(planes, &dma_props, &opaque_props)
        {
            supported_mods.push((m, planes));
        }
    }
    if supported_mods.is_empty() {
        return None;
    }
    Some(LocalModifierSupport {
        device_uuid,
        driver_uuid,
        formats: vec![(GLX_VK_FORMAT, supported_mods)],
    })
}

/// Validates that a DRM format modifier is safe for GLX `GL_EXT_memory_object_fd` + DMA-BUF
/// co-export: single-plane only, exportable as both `DMA_BUF_BIT_EXT` and `OPAQUE_FD_BIT`,
/// and mutually listed in `compatible_handle_types`.
fn glx_modifier_compatible(
    planes: u32,
    dma_props: &vk::VkExternalMemoryProperties,
    opaque_props: &vk::VkExternalMemoryProperties,
) -> bool {
    let exportable = vk::VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT;
    planes == 1
        && (dma_props.external_memory_features & exportable) != 0
        && (dma_props.compatible_handle_types & vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT)
            != 0
        && (opaque_props.external_memory_features & exportable) != 0
        && (opaque_props.compatible_handle_types
            & vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT)
            != 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glx_modifier_compatible_requires_single_plane_and_mutual_handle_compat() {
        let ok_dma = vk::VkExternalMemoryProperties {
            external_memory_features: vk::VK_EXTERNAL_MEMORY_FEATURE_EXPORTABLE_BIT,
            export_from_imported_handle_types: 0,
            compatible_handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT
                | vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
        };
        let ok_opaque = ok_dma;
        assert!(glx_modifier_compatible(1, &ok_dma, &ok_opaque));
        // Multi-plane modifiers (e.g. DCC/CCS) are rejected for GL_EXT_memory_object_fd.
        assert!(!glx_modifier_compatible(2, &ok_dma, &ok_opaque));
        assert!(!glx_modifier_compatible(0, &ok_dma, &ok_opaque));

        // Missing OPAQUE_FD compatibility on DMA-BUF query is rejected.
        let no_opaque_compat = vk::VkExternalMemoryProperties {
            compatible_handle_types: vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
            ..ok_dma
        };
        assert!(!glx_modifier_compatible(1, &no_opaque_compat, &ok_opaque));

        // Non-exportable OPAQUE_FD is rejected.
        let not_exportable = vk::VkExternalMemoryProperties {
            external_memory_features: 0,
            ..ok_opaque
        };
        assert!(!glx_modifier_compatible(1, &ok_dma, &not_exportable));
    }
}

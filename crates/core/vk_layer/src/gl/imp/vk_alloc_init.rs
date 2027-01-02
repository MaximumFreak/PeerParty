//! Headless Vulkan instance, physical device, extension, and DRM modifier discovery
//! for `GlxVkAllocator`.

use std::ffi::{CStr, c_void};
use std::ptr;

use crate::capture::LocalModifierSupport;
use crate::gl::vk_supports_sync_relay;
use crate::linux::drm_modifiers::{
    query_drm_modifier_ext_memory_props, query_supported_drm_modifiers,
};
use crate::vk;

use super::{
    DRM_MODIFIER_DEPS, EXT_DRM_FORMAT_MODIFIER, GLX_VK_FORMAT, GlxVkAllocator, VkSyncRelayFuncs,
};

struct RawVkInstance {
    lib: *mut c_void,
    instance: vk::VkInstance,
    gipa: vk::PfnVkGetInstanceProcAddr,
    destroy_instance: vk::PfnVkDestroyInstance,
}

impl Drop for RawVkInstance {
    fn drop(&mut self) {
        // SAFETY: `instance` and `lib` are owned by this guard until moved into `GlxVkAllocator`.
        unsafe {
            if !self.instance.is_null() {
                (self.destroy_instance)(self.instance, ptr::null());
            }
            if !self.lib.is_null() {
                libc::dlclose(self.lib);
            }
        }
    }
}

unsafe fn create_raw_instance() -> Option<RawVkInstance> {
    // SAFETY: Loading the standard Vulkan loader library with a valid static C string.
    let lib = unsafe { libc::dlopen(c"libvulkan.so.1".as_ptr(), libc::RTLD_LAZY) };
    if lib.is_null() {
        return None;
    }
    // SAFETY: `lib` is a valid non-null handle returned by `dlopen`.
    let gipa_ptr = unsafe { libc::dlsym(lib, c"vkGetInstanceProcAddr".as_ptr()) };
    if gipa_ptr.is_null() {
        // SAFETY: `lib` is valid and no Vulkan objects were created from it.
        unsafe { libc::dlclose(lib) };
        return None;
    }
    // SAFETY: `vkGetInstanceProcAddr` matches `PfnVkGetInstanceProcAddr` per the Vulkan ABI.
    let gipa: vk::PfnVkGetInstanceProcAddr = unsafe { std::mem::transmute(gipa_ptr) };

    // SAFETY: Querying global `vkCreateInstance` with null instance and valid C string.
    let create_instance: vk::PfnVkCreateInstance = unsafe {
        let Some(f) = gipa(ptr::null_mut(), c"vkCreateInstance".as_ptr()) else {
            libc::dlclose(lib);
            return None;
        };
        peerparty_vk_proto::vk_dispatch::cast_void_fn(f)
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
    // SAFETY: `inst_info` and `app_info` remain valid for the duration of `vkCreateInstance`.
    let inst_rc = crate::with_internal_vk_alloc(|| unsafe {
        create_instance(&inst_info, ptr::null(), &mut instance)
    });
    if inst_rc != vk::VK_SUCCESS || instance.is_null() {
        // SAFETY: `lib` is valid and instance creation failed.
        unsafe { libc::dlclose(lib) };
        return None;
    }

    // SAFETY: `instance` is valid; loading `vkDestroyInstance` before wrapping in `RawVkInstance`.
    let Some(destroy_fn) = (unsafe { gipa(instance, c"vkDestroyInstance".as_ptr()) }) else {
        eprintln!(
            "peerparty-gl: vkGetInstanceProcAddr(vkDestroyInstance) returned null; leaking Vulkan instance and loader"
        );
        // Leave `lib` loaded so the leaked `instance` does not dangle into unmapped code.
        return None;
    };
    // SAFETY: Function pointer returned for `vkDestroyInstance` matches `PfnVkDestroyInstance`.
    let destroy_instance: vk::PfnVkDestroyInstance =
        unsafe { peerparty_vk_proto::vk_dispatch::cast_void_fn(destroy_fn) };

    Some(RawVkInstance {
        lib,
        instance,
        gipa,
        destroy_instance,
    })
}

unsafe fn load_inst_fn<T: Copy>(raw: &RawVkInstance, name: &CStr) -> Option<T> {
    // SAFETY: `raw.instance` is valid and `name` is a null-terminated C string.
    let f = unsafe { (raw.gipa)(raw.instance, name.as_ptr()) }?;
    // SAFETY: Caller specifies the Vulkan function pointer type matching `name`.
    Some(unsafe { peerparty_vk_proto::vk_dispatch::cast_void_fn(f) })
}

unsafe fn find_matching_physical_device(
    raw: &RawVkInstance,
    gl_device_uuid: [u8; 16],
) -> Option<(vk::VkPhysicalDevice, [u8; 16])> {
    let enum_phys: vk::PfnVkEnumeratePhysicalDevices =
        // SAFETY: `raw.instance` is valid and the function name matches `PfnVkEnumeratePhysicalDevices`.
        unsafe { load_inst_fn(raw, c"vkEnumeratePhysicalDevices") }?;
    let get_props2: vk::PfnVkGetPhysicalDeviceProperties2 =
        // SAFETY: `raw.instance` is valid and the function name matches `PfnVkGetPhysicalDeviceProperties2`.
        unsafe { load_inst_fn(raw, c"vkGetPhysicalDeviceProperties2") }?;

    let mut phys_count = 0u32;
    // SAFETY: `raw.instance` is valid; first call queries the physical device count.
    if unsafe { enum_phys(raw.instance, &mut phys_count, ptr::null_mut()) } != vk::VK_SUCCESS
        || phys_count == 0
    {
        return None;
    }
    let mut phys_list = vec![ptr::null_mut(); phys_count as usize];
    // SAFETY: `phys_list` has capacity for `phys_count` physical device handles.
    if unsafe { enum_phys(raw.instance, &mut phys_count, phys_list.as_mut_ptr()) } < 0 {
        return None;
    }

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
        // SAFETY: `phys` is a valid physical device handle and `props2`/`id_props` are properly initialized.
        unsafe { get_props2(phys, &mut props2) };
        if id_props.device_uuid == gl_device_uuid {
            return Some((phys, id_props.driver_uuid));
        }
    }
    None
}

const VK_QUEUE_GRAPHICS_BIT: vk::VkFlags = 0x1;
const VK_QUEUE_TRANSFER_BIT: vk::VkFlags = 0x4;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VkQueueFamilyProperties {
    queue_flags: vk::VkFlags,
    queue_count: u32,
    timestamp_valid_bits: u32,
    min_image_transfer_granularity: [u32; 3],
}

type PfnVkGetPhysicalDeviceQueueFamilyProperties =
    unsafe extern "C" fn(vk::VkPhysicalDevice, *mut u32, *mut VkQueueFamilyProperties);

/// Selects the first graphics-capable queue family, falling back to transfer-capable
/// and finally family `0` when no matching queue is reported.
fn pick_queue_family_index(families: &[VkQueueFamilyProperties]) -> u32 {
    families
        .iter()
        .position(|f| f.queue_count > 0 && (f.queue_flags & VK_QUEUE_GRAPHICS_BIT) != 0)
        .or_else(|| {
            families
                .iter()
                .position(|f| f.queue_count > 0 && (f.queue_flags & VK_QUEUE_TRANSFER_BIT) != 0)
        })
        .unwrap_or(0) as u32
}

unsafe fn query_queue_family_index(raw: &RawVkInstance, phys: vk::VkPhysicalDevice) -> u32 {
    // SAFETY: `raw.instance` is valid and the function name matches `PfnVkGetPhysicalDeviceQueueFamilyProperties`.
    let Some(get_qf) = (unsafe {
        load_inst_fn::<PfnVkGetPhysicalDeviceQueueFamilyProperties>(
            raw,
            c"vkGetPhysicalDeviceQueueFamilyProperties",
        )
    }) else {
        return 0;
    };
    let mut count = 0u32;
    // SAFETY: `phys` is valid; first call queries the queue family count.
    unsafe { get_qf(phys, &mut count, ptr::null_mut()) };
    if count == 0 {
        return 0;
    }
    let mut families = vec![VkQueueFamilyProperties::default(); count as usize];
    // SAFETY: `families` has capacity for `count` entries.
    unsafe { get_qf(phys, &mut count, families.as_mut_ptr()) };
    families
        .get(..count as usize)
        .map_or(0, pick_queue_family_index)
}

unsafe fn query_device_extensions(raw: &RawVkInstance, phys: vk::VkPhysicalDevice) -> (bool, bool) {
    // SAFETY: `raw.instance` is valid and the function name is null-terminated.
    let Some(enum_ext) = (unsafe {
        load_inst_fn::<vk::PfnVkEnumerateDeviceExtensionProperties>(
            raw,
            c"vkEnumerateDeviceExtensionProperties",
        )
    }) else {
        return (false, false);
    };
    let mut ext_count = 0u32;
    // SAFETY: `phys` is valid; first call queries the device extension count.
    if unsafe { enum_ext(phys, ptr::null(), &mut ext_count, ptr::null_mut()) } != vk::VK_SUCCESS
        || ext_count == 0
    {
        return (false, false);
    }
    let mut exts = vec![
        vk::VkExtensionProperties {
            extension_name: [0; vk::VK_MAX_EXTENSION_NAME_SIZE],
            spec_version: 0,
        };
        ext_count as usize
    ];
    // SAFETY: `exts` has capacity for `ext_count` entries.
    if unsafe { enum_ext(phys, ptr::null(), &mut ext_count, exts.as_mut_ptr()) } < 0 {
        return (false, false);
    }
    let has_ext = |target: &CStr| {
        exts.iter().take(ext_count as usize).any(|e| {
            // SAFETY: Vulkan guarantees `extension_name` is null-terminated within `VK_MAX_EXTENSION_NAME_SIZE`.
            let name = unsafe { CStr::from_ptr(e.extension_name.as_ptr()) };
            name == target
        })
    };
    let sem_fd = has_ext(c"VK_KHR_external_semaphore_fd");
    let drm_mod = has_ext(EXT_DRM_FORMAT_MODIFIER) && DRM_MODIFIER_DEPS.into_iter().all(has_ext);
    (sem_fd, drm_mod)
}

unsafe fn check_sem_relay_support(
    raw: &RawVkInstance,
    phys: vk::VkPhysicalDevice,
    has_ext_sem_fd: bool,
) -> bool {
    if !has_ext_sem_fd {
        return false;
    }
    // SAFETY: `raw.instance` is valid and the function name matches `PfnVkGetPhysicalDeviceExternalSemaphoreProperties`.
    let Some(get_sem_props) = (unsafe {
        load_inst_fn::<vk::PfnVkGetPhysicalDeviceExternalSemaphoreProperties>(
            raw,
            c"vkGetPhysicalDeviceExternalSemaphoreProperties",
        )
    }) else {
        return false;
    };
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
        // SAFETY: `phys` is valid and both info/props structs are properly initialized.
        unsafe { get_sem_props(phys, &info, &mut props) };
        props.external_semaphore_features
    };
    vk_supports_sync_relay(
        true,
        query_feats(vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_OPAQUE_FD_BIT),
        query_feats(vk::VK_EXTERNAL_SEMAPHORE_HANDLE_TYPE_SYNC_FD_BIT),
    )
}

/// Creates a headless Vulkan 1.1 allocator bound to the physical device matching
/// `gl_device_uuid`.
///
/// # Safety
/// Must be called on a thread where loading `libvulkan.so.1` and creating a headless
/// Vulkan instance/device is permitted by the process environment.
pub(super) unsafe fn create_glx_vk_allocator(gl_device_uuid: [u8; 16]) -> Option<GlxVkAllocator> {
    // SAFETY: Caller permits loading Vulkan and creating a headless instance.
    let mut raw = unsafe { create_raw_instance() }?;
    let get_mem_props: vk::PfnVkGetPhysicalDeviceMemoryProperties =
        // SAFETY: `raw.instance` is valid.
        unsafe { load_inst_fn(&raw, c"vkGetPhysicalDeviceMemoryProperties") }?;
    let create_device: vk::PfnVkCreateDevice =
        // SAFETY: `raw.instance` is valid.
        unsafe { load_inst_fn(&raw, c"vkCreateDevice") }?;
    let gdpa: vk::PfnVkGetDeviceProcAddr =
        // SAFETY: `raw.instance` is valid.
        unsafe { load_inst_fn(&raw, c"vkGetDeviceProcAddr") }?;

    let (matched_phys, matched_driver_uuid) =
        // SAFETY: `raw` holds a valid Vulkan instance.
        unsafe { find_matching_physical_device(&raw, gl_device_uuid) }?;

    let mut mem_props = vk::VkPhysicalDeviceMemoryProperties::default();
    // SAFETY: `matched_phys` is a valid physical device handle from `raw.instance`.
    unsafe { get_mem_props(matched_phys, &mut mem_props) };

    // SAFETY: `matched_phys` is valid.
    let (has_ext_sem_fd, has_drm_modifier) = unsafe { query_device_extensions(&raw, matched_phys) };
    // SAFETY: `matched_phys` is valid.
    let can_enable_sem_relay =
        unsafe { check_sem_relay_support(&raw, matched_phys, has_ext_sem_fd) };

    // SAFETY: `matched_phys` is valid.
    let queue_family_index = unsafe { query_queue_family_index(&raw, matched_phys) };
    let queue_prio = 1.0f32;
    let queue_info = vk::VkDeviceQueueCreateInfo {
        s_type: vk::VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO,
        p_next: ptr::null(),
        flags: 0,
        queue_family_index,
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
    // SAFETY: `matched_phys` and `dev_info` (plus referenced slices) remain valid for the call.
    let dev_rc = crate::with_internal_vk_alloc(|| unsafe {
        create_device(matched_phys, &dev_info, ptr::null(), &mut device)
    });
    if dev_rc != vk::VK_SUCCESS || device.is_null() {
        return None;
    }

    struct RawVkDevice {
        device: vk::VkDevice,
        destroy_device: Option<vk::PfnVkDestroyDevice>,
    }
    impl Drop for RawVkDevice {
        fn drop(&mut self) {
            if !self.device.is_null()
                && let Some(destroy) = self.destroy_device
            {
                // SAFETY: `device` is still owned by this guard until moved into `GlxVkAllocator`.
                unsafe { destroy(self.device, ptr::null()) };
            }
        }
    }

    // SAFETY: `device` is valid; loading `vkDestroyDevice` immediately for cleanup safety.
    let destroy_device = unsafe { gdpa(device, c"vkDestroyDevice".as_ptr()) }
        // SAFETY: Returned pointer matches `PfnVkDestroyDevice`.
        .map(|f| unsafe { peerparty_vk_proto::vk_dispatch::cast_void_fn::<vk::PfnVkDestroyDevice>(f) })
        .or_else(|| {
            // SAFETY: `raw.instance` is valid; fall back to `vkGetInstanceProcAddr` if
            // `vkGetDeviceProcAddr` returned null so the created `VkDevice` is not leaked.
            let f = unsafe { load_inst_fn::<vk::PfnVkDestroyDevice>(&raw, c"vkDestroyDevice") };
            if f.is_none() {
                eprintln!(
                    "peerparty-gl: vkGetDeviceProcAddr and vkGetInstanceProcAddr returned null for vkDestroyDevice; VkDevice cannot be destroyed and will leak"
                );
            }
            f
        });
    let mut raw_dev = RawVkDevice {
        device,
        destroy_device,
    };

    let load_opt = |name: &CStr| -> vk::PfnVkVoidFunction {
        // SAFETY: `device` is valid and `name` is null-terminated.
        unsafe { gdpa(device, name.as_ptr()) }
    };
    macro_rules! dev_fn {
        ($name:literal, $ty:ty) => {{
            let f = load_opt($name)?;
            // SAFETY: Caller passes the exact Vulkan function pointer type for `$name`.
            unsafe { peerparty_vk_proto::vk_dispatch::cast_void_fn::<$ty>(f) }
        }};
    }
    macro_rules! opt_dev_fn {
        ($name:literal, $ty:ty) => {{
            load_opt($name).map(|f| {
                // SAFETY: Caller passes the exact Vulkan function pointer type for `$name`.
                unsafe { peerparty_vk_proto::vk_dispatch::cast_void_fn::<$ty>(f) }
            })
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
        // SAFETY: `device` was created with `queue_family_index`, queue count 1.
        unsafe { get_device_queue(device, queue_family_index, 0, &mut queue) };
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
        && let (Some(get_fmt2), Some(get_img_fmt2)) = (
            // SAFETY: `raw.instance` is valid.
            unsafe {
                load_inst_fn::<vk::PfnVkGetPhysicalDeviceFormatProperties2>(
                    &raw,
                    c"vkGetPhysicalDeviceFormatProperties2",
                )
            },
            // SAFETY: `raw.instance` is valid.
            unsafe {
                load_inst_fn::<vk::PfnVkGetPhysicalDeviceImageFormatProperties2>(
                    &raw,
                    c"vkGetPhysicalDeviceImageFormatProperties2",
                )
            },
        ) {
        // SAFETY: `matched_phys` and function pointers are valid.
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

    let destroy_device_fn = raw_dev.destroy_device?;
    let allocator = GlxVkAllocator {
        _lib: raw.lib,
        instance: raw.instance,
        device: raw_dev.device,
        mem_props,
        destroy_instance: raw.destroy_instance,
        destroy_device: destroy_device_fn,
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
    };
    // Disarm cleanup guards now that ownership has transferred into `GlxVkAllocator`.
    raw_dev.device = ptr::null_mut();
    raw.instance = ptr::null_mut();
    raw.lib = ptr::null_mut();
    Some(allocator)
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

    // SAFETY: `phys` and `get_fmt2` are valid; `get_img_fmt2` is called only for candidate modifiers.
    let supported_mods = unsafe {
        query_supported_drm_modifiers(
            phys,
            get_fmt2,
            GLX_VK_FORMAT,
            need_features,
            // `GL_EXT_memory_object_fd` imports a single opaque fd into a single `GL_RGBA8`
            // texture and cannot describe auxiliary CCS/DCC modifier planes, so only single-plane
            // modifiers are safe to negotiate on the GLX path.
            1,
            |m, planes| {
                // SAFETY: `phys` and `get_img_fmt2` remain valid for the duration of the query.
                let dma_props = query_drm_modifier_ext_memory_props(
                    phys,
                    get_img_fmt2,
                    GLX_VK_FORMAT,
                    m,
                    usage,
                    vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_DMA_BUF_BIT_EXT,
                );
                // SAFETY: `phys` and `get_img_fmt2` remain valid for the duration of the query.
                let opaque_props = query_drm_modifier_ext_memory_props(
                    phys,
                    get_img_fmt2,
                    GLX_VK_FORMAT,
                    m,
                    usage,
                    vk::VK_EXTERNAL_MEMORY_HANDLE_TYPE_OPAQUE_FD_BIT,
                );
                matches!((dma_props, opaque_props), (Some(dma), Some(opaque))
                    if glx_modifier_compatible(planes, &dma, &opaque))
            },
        )
    };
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

    #[test]
    fn pick_queue_family_index_prefers_graphics_then_transfer_then_zero() {
        let q = |flags: vk::VkFlags, count: u32| VkQueueFamilyProperties {
            queue_flags: flags,
            queue_count: count,
            timestamp_valid_bits: 0,
            min_image_transfer_granularity: [0; 3],
        };
        let compute_only = q(0x2, 1);
        let transfer_only = q(VK_QUEUE_TRANSFER_BIT, 1);
        let graphics = q(VK_QUEUE_GRAPHICS_BIT, 1);
        let empty_graphics = q(VK_QUEUE_GRAPHICS_BIT, 0);

        assert_eq!(pick_queue_family_index(&[]), 0);
        assert_eq!(
            pick_queue_family_index(&[compute_only, transfer_only, graphics]),
            2
        );
        assert_eq!(
            pick_queue_family_index(&[empty_graphics, compute_only, transfer_only]),
            2
        );
        assert_eq!(pick_queue_family_index(&[compute_only]), 0);
    }
}

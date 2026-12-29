//! Physical-device extension discovery, feature-chain inspection, adapter LUID lookup,
//! and format/color-space mapping for Vulkan frame capture.

use std::ffi::{CStr, c_char};

use peerparty_vk_proto::vk_ffi::{
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES,
    VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES,
};

use super::super::com;
use crate::log;

/// What importing a Direct3D 11 texture takes, by name (core from Vulkan 1.1 but the
/// last; asked for when the device has them, so a 1.0 device works too).
const EXTENSIONS: [&CStr; 4] = [
    c"VK_KHR_external_memory",
    c"VK_KHR_external_memory_win32",
    c"VK_KHR_dedicated_allocation",
    c"VK_KHR_get_memory_requirements2",
];
pub(super) const WIN32: &CStr = c"VK_KHR_external_memory_win32";
/// What signalling the shared Direct3D 11 content fence directly from `vkQueueSubmit`
/// takes (GPU-to-GPU sync without a CPU `vkWaitForFences` thread).
const SEMAPHORE_EXTENSIONS: [&CStr; 3] = [
    c"VK_KHR_external_semaphore",
    c"VK_KHR_external_semaphore_win32",
    c"VK_KHR_timeline_semaphore",
];
const WIN32_SEMAPHORE: &CStr = c"VK_KHR_external_semaphore_win32";
const TIMELINE_SEMAPHORE: &CStr = c"VK_KHR_timeline_semaphore";

/// Returns true if the `VkDeviceCreateInfo::pNext` chain already contains either
/// `VkPhysicalDeviceTimelineSemaphoreFeatures` (`1000207000`) or
/// `VkPhysicalDeviceVulkan12Features` (`51`), so we don't violate
/// `VUID-VkDeviceCreateInfo-pNext-02830` by chaining a duplicate.
pub(in crate::video::vulkan) fn has_timeline_feature_struct(mut next: usize) -> bool {
    #[repr(C)]
    struct BaseIn {
        s_type: u32,
        next: usize,
    }
    for _ in 0..64 {
        if next < 0x10000
            || !next.is_multiple_of(std::mem::align_of::<BaseIn>())
            || !crate::sys::win::readable(next, std::mem::size_of::<BaseIn>())
        {
            return false;
        }
        // SAFETY: `next` is >= 0x10000, aligned to `BaseIn`, and verified readable for `size_of::<BaseIn>()`.
        let header = unsafe { &*(next as *const BaseIn) };
        if header.s_type == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_TIMELINE_SEMAPHORE_FEATURES
            || header.s_type == VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES
        {
            return true;
        }
        next = header.next;
    }
    false
}

/// Planned device extensions for Vulkan capture.
pub(in crate::video::vulkan) struct ExtensionPlan {
    /// Combined list including memory-import and (when supported) timeline/win32 semaphore
    /// extensions, or `None` if nothing needed to be added to the game's list.
    pub list: Option<Vec<*const c_char>>,
    /// Memory-import-only fallback list (used if the driver rejects timeline/win32
    /// semaphore extensions or feature struct).
    pub mem_only: Option<Vec<*const c_char>>,
    /// Physical device supports `VK_KHR_external_memory_win32`.
    pub can_import: bool,
    /// Physical device supports `VK_KHR_external_semaphore_win32` + `VK_KHR_timeline_semaphore`.
    pub can_timeline: bool,
}

/// `VkDeviceCreateInfo`.
#[repr(C)]
#[derive(Clone, Copy)]
pub(in crate::video::vulkan) struct DeviceCreateInfo {
    pub s_type: u32,
    pub next: usize,
    pub flags: u32,
    pub queue_count: u32,
    pub queues: usize,
    pub layer_count: u32,
    pub layers: usize,
    pub ext_count: u32,
    pub exts: *const *const c_char,
    pub features: usize,
}

const MAX_DEVICE_EXTENSIONS: usize = 4096;

/// The extension names `info` asks for.
fn asked(info: &DeviceCreateInfo) -> Vec<*const c_char> {
    if info.exts.is_null() || info.ext_count == 0 {
        return Vec::new();
    }
    let count = (info.ext_count as usize).min(MAX_DEVICE_EXTENSIONS);
    let Some(bytes) = count.checked_mul(std::mem::size_of::<*const c_char>()) else {
        return Vec::new();
    };
    if !crate::sys::win::readable(info.exts as usize, bytes) {
        return Vec::new();
    }
    // SAFETY: `info.exts` was just verified non-null and readable for `count` pointers.
    let Some(exts) =
        (unsafe { crate::sys::ffi::bounded_slice(info.exts, count, MAX_DEVICE_EXTENSIONS) })
    else {
        return Vec::new();
    };
    exts.to_vec()
}

const VK_MAX_EXTENSION_NAME_SIZE: usize = 256;

pub(super) fn has(list: &[*const c_char], name: &CStr) -> bool {
    list.iter().any(|p| {
        if p.is_null() {
            return false;
        }
        let Some(end) = crate::sys::win::readable_end(*p as usize) else {
            return false;
        };
        let max_bytes = end
            .saturating_sub(*p as usize)
            .min(VK_MAX_EXTENSION_NAME_SIZE);
        // SAFETY: `*p` is non-null and readable for at least `max_bytes`.
        let cstr = unsafe { crate::sys::ffi::bounded_cstr(*p, max_bytes) };
        cstr == Some(name)
    })
}

/// The physical device's extensions.
fn device_extensions(phys: usize) -> Vec<String> {
    type Enumerate =
        unsafe extern "system" fn(usize, *const c_char, *mut u32, *mut [u8; 260]) -> i32;
    let Some(f) = com::proc(
        super::super::module(),
        c"vkEnumerateDeviceExtensionProperties",
    ) else {
        return Vec::new();
    };
    // SAFETY: `vkEnumerateDeviceExtensionProperties` matches `Enumerate`.
    let f: Enumerate = unsafe { std::mem::transmute(f) };
    let mut n = 0u32;
    // SAFETY: Querying extension count with null output array.
    if unsafe { f(phys, std::ptr::null(), &mut n, std::ptr::null_mut()) } != 0 {
        return Vec::new();
    }
    let count = (n as usize).min(MAX_DEVICE_EXTENSIONS);
    if count == 0 {
        return Vec::new();
    }
    let mut props = vec![[0u8; 260]; count];
    n = count as u32;
    // SAFETY: `props` has capacity for `count` `VkExtensionProperties` entries.
    if unsafe { f(phys, std::ptr::null(), &mut n, props.as_mut_ptr()) } < 0 {
        return Vec::new();
    }
    props
        .iter()
        .take((n as usize).min(count))
        .filter_map(|p| CStr::from_bytes_until_nul(&p[..256]).ok())
        .map(|c| c.to_string_lossy().into_owned())
        .collect()
}

/// The extension plan for a split-screen copy's device: the game's extensions plus what
/// importing shared textures (and, when available, signalling the shared content fence
/// via timeline semaphore) takes that `phys` has and the game didn't ask for.
pub(in crate::video::vulkan) fn extensions_for(
    phys: usize,
    info: &DeviceCreateInfo,
) -> ExtensionPlan {
    let mut mem_list = asked(info);
    let have = device_extensions(phys);
    if !have.iter().any(|e| e.as_bytes() == WIN32.to_bytes()) {
        log!(
            "video: this Vulkan device can't import shared textures; the session shows the copy's window instead"
        );
        return ExtensionPlan {
            list: None,
            mem_only: None,
            can_import: false,
            can_timeline: false,
        };
    }
    let before = mem_list.len();
    for e in EXTENSIONS {
        if !has(&mem_list, e) && have.iter().any(|h| h.as_bytes() == e.to_bytes()) {
            mem_list.push(e.as_ptr());
        }
    }
    let mem_only = (mem_list.len() > before).then(|| mem_list.clone());
    let can_timeline = have
        .iter()
        .any(|e| e.as_bytes() == WIN32_SEMAPHORE.to_bytes())
        && have
            .iter()
            .any(|e| e.as_bytes() == TIMELINE_SEMAPHORE.to_bytes());
    let mut full = mem_list;
    if can_timeline {
        for e in SEMAPHORE_EXTENSIONS {
            if !has(&full, e) && have.iter().any(|h| h.as_bytes() == e.to_bytes()) {
                full.push(e.as_ptr());
            }
        }
    }
    let list = (full.len() > before).then_some(full);
    ExtensionPlan {
        list,
        mem_only,
        can_import: true,
        can_timeline,
    }
}

/// The adapter's LUID, for a Direct3D 11 device on the same one (Vulkan 1.1 devices).
pub(in crate::video::vulkan) fn luid(phys: usize) -> Option<(u32, i32)> {
    let m = super::super::module();
    type Props = unsafe extern "system" fn(usize, *mut [u64; 128]);
    // SAFETY: `vkGetPhysicalDeviceProperties` matches `Props`.
    let props: Props =
        unsafe { std::mem::transmute(com::proc(m, c"vkGetPhysicalDeviceProperties")?) };
    let mut p = [0u64; 128];
    // SAFETY: `phys` is a valid `VkPhysicalDevice` and `p` is sized for `VkPhysicalDeviceProperties`.
    unsafe { props(phys, &mut p) };
    let api = p[0] as u32;
    if api < (1 << 22 | 1 << 12) {
        return None;
    }
    #[repr(C)]
    struct IdProps {
        s_type: u32,
        next: usize,
        device_uuid: [u8; 16],
        driver_uuid: [u8; 16],
        luid: [u8; 8],
        node_mask: u32,
        luid_valid: u32,
    }
    #[repr(C)]
    struct Props2 {
        s_type: u32,
        next: *mut IdProps,
        props: [u64; 128],
    }
    type Props2Fn = unsafe extern "system" fn(usize, *mut Props2);
    // SAFETY: `vkGetPhysicalDeviceProperties2` matches `Props2Fn`.
    let props2: Props2Fn =
        unsafe { std::mem::transmute(com::proc(m, c"vkGetPhysicalDeviceProperties2")?) };
    let mut id = IdProps {
        s_type: 1000071004,
        next: 0,
        device_uuid: [0; 16],
        driver_uuid: [0; 16],
        luid: [0; 8],
        node_mask: 0,
        luid_valid: 0,
    };
    let mut p2 = Props2 {
        s_type: 1000059001,
        next: &mut id,
        props: [0; 128],
    };
    // SAFETY: `p2` and `id` are initialized stack locals with matching Vulkan `sType` values.
    unsafe { props2(phys, &mut p2) };
    (id.luid_valid != 0).then(|| {
        (
            u32::from_le_bytes([id.luid[0], id.luid[1], id.luid[2], id.luid[3]]),
            i32::from_le_bytes([id.luid[4], id.luid[5], id.luid[6], id.luid[7]]),
        )
    })
}

/// A swap chain format's Direct3D 11 twin (a texture of it imports as that Vulkan format,
/// which a copy from the sRGB view of the same bytes also fits).
pub(in crate::video::vulkan) fn twin(vk: u32) -> Option<(u32, u32)> {
    peerparty_vk_proto::vk_swapchain::virtual_swapchain_format_pair(vk)
}

/// A `VkColorSpaceKHR`'s `DXGI_COLOR_SPACE_TYPE` (what the session reads frames as).
pub(in crate::video::vulkan) fn dxgi_color_space(vk: u32) -> u32 {
    peerparty_vk_proto::dmabuf::vk_color_space_to_dxgi(vk)
}

/// A swap chain format's `DXGI_FORMAT` for its pixels read back, and its bytes per pixel.
pub(super) fn pixel_format(vk: u32) -> Option<(u32, u32)> {
    peerparty_vk_proto::dmabuf::vk_format_dxgi_and_bpp(vk)
}

//! Shared Vulkan DRM format modifier and external memory property queries.

use std::ffi::c_void;
use std::ptr;

use peerparty_vk_proto::dmabuf::DRM_FORMAT_MOD_INVALID;

use crate::vk;

/// Maximum number of DRM format modifiers queried per format.
const MAX_DRM_MODIFIERS: usize = 256;

/// Queries `VkExternalMemoryProperties` for a 2D image with the given DRM format modifier,
/// usage flags, and external memory `handle_type`.
///
/// # Safety
///
/// `phys` must be a valid `VkPhysicalDevice` handle associated with `get_img_fmt2`.
pub(crate) unsafe fn query_drm_modifier_ext_memory_props(
    phys: vk::VkPhysicalDevice,
    get_img_fmt2: vk::PfnVkGetPhysicalDeviceImageFormatProperties2,
    vk_format: vk::VkFormat,
    modifier: u64,
    usage: vk::VkFlags,
    handle_type: vk::VkFlags,
) -> Option<vk::VkExternalMemoryProperties> {
    let mod_info = vk::VkPhysicalDeviceImageDrmFormatModifierInfoEXT {
        s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_DRM_FORMAT_MODIFIER_INFO_EXT,
        p_next: ptr::null(),
        drm_format_modifier: modifier,
        sharing_mode: vk::VK_SHARING_MODE_EXCLUSIVE,
        queue_family_index_count: 0,
        p_queue_family_indices: ptr::null(),
    };
    let ext_info = vk::VkPhysicalDeviceExternalImageFormatInfo {
        s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_IMAGE_FORMAT_INFO,
        p_next: (&mod_info as *const vk::VkPhysicalDeviceImageDrmFormatModifierInfoEXT)
            .cast::<c_void>(),
        handle_type,
    };
    let img_info = vk::VkPhysicalDeviceImageFormatInfo2 {
        s_type: vk::VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_IMAGE_FORMAT_INFO_2,
        p_next: (&ext_info as *const vk::VkPhysicalDeviceExternalImageFormatInfo).cast::<c_void>(),
        format: vk_format,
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
        p_next: (&mut ext_props as *mut vk::VkExternalImageFormatProperties).cast::<c_void>(),
        image_format_properties: vk::VkImageFormatProperties::default(),
    };
    // SAFETY: Caller supplies valid `phys` and `get_img_fmt2`; all chained structs live on the stack.
    (unsafe { get_img_fmt2(phys, &img_info, &mut img_props2) } == vk::VK_SUCCESS)
        .then_some(ext_props.external_memory_properties)
}

/// Queries valid DRM format modifiers for `vk_format` that advertise `need_features`,
/// have `1..=max_planes` planes, and satisfy `accept(modifier, planes)`.
///
/// # Safety
///
/// `phys` must be a valid `VkPhysicalDevice` handle associated with `get_fmt2`.
pub(crate) unsafe fn query_supported_drm_modifiers(
    phys: vk::VkPhysicalDevice,
    get_fmt2: vk::PfnVkGetPhysicalDeviceFormatProperties2,
    vk_format: vk::VkFormat,
    need_features: vk::VkFlags,
    max_planes: u32,
    mut accept: impl FnMut(u64, u32) -> bool,
) -> Vec<(u64, u32)> {
    let mut mod_list = vk::VkDrmFormatModifierPropertiesListEXT {
        s_type: vk::VK_STRUCTURE_TYPE_DRM_FORMAT_MODIFIER_PROPERTIES_LIST_EXT,
        p_next: ptr::null_mut(),
        drm_format_modifier_count: 0,
        p_drm_format_modifier_properties: ptr::null_mut(),
    };
    let mut fmt_props2 = vk::VkFormatProperties2 {
        s_type: vk::VK_STRUCTURE_TYPE_FORMAT_PROPERTIES_2,
        p_next: (&mut mod_list as *mut vk::VkDrmFormatModifierPropertiesListEXT).cast::<c_void>(),
        format_properties: vk::VkFormatProperties::default(),
    };
    // SAFETY: Caller supplies valid `phys` and `get_fmt2`; first call queries the modifier count.
    unsafe { get_fmt2(phys, vk_format, &mut fmt_props2) };
    let count = (mod_list.drm_format_modifier_count as usize).min(MAX_DRM_MODIFIERS);
    if count == 0 {
        return Vec::new();
    }
    let mut entries = vec![vk::VkDrmFormatModifierPropertiesEXT::default(); count];
    mod_list.drm_format_modifier_count = count as u32;
    mod_list.p_drm_format_modifier_properties = entries.as_mut_ptr();
    // SAFETY: `entries` has capacity for `count` modifier property records.
    unsafe { get_fmt2(phys, vk_format, &mut fmt_props2) };

    let mut supported_mods = Vec::new();
    for entry in entries
        .iter()
        .take(mod_list.drm_format_modifier_count as usize)
    {
        let modifier = entry.drm_format_modifier;
        let planes = entry.drm_format_modifier_plane_count;
        if modifier == DRM_FORMAT_MOD_INVALID
            || !(1..=max_planes).contains(&planes)
            || (entry.drm_format_modifier_tiling_features & need_features) != need_features
        {
            continue;
        }
        if accept(modifier, planes) {
            supported_mods.push((modifier, planes));
        }
    }
    supported_mods
}

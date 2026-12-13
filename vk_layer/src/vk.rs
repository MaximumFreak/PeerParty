//! Raw `#[repr(C)]` Vulkan types, constants, and Khronos loader layer interface structs
//! used by PeerParty's native Linux Vulkan DMA-BUF capture layer.
//!
//! Shared Vulkan types, constants, structs, and PFN aliases live in
//! `peerparty_vk_proto::vk_ffi`; this module adds only the Khronos loader-layer handshake
//! types specific to `libpeerparty_vk_layer.so`.

#![allow(dead_code)]

use std::ffi::{c_char, c_void};

pub use peerparty_vk_proto::vk_ffi::*;

// --- Khronos loader layer interface constants --------------------------------------------

pub const VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO: VkStructureType = 47;
pub const VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO: VkStructureType = 48;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2: VkStructureType = 1_000_059_006;
pub const VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT: VkStructureType =
    1_000_237_000;

pub const VK_MEMORY_HEAP_DEVICE_LOCAL_BIT: VkFlags = 0x0000_0001;

pub const LAYER_NEGOTIATE_INTERFACE_STRUCT: u32 = 1;
pub const CURRENT_LOADER_LAYER_INTERFACE_VERSION: u32 = 2;
pub const VK_LAYER_LINK_INFO: u32 = 0;

pub type PfnGetPhysicalDeviceProcAddr =
    unsafe extern "C" fn(VkInstance, *const c_char) -> PfnVkVoidFunction;
pub type PfnVkGetPhysicalDeviceMemoryProperties2 =
    unsafe extern "C" fn(VkPhysicalDevice, *mut VkPhysicalDeviceMemoryProperties2);

// --- Memory budget query structs ---------------------------------------------------------

#[repr(C)]
pub struct VkBaseOutStructure {
    pub s_type: VkStructureType,
    pub p_next: *mut VkBaseOutStructure,
}

#[repr(C)]
pub struct VkPhysicalDeviceMemoryProperties2 {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub memory_properties: VkPhysicalDeviceMemoryProperties,
}

#[repr(C)]
pub struct VkPhysicalDeviceMemoryBudgetPropertiesEXT {
    pub s_type: VkStructureType,
    pub p_next: *mut c_void,
    pub heap_budget: [VkDeviceSize; VK_MAX_MEMORY_HEAPS],
    pub heap_usage: [VkDeviceSize; VK_MAX_MEMORY_HEAPS],
}

// --- Loader layer interface structs ------------------------------------------------------

#[repr(C)]
pub struct VkNegotiateLayerInterface {
    pub s_type: u32,
    pub p_next: *mut c_void,
    pub loader_layer_interface_version: u32,
    pub pfn_get_instance_proc_addr: Option<PfnVkGetInstanceProcAddr>,
    pub pfn_get_device_proc_addr: Option<PfnVkGetDeviceProcAddr>,
    pub pfn_get_physical_device_proc_addr: Option<PfnGetPhysicalDeviceProcAddr>,
}

#[repr(C)]
pub struct VkLayerInstanceLink {
    pub p_next: *mut VkLayerInstanceLink,
    pub pfn_next_get_instance_proc_addr: Option<PfnVkGetInstanceProcAddr>,
    pub pfn_next_get_physical_device_proc_addr: Option<PfnGetPhysicalDeviceProcAddr>,
}

#[repr(C)]
pub struct VkLayerInstanceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub function: u32,
    pub p_layer_info: *mut VkLayerInstanceLink,
}

#[repr(C)]
pub struct VkLayerDeviceLink {
    pub p_next: *mut VkLayerDeviceLink,
    pub pfn_next_get_instance_proc_addr: Option<PfnVkGetInstanceProcAddr>,
    pub pfn_next_get_device_proc_addr: Option<PfnVkGetDeviceProcAddr>,
}

#[repr(C)]
pub struct VkLayerDeviceCreateInfo {
    pub s_type: VkStructureType,
    pub p_next: *const c_void,
    pub function: u32,
    pub p_layer_info: *mut VkLayerDeviceLink,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn loader_layer_constants_and_layouts_match_c_abi() {
        assert_eq!(VK_STRUCTURE_TYPE_LOADER_INSTANCE_CREATE_INFO, 47);
        assert_eq!(VK_STRUCTURE_TYPE_LOADER_DEVICE_CREATE_INFO, 48);
        assert_eq!(
            offset_of!(VkLayerInstanceCreateInfo, p_layer_info),
            size_of::<usize>() * 3
        );
        assert_eq!(
            offset_of!(VkLayerDeviceCreateInfo, p_layer_info),
            size_of::<usize>() * 3
        );
        assert_eq!(
            size_of::<VkNegotiateLayerInterface>(),
            size_of::<usize>() * 6
        );
        assert_eq!(
            VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
            1_000_237_000
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceMemoryBudgetPropertiesEXT, heap_budget),
            size_of::<usize>() * 2
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceMemoryBudgetPropertiesEXT, heap_usage),
            size_of::<usize>() * 2 + size_of::<VkDeviceSize>() * VK_MAX_MEMORY_HEAPS
        );
        assert_eq!(
            offset_of!(VkPhysicalDeviceMemoryProperties2, memory_properties),
            size_of::<usize>() * 2
        );
    }
}
